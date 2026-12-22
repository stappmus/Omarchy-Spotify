//! Multi-client NDJSON v2 Unix socket server with cancellation-safe bounded
//! 1 MiB framing (inbound and outbound), fail-closed same-UID peer
//! verification, strict envelope validation, request cancellation, and ordered
//! shutdown event flushing.

use anyhow::Result;
use serde_json::{Value, json};
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::protocol::{
    Event, MAX_LINE_BYTES, PROTOCOL_VERSION, Request, Response, SuspendingReason,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;

const CLIENT_OUTBOUND_CAP: usize = 64;
const MAX_CONCURRENT_REQUESTS_PER_CLIENT: usize = 12;

pub type RpcFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, ApiError>> + Send + 'a>>;
pub type DisconnectFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

pub trait Handler: Send + Sync + 'static {
    fn handle(&self, client_id: u64, req: Request) -> RpcFuture<'_>;
    fn on_client_disconnected(&self, client_id: u64) -> DisconnectFuture<'_>;
}

#[derive(Clone)]
pub struct EventBus {
    revision: Arc<AtomicU64>,
    tx: broadcast::Sender<Event>,
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(128);
        Self {
            revision: Arc::new(AtomicU64::new(1)),
            tx,
        }
    }

    pub fn current_revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn emit(&self, event: impl Into<String>, data: Value) -> u64 {
        let rev = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.tx.send(Event::new(event, rev, data));
        rev
    }

    pub fn emit_suspending(&self, reason: SuspendingReason) {
        self.emit("system.suspending", json!({ "reason": reason }));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

pub async fn serve(
    listener: UnixListener,
    handler: Arc<dyn Handler>,
    bus: EventBus,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let next_client_id = Arc::new(AtomicU64::new(1));
    let mut clients = JoinSet::new();

    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        if !peer_matches_uid(&stream) {
                            log::warn!("rejected Unix socket peer with mismatched UID");
                            continue;
                        }
                        let client_id = next_client_id.fetch_add(1, Ordering::Relaxed);
                        let handler = Arc::clone(&handler);
                        let bus = bus.clone();
                        let shutdown = shutdown.clone();
                        clients.spawn(async move {
                            handle_client(client_id, stream, handler, bus, shutdown).await;
                        });
                    }
                    Err(err) => {
                        log::warn!("Unix socket accept error: {err}");
                    }
                }
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }

    // Drain connected clients so ordered `system.suspending` frames flush cleanly.
    let _ = tokio::time::timeout(std::time::Duration::from_millis(400), async {
        while clients.join_next().await.is_some() {}
    })
    .await;
    clients.abort_all();
    Ok(())
}

fn peer_matches_uid(stream: &UnixStream) -> bool {
    let Ok(cred) = stream.peer_cred() else {
        return false;
    };
    let Some(my_uid) = current_euid() else {
        log::error!("failed to determine daemon EUID; rejecting Unix socket peer");
        return false;
    };
    cred.uid() == my_uid
}

fn current_euid() -> Option<u32> {
    // Parse effective UID from /proc/self/status without adding a libc dependency.
    // Fails closed (`None`) if unavailable; never falls back to UID 0.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(2))
                .and_then(|v| v.parse::<u32>().ok())
        })
}

