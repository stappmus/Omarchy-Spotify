//! LAN Spotify Connect discovery, receiver activation, and Sonos UPnP control
//! behind a Rust-owned `HelperLanController` with controller-owned per-device
//! actor tasks, bounded command queues, and bounded subprocess output.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use spotify_core::playback::{LanDeviceObservation, SonosPlayMode};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot};

const MAX_PENDING_PER_DEVICE: usize = 32;
const MAX_HELPER_OUTPUT_BYTES: u64 = 256 * 1024;

#[derive(Clone, Debug)]
pub enum LanControlCommand {
    Play,
    Pause,
    Next,
    Previous,
    Seek { position_ms: u32 },
    Volume { percent: u8 },
    Mode { mode: SonosPlayMode },
}

impl LanControlCommand {
    fn is_absolute(&self) -> bool {
        matches!(
            self,
            Self::Seek { .. } | Self::Volume { .. } | Self::Mode { .. }
        )
    }

    fn kind_key(&self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Pause => "pause",
            Self::Next => "next",
            Self::Previous => "previous",
            Self::Seek { .. } => "seek",
            Self::Volume { .. } => "volume",
            Self::Mode { .. } => "mode",
        }
    }

    fn wire_parts(&self) -> (&'static str, String) {
        match self {
            Self::Play => ("play", String::new()),
            Self::Pause => ("pause", String::new()),
            Self::Next => ("next", String::new()),
            Self::Previous => ("previous", String::new()),
            // Helper expects integer seconds (0..=86400) for Sonos REL_TIME.
            Self::Seek { position_ms } => ("seek", (*position_ms / 1000).min(86_400).to_string()),
            Self::Volume { percent } => ("volume", (*percent).min(100).to_string()),
            Self::Mode { mode } => ("mode", mode.as_upnp_str().to_string()),
        }
    }
}

enum ActorMsg {
    Enqueue {
        cmd: LanControlCommand,
        reply: oneshot::Sender<Result<()>>,
    },
    Discard,
}

#[derive(Clone)]
pub struct HelperLanController {
    helper_path: PathBuf,
    actors: Arc<Mutex<HashMap<String, mpsc::Sender<ActorMsg>>>>,
}

#[derive(Deserialize)]
struct HelperDiscoveryOutput {
    #[serde(rename = "schemaVersion")]
    schema_version: u16,
    devices: Vec<HelperDevice>,
}

#[derive(Deserialize)]
struct HelperDevice {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    device_type: String,
    #[serde(default)]
    brand: String,
    #[serde(default)]
    model: String,
    #[serde(rename = "activeUser", default)]
    active_user: bool,
    #[serde(rename = "volumePercent")]
    volume_percent: Option<f64>,
}

#[derive(Serialize)]
struct ActivatePayload<'a> {
    device_id: &'a str,
    access_token: &'a str,
    username: &'a str,
    auth_type: i32,
    auth_data_hex: String,
}

