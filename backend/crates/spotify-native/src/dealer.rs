//! Spotify Dealer WebSocket client (`wss://<dealer>/?access_token=...`)
//! handling connection-ID updates, gzip-bounded cluster pushes, remote volume
//! pushes, and incoming Connect player commands with reply acknowledgements.

use crate::ap::ResolvedEndpoints;
use crate::error::{Error, Result};
use crate::proto::connect;
use crate::tokens::TokenManager;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use flate2::read::GzDecoder;
use futures::{SinkExt, StreamExt};
use prost::Message;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;

const PING_INTERVAL: Duration = Duration::from_secs(30);
const RECONNECT_BASE_DELAY: Duration = Duration::from_secs(3);
const MAX_GZIP_DECOMPRESSED: u64 = 8 * 1024 * 1024;
const CONNECTION_ID_WAIT: Duration = Duration::from_secs(12);

#[derive(Clone, Debug, Deserialize)]
struct DealerPayloadCompressed {
    compressed: String,
}

#[derive(Clone, Debug, Deserialize)]
struct DealerRequestEnvelope {
    #[serde(default)]
    headers: HashMap<String, String>,
    message_ident: String,
    key: String,
    payload: DealerPayloadCompressed,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum RawPayloadValue {
    String(String),
    Bytes(Vec<u8>),
    Json(Value),
}

#[derive(Clone, Debug, Deserialize)]
struct DealerMessageEnvelope {
    #[serde(default)]
    headers: HashMap<String, String>,
    #[serde(default)]
    payloads: Vec<RawPayloadValue>,
    uri: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum DealerEnvelope {
    Message(DealerMessageEnvelope),
    Request(DealerRequestEnvelope),
}

#[derive(Clone, Debug, Deserialize)]
pub struct ConnectCommandEnvelope {
    #[serde(default)]
    pub message_id: u32,
    #[serde(default)]
    pub sent_by_device_id: String,
    pub command: Value,
}

pub struct IncomingCommand {
    pub request: ConnectCommandEnvelope,
    reply_key: String,
    reply_tx: mpsc::UnboundedSender<WsMessage>,
    replied: bool,
}

impl IncomingCommand {
    pub fn reply(&mut self, success: bool) {
        if self.replied {
            return;
        }
        self.replied = true;
        let payload = json!({
            "type": "reply",
            "key": self.reply_key,
            "payload": { "success": success }
        })
        .to_string();
        let _ = self.reply_tx.send(WsMessage::Text(payload.into()));
    }
}

impl Drop for IncomingCommand {
    fn drop(&mut self) {
        if !self.replied {
            self.reply(false);
        }
    }
}

type CommandSinkSlot = Mutex<Option<(u64, mpsc::UnboundedSender<IncomingCommand>)>>;

pub struct DealerClient {
    connection_id: Arc<Mutex<String>>,
    conn_id_tx: broadcast::Sender<String>,
    cluster_tx: broadcast::Sender<connect::Cluster>,
    volume_tx: broadcast::Sender<i32>,
    command_tx: Arc<CommandSinkSlot>,
    closed: watch::Receiver<bool>,
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for DealerClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl DealerClient {
    pub async fn start(
        tokens: Arc<TokenManager>,
        connection_id: Arc<Mutex<String>>,
        endpoints: &ResolvedEndpoints,
    ) -> Result<Arc<Self>> {
        let (conn_id_tx, mut conn_id_rx) = broadcast::channel::<String>(16);
        let (cluster_tx, _) = broadcast::channel::<connect::Cluster>(64);
        let (volume_tx, _) = broadcast::channel::<i32>(32);
        let command_tx: Arc<CommandSinkSlot> = Arc::new(Mutex::new(None));
        let (closed_tx, closed_rx) = watch::channel(false);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let mut dealers: VecDeque<(String, u16)> = endpoints.dealers.clone();
        if dealers.is_empty() {
            dealers.push_back(("dealer.spotify.com".into(), 443));
        }

        let client = Arc::new(Self {
            connection_id: Arc::clone(&connection_id),
            conn_id_tx: conn_id_tx.clone(),
            cluster_tx: cluster_tx.clone(),
            volume_tx: volume_tx.clone(),
            command_tx: Arc::clone(&command_tx),
            closed: closed_rx,
            shutdown_tx,
        });

        tokio::spawn(run_dealer_loop(
            tokens,
            dealers,
            connection_id,
            conn_id_tx,
            cluster_tx,
            volume_tx,
            command_tx,
            closed_tx,
            shutdown_rx,
        ));

        // Wait for the first Spotify-Connection-Id pushed by the dealer.
        let initial_id = tokio::time::timeout(CONNECTION_ID_WAIT, conn_id_rx.recv())
            .await
            .map_err(|_| {
                client.shutdown();
                Error::deadline_exceeded("Timed out waiting for Spotify dealer connection")
            })?
            .map_err(|_| {
                client.shutdown();
                Error::unavailable("Spotify dealer closed before sending connection ID")
            })?;
        if initial_id.is_empty() {
            client.shutdown();
            return Err(Error::unavailable(
                "Spotify dealer sent empty connection ID",
            ));
        }

        Ok(client)
    }

    pub fn subscribe_connection_ids(&self) -> broadcast::Receiver<String> {
        self.conn_id_tx.subscribe()
    }

    pub fn subscribe_clusters(&self) -> broadcast::Receiver<connect::Cluster> {
        self.cluster_tx.subscribe()
    }

    /// Broadcasts an authoritative `Cluster` snapshot returned synchronously by
    /// Spotify's `PutState` HTTP response so Connect observers stay in sync
    /// even when Spotify does not echo our own `PutState` back over dealer.
    pub fn publish_cluster(&self, cluster: connect::Cluster) {
        let _ = self.cluster_tx.send(cluster);
    }

    pub fn subscribe_volumes(&self) -> broadcast::Receiver<i32> {
        self.volume_tx.subscribe()
    }

    /// Installs a command sink tagged with `owner_gen` so an older actor's
    /// teardown can never clobber a newer actor's sink.
    pub fn set_command_sink(&self, owner_gen: u64, sink: mpsc::UnboundedSender<IncomingCommand>) {
        *self.command_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some((owner_gen, sink));
    }

    /// Clears the command sink only if it still belongs to `owner_gen`.
    pub fn clear_command_sink(&self, owner_gen: u64) {
        let mut guard = self.command_tx.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .as_ref()
            .is_some_and(|(gen_id, _)| *gen_id == owner_gen)
        {
            *guard = None;
        }
    }

    pub fn connection_id(&self) -> String {
        self.connection_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn closed_receiver(&self) -> watch::Receiver<bool> {
        self.closed.clone()
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

fn reconnect_delay(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(5);
    Duration::from_secs((1u64 << shift).min(30))
}

#[allow(clippy::too_many_arguments)]
async fn run_dealer_loop(
    tokens: Arc<TokenManager>,
    mut dealers: VecDeque<(String, u16)>,
    connection_id: Arc<Mutex<String>>,
    conn_id_tx: broadcast::Sender<String>,
    cluster_tx: broadcast::Sender<connect::Cluster>,
    volume_tx: broadcast::Sender<i32>,
    command_tx: Arc<CommandSinkSlot>,
    closed_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    const PONG_TIMEOUT: Duration = Duration::from_secs(5);
    let mut consecutive_failures: u32 = 0;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let (host, port) = dealers
            .front()
            .cloned()
            .unwrap_or_else(|| ("dealer.spotify.com".into(), 443));
        let token = match tokens.auth_token().await {
            Ok(t) => t,
            Err(err) => {
                log::warn!("Dealer auth token failed: {err}");
                if err.kind == crate::error::ErrorKind::Unauthenticated {
                    break;
                }
                consecutive_failures = consecutive_failures.saturating_add(1);
                let delay = reconnect_delay(consecutive_failures);
                tokio::select! {
                    _ = tokio::time::sleep(delay) => continue,
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                }
            }
        };

        let url = format!("wss://{host}:{port}/?access_token={token}");
        let ws = match tokio::time::timeout(
            Duration::from_secs(12),
            tokio_tungstenite::connect_async(&url),
        )
        .await
        {
            Ok(Ok((stream, _))) => {
                consecutive_failures = 0;
                stream
            }
            Ok(Err(_)) => {
                log::warn!("Dealer WS connect to {host}:{port} failed");
                if let Some(first) = dealers.pop_front() {
                    dealers.push_back(first);
                }
                consecutive_failures = consecutive_failures.saturating_add(1);
                let delay = reconnect_delay(consecutive_failures);
                tokio::select! {
                    _ = tokio::time::sleep(delay) => continue,
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                }
            }
            Err(_) => {
                log::warn!("Dealer WS connect to {host}:{port} timed out");
                if let Some(first) = dealers.pop_front() {
                    dealers.push_back(first);
                }
                consecutive_failures = consecutive_failures.saturating_add(1);
                let delay = reconnect_delay(consecutive_failures);
                tokio::select! {
                    _ = tokio::time::sleep(delay) => continue,
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                }
            }
        };

        let (mut ws_tx, mut ws_rx) = ws.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<WsMessage>();
        let mut ping_interval = tokio::time::interval(PING_INTERVAL);
        ping_interval.tick().await;
        let mut pong_deadline: Option<tokio::time::Instant> = None;

        let mut should_exit = false;
        loop {
            let pong_wait = async {
                match pong_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        let _ = ws_tx.send(WsMessage::Close(None)).await;
                        should_exit = true;
                        break;
                    }
                }
                _ = pong_wait => {
                    log::warn!("Dealer WS pong timeout; reconnecting");
                    break;
                }
                _ = ping_interval.tick() => {
                    if ws_tx.send(WsMessage::Ping(bytes::Bytes::new())).await.is_err() {
                        break;
                    }
                    if pong_deadline.is_none() {
                        pong_deadline = Some(tokio::time::Instant::now() + PONG_TIMEOUT);
                    }
                }
                outgoing = out_rx.recv() => {
                    let Some(msg) = outgoing else { break };
                    if ws_tx.send(msg).await.is_err() {
                        break;
                    }
                }
                incoming = ws_rx.next() => {
                    match incoming {
                        Some(Ok(WsMessage::Text(text))) => {
                            pong_deadline = None;
                            handle_dealer_text(
                                &text,
                                &connection_id,
                                &conn_id_tx,
                                &cluster_tx,
                                &volume_tx,
                                &command_tx,
                                &out_tx,
                            );
                        }
                        Some(Ok(WsMessage::Ping(data))) => {
                            pong_deadline = None;
                            let _ = out_tx.send(WsMessage::Pong(data));
                        }
                        Some(Ok(WsMessage::Pong(_))) => {
                            pong_deadline = None;
                        }
                        Some(Ok(WsMessage::Close(_))) | None => break,
                        Some(Ok(_)) => {
                            pong_deadline = None;
                        }
                        Some(Err(err)) => {
                            log::debug!("Dealer WS read error: {err}");
                            break;
                        }
                    }
                }
            }
        }

        if should_exit {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(RECONNECT_BASE_DELAY) => {}
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }
    let _ = closed_tx.send(true);
}

fn handle_dealer_text(
    text: &str,
    connection_id: &Mutex<String>,
    conn_id_tx: &broadcast::Sender<String>,
    cluster_tx: &broadcast::Sender<connect::Cluster>,
    volume_tx: &broadcast::Sender<i32>,
    command_tx: &CommandSinkSlot,
    out_tx: &mpsc::UnboundedSender<WsMessage>,
) {
    let Ok(envelope) = serde_json::from_str::<DealerEnvelope>(text) else {
        return;
    };
    match envelope {
        DealerEnvelope::Message(mut msg) => {
            if msg.uri.starts_with("hm://pusher/v1/connections/") {
                if let Some(id) = msg.headers.get("Spotify-Connection-Id").cloned()
                    && !id.is_empty()
                {
                    *connection_id.lock().unwrap_or_else(|e| e.into_inner()) = id.clone();
                    let _ = conn_id_tx.send(id);
                }
            } else if msg.uri.starts_with("hm://connect-state/v1/cluster") {
                if let Ok(bytes) = decode_message_payload(&mut msg)
                    && let Ok(update) = connect::ClusterUpdate::decode(bytes.as_slice())
                    && let Some(cluster) = update.cluster
                {
                    let _ = cluster_tx.send(cluster);
                }
            } else if msg.uri.starts_with("hm://connect-state/v1/connect/volume")
                && let Ok(bytes) = decode_message_payload(&mut msg)
                && let Ok(vol) = connect::SetVolumeCommand::decode(bytes.as_slice())
            {
                let _ = volume_tx.send(vol.volume);
            }
        }
        DealerEnvelope::Request(req) => {
            if req
                .message_ident
                .starts_with("hm://connect-state/v1/player/command")
            {
                let decoded = decode_compressed(&req.headers, &req.payload.compressed)
                    .ok()
                    .and_then(|bytes| {
                        serde_json::from_slice::<ConnectCommandEnvelope>(&bytes).ok()
                    });
                if let Some(cmd_env) = decoded {
                    let incoming = IncomingCommand {
                        request: cmd_env,
                        reply_key: req.key,
                        reply_tx: out_tx.clone(),
                        replied: false,
                    };
                    let sink = command_tx
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .map(|(_, tx)| tx.clone());
                    if let Some(tx) = sink {
                        let _ = tx.send(incoming);
                    }
                    // If no local player sink is attached, Dropping `incoming` sends success=false.
                } else {
                    let reply = json!({
                        "type": "reply",
                        "key": req.key,
                        "payload": { "success": false }
                    })
                    .to_string();
                    let _ = out_tx.send(WsMessage::Text(reply.into()));
                }
            }
        }
    }
}

fn decode_message_payload(msg: &mut DealerMessageEnvelope) -> Result<Vec<u8>> {
    let raw = msg
        .payloads
        .pop()
        .ok_or_else(|| Error::failed_precondition("Empty dealer payload"))?;
    let bytes = match raw {
        RawPayloadValue::String(s) => BASE64
            .decode(&s)
            .map_err(|_| Error::failed_precondition("Invalid base64 dealer payload"))?,
        RawPayloadValue::Bytes(b) => b,
        RawPayloadValue::Json(v) => v.to_string().into_bytes(),
    };
    maybe_gunzip(&msg.headers, bytes)
}

fn decode_compressed(headers: &HashMap<String, String>, b64: &str) -> Result<Vec<u8>> {
    let raw = BASE64
        .decode(b64)
        .map_err(|_| Error::failed_precondition("Invalid base64 dealer request payload"))?;
    maybe_gunzip(headers, raw)
}

fn maybe_gunzip(headers: &HashMap<String, String>, data: Vec<u8>) -> Result<Vec<u8>> {
    let is_gzip = headers
        .get("Transfer-Encoding")
        .or_else(|| headers.get("transfer-encoding"))
        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
    if !is_gzip {
        return Ok(data);
    }
    let mut decoder = GzDecoder::new(data.as_slice()).take(MAX_GZIP_DECOMPRESSED + 1);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    if out.len() as u64 > MAX_GZIP_DECOMPRESSED {
        return Err(Error::failed_precondition(
            "Dealer gzip payload exceeds size limit",
        ));
    }
    Ok(out)
}