async fn handle_client(
    client_id: u64,
    stream: UnixStream,
    handler: Arc<dyn Handler>,
    bus: EventBus,
    mut shutdown: watch::Receiver<bool>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut framed = FramedLineReader::new(read_half, MAX_LINE_BYTES);
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(CLIENT_OUTBOUND_CAP);
    let mut events_rx = bus.subscribe();

    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                evt = events_rx.recv() => {
                    match evt {
                        Ok(event) => {
                            if !write_event_frame(&mut write_half, &event).await {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            // Client observes revision gap on next event and resyncs.
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                msg = out_rx.recv() => {
                    let Some(bytes) = msg else {
                        // Drain any queued broadcast events (including `system.suspending`)
                        // before closing the client socket.
                        while let Ok(event) = events_rx.try_recv() {
                            if !write_event_frame(&mut write_half, &event).await {
                                break;
                            }
                        }
                        break;
                    };
                    if write_half.write_all(&bytes).await.is_err() {
                        break;
                    }
                    let _ = write_half.flush().await;
                }
            }
        }
        let _ = write_half.shutdown().await;
    });

    let mut jobs = JoinSet::new();
    let mut critical_jobs = JoinSet::new();
    let mut aborts: HashMap<u64, tokio::task::AbortHandle> = HashMap::new();
    let mut in_flight_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();

    loop {
        let read_res = tokio::select! {
            res = framed.next_line() => res,
            Some(finished) = jobs.join_next(), if !jobs.is_empty() => {
                if let Ok(done_id) = finished {
                    in_flight_ids.remove(&done_id);
                    aborts.remove(&done_id);
                }
                continue;
            }
            Some(finished) = critical_jobs.join_next(), if !critical_jobs.is_empty() => {
                if let Ok(done_id) = finished {
                    in_flight_ids.remove(&done_id);
                }
                continue;
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
                continue;
            }
        };

        let raw_line = match read_res {
            Ok(None) => break,
            Ok(Some(bytes)) => bytes,
            Err(LineReadError::TooLong) => {
                let _ = send_response(
                    &out_tx,
                    Response::err(
                        0,
                        ApiError::new(ErrorCode::InvalidRequest, "Request exceeds 1 MiB limit"),
                    ),
                )
                .await;
                break;
            }
            Err(LineReadError::Io) => break,
        };

        let line = match std::str::from_utf8(&raw_line) {
            Ok(s) => s.trim(),
            Err(_) => {
                let _ = send_response(
                    &out_tx,
                    Response::err(
                        0,
                        ApiError::new(ErrorCode::InvalidRequest, "Invalid UTF-8 request"),
                    ),
                )
                .await;
                continue;
            }
        };
        if line.is_empty() {
            continue;
        }

        let mut req: Request = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(_) => {
                let _ = send_response(
                    &out_tx,
                    Response::err(
                        0,
                        ApiError::new(ErrorCode::InvalidRequest, "Malformed JSON request"),
                    ),
                )
                .await;
                continue;
            }
        };

        if req.id == 0 {
            let _ = send_response(
                &out_tx,
                Response::err(
                    0,
                    ApiError::new(ErrorCode::InvalidRequest, "Request id must be positive"),
                ),
            )
            .await;
            continue;
        }

        if req.v != PROTOCOL_VERSION {
            let _ = send_response(
                &out_tx,
                Response::err(
                    req.id,
                    ApiError::new(
                        ErrorCode::UnsupportedVersion,
                        format!(
                            "Unsupported protocol version {} (expected {})",
                            req.v, PROTOCOL_VERSION
                        ),
                    ),
                ),
            )
            .await;
            continue;
        }

        if req.params.is_null() {
            req.params = json!({});
        } else if !req.params.is_object() {
            let _ = send_response(
                &out_tx,
                Response::err(
                    req.id,
                    ApiError::new(
                        ErrorCode::InvalidRequest,
                        "Request params must be a JSON object",
                    ),
                ),
            )
            .await;
            continue;
        }

        aborts.retain(|_, handle| !handle.is_finished());

        if in_flight_ids.contains(&req.id) {
            let _ = send_response(
                &out_tx,
                Response::err(
                    req.id,
                    ApiError::new(ErrorCode::InvalidRequest, "Duplicate in-flight request id"),
                ),
            )
            .await;
            continue;
        }

        if req.method == "system.cancel" {
            let target_id = req.params["request_id"].as_u64().unwrap_or(0);
            let cancelled = if let Some(handle) = aborts.remove(&target_id) {
                handle.abort();
                in_flight_ids.remove(&target_id);
                true
            } else {
                false
            };
            let _ = send_response(
                &out_tx,
                Response::ok(req.id, json!({ "cancelled": cancelled })),
            )
            .await;
            continue;
        }

        if jobs.len() + critical_jobs.len() >= MAX_CONCURRENT_REQUESTS_PER_CLIENT {
            let _ = send_response(
                &out_tx,
                Response::err(
                    req.id,
                    ApiError::new(ErrorCode::Busy, "Too many concurrent requests"),
                ),
            )
            .await;
            continue;
        }

        let req_id = req.id;
        let is_critical = is_uncancellable_mutation(&req.method);
        let handler_clone = Arc::clone(&handler);
        let tx_clone = out_tx.clone();
        in_flight_ids.insert(req_id);
        if is_critical {
            critical_jobs.spawn(async move {
                let resp = match handler_clone.handle(client_id, req).await {
                    Ok(val) => Response::ok(req_id, val),
                    Err(err) => Response::err(req_id, err),
                };
                let _ = send_response(&tx_clone, resp).await;
                req_id
            });
        } else {
            let abort = jobs.spawn(async move {
                let resp = match handler_clone.handle(client_id, req).await {
                    Ok(val) => Response::ok(req_id, val),
                    Err(err) => Response::err(req_id, err),
                };
                let _ = send_response(&tx_clone, resp).await;
                req_id
            });
            aborts.insert(req_id, abort);
        }
    }

    // Abort only cancellable read tasks on disconnect; let critical mutations
    // (logout, login, config, library/playlist writes) complete (H15).
    jobs.abort_all();
    while jobs.join_next().await.is_some() {}
    while critical_jobs.join_next().await.is_some() {}
    drop(out_tx);
    let _ = writer.await;
    handler.on_client_disconnected(client_id).await;
}