impl HelperLanController {
    pub fn new(helper_path: PathBuf) -> Self {
        Self {
            helper_path,
            actors: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn is_available(&self) -> bool {
        self.helper_path.is_file()
    }

    fn validate_device_id(id: &str) -> Result<()> {
        if id.len() < 8
            || id.len() > 160
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
        {
            bail!("invalid Spotify Connect device id");
        }
        Ok(())
    }

    pub async fn discover(&self) -> Result<(Vec<LanDeviceObservation>, bool)> {
        if !self.is_available() {
            return Ok((Vec::new(), false));
        }
        let (stdout, _stderr, status) =
            run_helper_bounded(&self.helper_path, "discover", None, Duration::from_secs(12))
                .await
                .context("LAN discovery timed out or failed")?;

        let partial = !status.success();
        if stdout.is_empty() {
            if partial {
                bail!("LAN discovery failed");
            }
            return Ok((Vec::new(), false));
        }
        let parsed: HelperDiscoveryOutput =
            serde_json::from_slice(&stdout).context("invalid LAN discovery JSON payload")?;
        if parsed.schema_version != 1 {
            bail!("unsupported LAN helper schema version");
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let devices = parsed
            .devices
            .into_iter()
            .filter(|d| Self::validate_device_id(&d.id).is_ok())
            .take(32)
            .map(|d| LanDeviceObservation {
                id: d.id,
                name: if d.name.is_empty() {
                    "Spotify Connect speaker".into()
                } else {
                    d.name.chars().take(160).collect()
                },
                device_type: if d.device_type.is_empty() {
                    "Speaker".into()
                } else {
                    d.device_type.chars().take(80).collect()
                },
                brand: d.brand.chars().take(120).collect(),
                model: d.model.chars().take(120).collect(),
                activation_required: !d.active_user,
                volume_percent: d
                    .volume_percent
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(0.0, 100.0).round() as u8),
                observed_at_ms: now_ms,
            })
            .collect();
        Ok((devices, partial))
    }

    /// Activates a sleeping receiver on the LAN using the daemon's v2 vault
    /// credentials + short-lived streaming token piped strictly over stdin as
    /// JSON (never in argv, QML, or legacy files on disk).
    pub async fn activate(
        &self,
        device_id: &str,
        streaming_token: &str,
        username: &str,
        auth_type: i32,
        auth_data: &[u8],
    ) -> Result<()> {
        Self::validate_device_id(device_id)?;
        if !self.is_available() {
            bail!("LAN Connect helper is not installed");
        }
        let payload = ActivatePayload {
            device_id,
            access_token: streaming_token,
            username,
            auth_type,
            auth_data_hex: hex::encode(auth_data),
        };
        let mut bytes = serde_json::to_vec(&payload)?;
        bytes.push(b'\n');
        let (_stdout, _stderr, status) = run_helper_bounded(
            &self.helper_path,
            "activate",
            Some(&bytes),
            Duration::from_secs(15),
        )
        .await
        .context("LAN activation timed out")?;
        if !status.success() {
            bail!("Could not activate Spotify Connect receiver on the local network");
        }
        Ok(())
    }

    /// Enqueues a Sonos/LAN transport command on a controller-owned per-device
    /// actor task, coalescing absolute commands (volume/seek/mode) while
    /// preserving order of relative commands (next/previous). Dropping a caller
    /// future never stalls or leaks the actor.
    pub async fn enqueue_control(&self, device_id: &str, cmd: LanControlCommand) -> Result<()> {
        Self::validate_device_id(device_id)?;
        if !self.is_available() {
            bail!("LAN Connect helper is not installed");
        }
        let tx = self.actor_for(device_id).await;
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(ActorMsg::Enqueue {
            cmd,
            reply: reply_tx,
        })
        .await
        .map_err(|_| anyhow!("LAN device controller unavailable"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("LAN device command cancelled"))?
    }

    pub async fn discard_device_queue(&self, device_id: &str) {
        let tx = {
            let actors = self.actors.lock().await;
            actors.get(device_id).cloned()
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(ActorMsg::Discard);
        }
    }

    pub async fn discard_all_queues(&self) {
        let txs: Vec<mpsc::Sender<ActorMsg>> = {
            let mut actors = self.actors.lock().await;
            actors.drain().map(|(_, tx)| tx).collect()
        };
        for tx in txs {
            let _ = tx.try_send(ActorMsg::Discard);
        }
    }

    async fn actor_for(&self, device_id: &str) -> mpsc::Sender<ActorMsg> {
        let mut actors = self.actors.lock().await;
        if let Some(existing) = actors.get(device_id)
            && !existing.is_closed()
        {
            return existing.clone();
        }
        let (tx, rx) = mpsc::channel(MAX_PENDING_PER_DEVICE * 2);
        let helper_path = self.helper_path.clone();
        let id = device_id.to_string();
        tokio::spawn(device_control_actor(helper_path, id, rx));
        actors.insert(device_id.to_string(), tx.clone());
        tx
    }
}

async fn device_control_actor(
    helper_path: PathBuf,
    device_id: String,
    mut rx: mpsc::Receiver<ActorMsg>,
) {
    let mut queue: VecDeque<(LanControlCommand, oneshot::Sender<Result<()>>)> = VecDeque::new();

    while let Some(first) = rx.recv().await {
        handle_actor_msg(&mut queue, first);
        while let Ok(more) = rx.try_recv() {
            handle_actor_msg(&mut queue, more);
        }
        while let Some((cmd, reply)) = queue.pop_front() {
            // Drain any newer coalescing commands that arrived before execution.
            while let Ok(more) = rx.try_recv() {
                handle_actor_msg(&mut queue, more);
            }
            let res = run_single_control(&helper_path, &device_id, &cmd).await;
            let _ = reply.send(res);
            // Drain again after command completes.
            while let Ok(more) = rx.try_recv() {
                handle_actor_msg(&mut queue, more);
            }
        }
    }
}

fn handle_actor_msg(
    queue: &mut VecDeque<(LanControlCommand, oneshot::Sender<Result<()>>)>,
    msg: ActorMsg,
) {
    match msg {
        ActorMsg::Discard => {
            for (_, reply) in queue.drain(..) {
                let _ = reply.send(Ok(()));
            }
        }
        ActorMsg::Enqueue { cmd, reply } => {
            if cmd.is_absolute() {
                let key = cmd.kind_key();
                let mut kept = VecDeque::with_capacity(queue.len());
                while let Some((existing, existing_reply)) = queue.pop_front() {
                    if existing.kind_key() == key {
                        let _ = existing_reply.send(Ok(()));
                    } else {
                        kept.push_back((existing, existing_reply));
                    }
                }
                *queue = kept;
            }
            if queue.len() >= MAX_PENDING_PER_DEVICE {
                let _ = reply.send(Err(anyhow!(
                    "Too many pending speaker commands. Try again."
                )));
                return;
            }
            queue.push_back((cmd, reply));
        }
    }
}

async fn run_single_control(
    helper_path: &Path,
    device_id: &str,
    cmd: &LanControlCommand,
) -> Result<()> {
    let (action, arg) = cmd.wire_parts();
    let payload = format!("{device_id}\n{action}\n{arg}\n");
    let (_stdout, _stderr, status) = run_helper_bounded(
        helper_path,
        "control",
        Some(payload.as_bytes()),
        Duration::from_secs(10),
    )
    .await
    .context("LAN speaker command timed out")?;
    if !status.success() {
        bail!("Speaker rejected the {action} command");
    }
    Ok(())
}

async fn run_helper_bounded(
    helper_path: &Path,
    subcommand: &str,
    stdin_payload: Option<&[u8]>,
    timeout: Duration,
) -> Result<(Vec<u8>, Vec<u8>, std::process::ExitStatus)> {
    let mut cmd = Command::new(helper_path);
    cmd.arg(subcommand)
        .stdin(if stdin_payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn LAN helper ({subcommand})"))?;

    if let Some(payload) = stdin_payload
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(payload).await?;
        stdin.shutdown().await?;
    }

    let stdout_pipe = child.stdout.take().context("helper stdout missing")?;
    let stderr_pipe = child.stderr.take().context("helper stderr missing")?;

    let result = tokio::time::timeout(timeout, async move {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut out_reader = stdout_pipe.take(MAX_HELPER_OUTPUT_BYTES);
        let mut err_reader = stderr_pipe.take(MAX_HELPER_OUTPUT_BYTES);
        let (out_res, err_res, status_res) = tokio::join!(
            out_reader.read_to_end(&mut out),
            err_reader.read_to_end(&mut err),
            child.wait()
        );
        out_res?;
        err_res?;
        let status = status_res?;
        Ok::<_, std::io::Error>((out, err, status))
    })
    .await
    .context("LAN helper timed out")??;

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_wire_format_uses_integer_seconds() {
        let (action, arg) = (LanControlCommand::Seek {
            position_ms: 95_400,
        })
        .wire_parts();
        assert_eq!(action, "seek");
        assert_eq!(arg, "95");
    }

    #[test]
    fn all_six_sonos_play_modes_serialize_correctly() {
        assert_eq!(SonosPlayMode::Normal.as_upnp_str(), "NORMAL");
        assert_eq!(SonosPlayMode::RepeatAll.as_upnp_str(), "REPEAT_ALL");
        assert_eq!(SonosPlayMode::RepeatOne.as_upnp_str(), "REPEAT_ONE");
        assert_eq!(SonosPlayMode::Shuffle.as_upnp_str(), "SHUFFLE");
        assert_eq!(
            SonosPlayMode::ShuffleNoRepeat.as_upnp_str(),
            "SHUFFLE_NOREPEAT"
        );
        assert_eq!(
            SonosPlayMode::ShuffleRepeatOne.as_upnp_str(),
            "SHUFFLE_REPEAT_ONE"
        );
    }
}