fn is_uncancellable_mutation(method: &str) -> bool {
    matches!(
        method,
        "auth.logout"
            | "auth.begin_login"
            | "auth.restore"
            | "auth.cancel_login"
            | "system.update_config"
            | "library.set_saved"
            | "playlists.create"
            | "playlists.add_items"
            | "playlists.remove_items"
            | "playlists.reorder"
            | "playlists.make_editable_copy"
    )
}

async fn write_event_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, event: &Event) -> bool {
    let Ok(mut bytes) = serde_json::to_vec(event) else {
        return true;
    };
    bytes.push(b'\n');
    if bytes.len() > MAX_LINE_BYTES {
        log::warn!(
            "dropping oversized outbound event '{}' ({} bytes > {} limit)",
            event.event,
            bytes.len(),
            MAX_LINE_BYTES
        );
        return true;
    }
    if writer.write_all(&bytes).await.is_err() {
        return false;
    }
    let _ = writer.flush().await;
    true
}

async fn send_response(tx: &mpsc::Sender<Vec<u8>>, resp: Response) -> Result<()> {
    let req_id = resp.id;
    let mut bytes = serde_json::to_vec(&resp)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_LINE_BYTES {
        let fallback = Response::err(
            req_id,
            ApiError::new(
                ErrorCode::InternalError,
                "Response exceeded 1 MiB protocol frame limit",
            ),
        );
        bytes = serde_json::to_vec(&fallback)?;
        bytes.push(b'\n');
    }
    let _ = tx.send(bytes).await;
    Ok(())
}

enum LineReadError {
    TooLong,
    Io,
}

/// Persistent cancellation-safe line reader enforcing `MAX_LINE_BYTES`.
/// If `next_line()` is cancelled mid-frame by `tokio::select!`, partially read
/// bytes remain buffered in `self.line_buf` and resume seamlessly on the next poll.
struct FramedLineReader<R> {
    reader: BufReader<R>,
    line_buf: Vec<u8>,
    limit: usize,
}

impl<R: AsyncRead + Unpin> FramedLineReader<R> {
    fn new(inner: R, limit: usize) -> Self {
        Self {
            reader: BufReader::new(inner),
            line_buf: Vec::with_capacity(4096),
            limit,
        }
    }

    async fn next_line(&mut self) -> std::result::Result<Option<Vec<u8>>, LineReadError> {
        loop {
            let available = self
                .reader
                .fill_buf()
                .await
                .map_err(|_| LineReadError::Io)?;
            if available.is_empty() {
                if self.line_buf.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(std::mem::take(&mut self.line_buf)));
            }
            if let Some(nl) = available.iter().position(|&b| b == b'\n') {
                let take = nl + 1;
                if self.line_buf.len() + take > self.limit {
                    self.line_buf.clear();
                    self.reader.consume(take);
                    return Err(LineReadError::TooLong);
                }
                self.line_buf.extend_from_slice(&available[..take]);
                self.reader.consume(take);
                return Ok(Some(std::mem::take(&mut self.line_buf)));
            }
            let len = available.len();
            if self.line_buf.len() + len > self.limit {
                self.line_buf.clear();
                self.reader.consume(len);
                return Err(LineReadError::TooLong);
            }
            self.line_buf.extend_from_slice(available);
            self.reader.consume(len);
        }
    }
}
