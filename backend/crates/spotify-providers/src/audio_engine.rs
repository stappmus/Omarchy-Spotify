//! Isolated same-binary local audio worker (`AudioEngine` abstraction).
//!
//! A single-owner `WorkerSupervisor` task manages the `/proc/self/exe audio-worker`
//! child process over private stdin/stdout pipes. Audio/PipeWire failures or
//! librespot `process::exit` paths remain isolated from browsing and remote
//! control, every worker instance carries a monotonic `worker_gen`, and every
//! playback command is acknowledged via `cmd_id`.

use anyhow::{Context, Result, anyhow, bail};
use librespot_connect::{ConnectConfig, LoadRequest, LoadRequestOptions, PlayingTrack, Spirc};
use librespot_core::{
    SpotifyUri,
    authentication::Credentials,
    cache::Cache,
    config::{DeviceType, SessionConfig},
    session::Session,
};
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_playback::{
    audio_backend,
    config::{AudioFormat, Bitrate, PlayerConfig},
    mixer::{self, MixerConfig},
    player::{Player, PlayerEvent},
};
use librespot_protocol::authentication::AuthenticationType;
use spotify_core::artwork::validate_artwork_url;
use spotify_core::protocol::{
    AlbumRef, ArtistRef, MediaItem, MediaKind, PlaybackStatus, ReceiverLifecycle, RepeatMode,
};
use spotify_core::worker_protocol::{WorkerCommand, WorkerEvent};
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::Instant;

const AUDIO_KEY_UNAVAILABLE_MESSAGE: &str = "Spotify did not provide the audio key required to play this track on this computer. Try another Spotify Connect device.";
const WORKER_START_TIMEOUT: Duration = Duration::from_secs(12);
const WORKER_CMD_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct WorkerStartConfig {
    pub account_gen: u64,
    pub device_id: String,
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub cache_dir: String,
    pub username: String,
    pub auth_type: i32,
    pub auth_data: Vec<u8>,
    pub initial_volume: u16,
}

impl fmt::Debug for WorkerStartConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerStartConfig")
            .field("account_gen", &self.account_gen)
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("bitrate_kbps", &self.bitrate_kbps)
            .field("credentials", &"[redacted]")
            .finish()
    }
}

#[derive(Clone, Debug)]
pub enum WorkerPayload {
    Activate,
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    Seek {
        position_ms: u32,
    },
    SetVolume {
        volume: u16,
    },
    SetShuffle {
        enabled: bool,
    },
    SetRepeat {
        mode: RepeatMode,
    },
    Load {
        context_uri: Option<String>,
        uris: Vec<String>,
        offset_uri: Option<String>,
        offset_index: Option<u32>,
        position_ms: u32,
        play: bool,
    },
    AddToQueue {
        uri: String,
    },
}

impl WorkerPayload {
    fn into_command(self, cmd_id: u64) -> WorkerCommand {
        match self {
            Self::Activate => WorkerCommand::Activate { cmd_id },
            Self::Play => WorkerCommand::Play { cmd_id },
            Self::Pause => WorkerCommand::Pause { cmd_id },
            Self::Toggle => WorkerCommand::Toggle { cmd_id },
            Self::Stop => WorkerCommand::Stop { cmd_id },
            Self::Next => WorkerCommand::Next { cmd_id },
            Self::Previous => WorkerCommand::Previous { cmd_id },
            Self::Seek { position_ms } => WorkerCommand::Seek {
                cmd_id,
                position_ms,
            },
            Self::SetVolume { volume } => WorkerCommand::SetVolume { cmd_id, volume },
            Self::SetShuffle { enabled } => WorkerCommand::SetShuffle { cmd_id, enabled },
            Self::SetRepeat { mode } => WorkerCommand::SetRepeat { cmd_id, mode },
            Self::Load {
                context_uri,
                uris,
                offset_uri,
                offset_index,
                position_ms,
                play,
            } => WorkerCommand::Load {
                cmd_id,
                context_uri,
                uris,
                offset_uri,
                offset_index,
                position_ms,
                play,
            },
            Self::AddToQueue { uri } => WorkerCommand::AddToQueue { cmd_id, uri },
        }
    }
}

enum SupervisorCmd {
    Start {
        config: WorkerStartConfig,
        restart: bool,
        reply: oneshot::Sender<Result<u64>>,
    },
    Send {
        payload: WorkerPayload,
        reply: oneshot::Sender<Result<()>>,
    },
    Stop {
        reply: oneshot::Sender<()>,
    },
}

struct ActiveWorker {
    worker_gen: u64,
    account_gen: u64,
    child: Child,
    stdin: ChildStdin,
    stdout_lines: Lines<BufReader<ChildStdout>>,
    lifecycle: ReceiverLifecycle,
    ready_waiters: Vec<oneshot::Sender<Result<u64>>>,
    pending_cmds: HashMap<u64, oneshot::Sender<Result<()>>>,
    start_deadline: Option<Instant>,
}

/// Daemon-side handle communicating with the single-owner `WorkerSupervisor` task.
#[derive(Clone)]
pub struct WorkerAudioEngine {
    tx: mpsc::Sender<SupervisorCmd>,
    events: broadcast::Sender<WorkerEvent>,
    lifecycle: watch::Receiver<ReceiverLifecycle>,
    current_gen: Arc<AtomicU64>,
}

impl WorkerAudioEngine {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel(64);
        let (events, _) = broadcast::channel(256);
        let (lifecycle_tx, lifecycle_rx) = watch::channel(ReceiverLifecycle::Stopped);
        let current_gen = Arc::new(AtomicU64::new(0));
        tokio::spawn(supervisor_loop(
            rx,
            events.clone(),
            lifecycle_tx,
            Arc::clone(&current_gen),
        ));
        Self {
            tx,
            events,
            lifecycle: lifecycle_rx,
            current_gen,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<WorkerEvent> {
        self.events.subscribe()
    }

    pub fn lifecycle(&self) -> ReceiverLifecycle {
        *self.lifecycle.borrow()
    }

    pub fn is_ready(&self) -> bool {
        self.lifecycle() == ReceiverLifecycle::Ready
    }

    pub fn is_running(&self) -> bool {
        matches!(
            self.lifecycle(),
            ReceiverLifecycle::Starting | ReceiverLifecycle::Ready
        )
    }

    pub fn current_gen(&self) -> u64 {
        self.current_gen.load(Ordering::Acquire)
    }

    /// Starts the isolated audio worker if not already running (single-flight)
    /// and waits until it reports `Ready` or fails/times out.
    pub async fn start(&self, config: WorkerStartConfig, restart: bool) -> Result<u64> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(SupervisorCmd::Start {
                config,
                restart,
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("audio worker supervisor is unavailable"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("audio worker supervisor dropped startup reply"))?
    }

    /// Sends a playback command to the running worker and awaits its explicit
    /// `CommandResult` acknowledgment (or fails on timeout / worker exit).
    pub async fn send(&self, payload: WorkerPayload) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(SupervisorCmd::Send {
                payload,
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("audio worker supervisor is unavailable"))?;
        tokio::time::timeout(WORKER_CMD_TIMEOUT, reply_rx)
            .await
            .map_err(|_| anyhow!("local audio worker timed out acknowledging command"))?
            .map_err(|_| anyhow!("local audio worker exited before acknowledging command"))?
    }

    pub async fn stop(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(SupervisorCmd::Stop { reply: reply_tx })
            .await
            .is_ok()
        {
            let _ = reply_rx.await;
        }
    }
}

impl Default for WorkerAudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

fn self_exe_path() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        PathBuf::from("/proc/self/exe")
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/proc/self/exe"))
    }
}

async fn write_worker_cmd(stdin: &mut ChildStdin, cmd: &WorkerCommand) -> Result<()> {
    let mut bytes = serde_json::to_vec(cmd)?;
    bytes.push(b'\n');
    stdin.write_all(&bytes).await?;
    stdin.flush().await?;
    Ok(())
}

async fn teardown_worker(
    mut worker: ActiveWorker,
    reason: &str,
    lifecycle_tx: &watch::Sender<ReceiverLifecycle>,
    current_gen: &AtomicU64,
    events: &broadcast::Sender<WorkerEvent>,
    emit_stopped: bool,
) {
    for waiter in worker.ready_waiters.drain(..) {
        let _ = waiter.send(Err(anyhow!("{reason}")));
    }
    for (_, waiter) in worker.pending_cmds.drain() {
        let _ = waiter.send(Err(anyhow!("{reason}")));
    }
    let _ = write_worker_cmd(&mut worker.stdin, &WorkerCommand::Shutdown).await;
    drop(worker.stdin);
    if tokio::time::timeout(Duration::from_secs(2), worker.child.wait())
        .await
        .is_err()
    {
        let _ = worker.child.kill().await;
        let _ = worker.child.wait().await;
    }
    current_gen.store(0, Ordering::Release);
    let _ = lifecycle_tx.send(ReceiverLifecycle::Stopped);
    if emit_stopped {
        let _ = events.send(WorkerEvent::Lifecycle {
            worker_gen: worker.worker_gen,
            lifecycle: ReceiverLifecycle::Stopped,
            error_code: String::new(),
            error_message: String::new(),
        });
    }
}

async fn supervisor_loop(
    mut cmd_rx: mpsc::Receiver<SupervisorCmd>,
    events: broadcast::Sender<WorkerEvent>,
    lifecycle_tx: watch::Sender<ReceiverLifecycle>,
    current_gen: Arc<AtomicU64>,
) {
    let mut active: Option<ActiveWorker> = None;
    let mut next_worker_gen: u64 = 0;
    let mut next_cmd_id: u64 = 0;

    loop {
        let deadline = active.as_ref().and_then(|w| w.start_deadline);
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    if let Some(worker) = active.take() {
                        teardown_worker(worker, "supervisor shutting down", &lifecycle_tx, &current_gen, &events, false).await;
                    }
                    break;
                };
                match cmd {
                    SupervisorCmd::Start { config, restart, reply } => {
                        if !restart
                            && let Some(worker) = active.as_mut()
                            && worker.account_gen == config.account_gen
                        {
                            match worker.lifecycle {
                                ReceiverLifecycle::Ready => {
                                    let _ = reply.send(Ok(worker.worker_gen));
                                    continue;
                                }
                                ReceiverLifecycle::Starting => {
                                    worker.ready_waiters.push(reply);
                                    continue;
                                }
                                ReceiverLifecycle::Stopped
                                | ReceiverLifecycle::Recovering
                                | ReceiverLifecycle::Error => {}
                            }
                        }
                        if let Some(old) = active.take() {
                            teardown_worker(old, "local audio worker restarted", &lifecycle_tx, &current_gen, &events, true).await;
                        }
                        next_worker_gen = next_worker_gen.wrapping_add(1).max(1);
                        let worker_gen = next_worker_gen;
                        let spawn_res = Command::new(self_exe_path())
                            .arg("audio-worker")
                            .env("PULSE_LATENCY_MSEC", "30")
                            .env("TOKIO_WORKER_THREADS", "2")
                            .stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::inherit())
                            .kill_on_drop(true)
                            .spawn();
                        let mut child = match spawn_res {
                            Ok(child) => child,
                            Err(err) => {
                                let _ = reply.send(Err(anyhow!("failed to spawn isolated audio worker: {err}")));
                                continue;
                            }
                        };
                        let Some(mut stdin) = child.stdin.take() else {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            let _ = reply.send(Err(anyhow!("audio worker stdin missing")));
                            continue;
                        };
                        let Some(stdout) = child.stdout.take() else {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            let _ = reply.send(Err(anyhow!("audio worker stdout missing")));
                            continue;
                        };
                        let start_cmd = WorkerCommand::Start {
                            worker_gen,
                            device_id: config.device_id,
                            device_name: config.device_name,
                            bitrate_kbps: config.bitrate_kbps,
                            cache_dir: config.cache_dir,
                            username: config.username,
                            auth_type: config.auth_type,
                            auth_data: config.auth_data,
                            initial_volume: config.initial_volume,
                        };
                        if let Err(err) = write_worker_cmd(&mut stdin, &start_cmd).await {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            let _ = reply.send(Err(anyhow!("failed to initialize audio worker: {err}")));
                            continue;
                        }
                        current_gen.store(worker_gen, Ordering::Release);
                        let _ = lifecycle_tx.send(ReceiverLifecycle::Starting);
                        let _ = events.send(WorkerEvent::Lifecycle {
                            worker_gen,
                            lifecycle: ReceiverLifecycle::Starting,
                            error_code: String::new(),
                            error_message: String::new(),
                        });
                        active = Some(ActiveWorker {
                            worker_gen,
                            account_gen: config.account_gen,
                            child,
                            stdin,
                            stdout_lines: BufReader::new(stdout).lines(),
                            lifecycle: ReceiverLifecycle::Starting,
                            ready_waiters: vec![reply],
                            pending_cmds: HashMap::new(),
                            start_deadline: Some(Instant::now() + WORKER_START_TIMEOUT),
                        });
                    }
                    SupervisorCmd::Send { payload, reply } => {
                        let Some(worker) = active.as_mut() else {
                            let _ = reply.send(Err(anyhow!("local audio worker is not running")));
                            continue;
                        };
                        if worker.lifecycle != ReceiverLifecycle::Ready {
                            let _ = reply.send(Err(anyhow!("local audio worker is not ready yet")));
                            continue;
                        }
                        next_cmd_id = next_cmd_id.wrapping_add(1).max(1);
                        let cmd_id = next_cmd_id;
                        let cmd = payload.into_command(cmd_id);
                        if let Err(err) = write_worker_cmd(&mut worker.stdin, &cmd).await {
                            let _ = reply.send(Err(anyhow!("failed to write worker command: {err}")));
                            let dead = active.take().unwrap();
                            teardown_worker(dead, "local audio worker pipe broken", &lifecycle_tx, &current_gen, &events, true).await;
                            continue;
                        }
                        worker.pending_cmds.insert(cmd_id, reply);
                    }
                    SupervisorCmd::Stop { reply } => {
                        if let Some(worker) = active.take() {
                            teardown_worker(worker, "local audio worker stopped", &lifecycle_tx, &current_gen, &events, true).await;
                        }
                        let _ = reply.send(());
                    }
                }
            }
            line_res = async {
                active.as_mut().unwrap().stdout_lines.next_line().await
            }, if active.is_some() => {
                match line_res {
                    Ok(Some(raw)) => {
                        let Ok(evt) = serde_json::from_str::<WorkerEvent>(&raw) else {
                            continue;
                        };
                        let expected_gen = active.as_ref().map(|w| w.worker_gen).unwrap_or(0);
                        if evt.worker_gen() != expected_gen {
                            continue;
                        }
                        let mut should_teardown: Option<String> = None;
                        if let Some(worker) = active.as_mut() {
                            match &evt {
                                WorkerEvent::Lifecycle { lifecycle, error_message, .. } => {
                                    worker.lifecycle = *lifecycle;
                                    let _ = lifecycle_tx.send(*lifecycle);
                                    if *lifecycle == ReceiverLifecycle::Ready {
                                        worker.start_deadline = None;
                                        for waiter in worker.ready_waiters.drain(..) {
                                            let _ = waiter.send(Ok(worker.worker_gen));
                                        }
                                    } else if *lifecycle == ReceiverLifecycle::Error {
                                        worker.start_deadline = None;
                                        let msg = if error_message.is_empty() {
                                            "Local audio worker failed to start".to_string()
                                        } else {
                                            error_message.clone()
                                        };
                                        for waiter in worker.ready_waiters.drain(..) {
                                            let _ = waiter.send(Err(anyhow!("{msg}")));
                                        }
                                        should_teardown = Some(msg);
                                    }
                                }
                                WorkerEvent::CommandResult { cmd_id, ok, error_message, .. } => {
                                    if let Some(waiter) = worker.pending_cmds.remove(cmd_id) {
                                        if *ok {
                                            let _ = waiter.send(Ok(()));
                                        } else {
                                            let msg = if error_message.is_empty() {
                                                "Local playback command failed".to_string()
                                            } else {
                                                error_message.clone()
                                            };
                                            let _ = waiter.send(Err(anyhow!("{msg}")));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        let _ = events.send(evt);
                        if let Some(reason) = should_teardown
                            && let Some(dead) = active.take() {
                                teardown_worker(dead, &reason, &lifecycle_tx, &current_gen, &events, false).await;
                            }
                    }
                    Ok(None) | Err(_) => {
                        if let Some(dead) = active.take() {
                            if dead.lifecycle == ReceiverLifecycle::Ready {
                                let _ = events.send(WorkerEvent::SessionDisconnected {
                                    worker_gen: dead.worker_gen,
                                    reason: "Local audio worker exited unexpectedly".into(),
                                });
                            }
                            teardown_worker(dead, "local audio worker exited unexpectedly", &lifecycle_tx, &current_gen, &events, true).await;
                        }
                    }
                }
            }
            _ = async {
                tokio::time::sleep_until(deadline.unwrap()).await
            }, if deadline.is_some() => {
                if let Some(dead) = active.take() {
                    let worker_gen = dead.worker_gen;
                    let _ = events.send(WorkerEvent::Lifecycle {
                        worker_gen,
                        lifecycle: ReceiverLifecycle::Error,
                        error_code: "receiver_error".into(),
                        error_message: "Local playback timed out while starting.".into(),
                    });
                    teardown_worker(dead, "local audio worker timed out while starting", &lifecycle_tx, &current_gen, &events, true).await;
                }
            }
        }
    }
}

/// Entry point executed inside the isolated `audio-worker` child process.
pub async fn run_audio_worker() -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let Some(first_line) = lines.next_line().await? else {
        return Ok(());
    };
    let start_cmd: WorkerCommand =
        serde_json::from_str(&first_line).context("expected WorkerCommand::Start")?;
    let WorkerCommand::Start {
        worker_gen,
        device_id,
        device_name,
        bitrate_kbps,
        cache_dir,
        username,
        auth_type,
        auth_data,
        initial_volume,
    } = start_cmd
    else {
        bail!("first worker message must be Start");
    };

    let (out_tx, mut out_rx) = mpsc::channel::<WorkerEvent>(128);
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(evt) = out_rx.recv().await {
            if let Ok(mut bytes) = serde_json::to_vec(&evt) {
                bytes.push(b'\n');
                if stdout.write_all(&bytes).await.is_err() {
                    break;
                }
                let _ = stdout.flush().await;
            }
        }
    });

    let _ = out_tx
        .send(WorkerEvent::Lifecycle {
            worker_gen,
            lifecycle: ReceiverLifecycle::Starting,
            error_code: String::new(),
            error_message: String::new(),
        })
        .await;

    let auth_type =
        <AuthenticationType as protobuf::Enum>::from_i32(auth_type).context("invalid auth_type")?;
    let credentials = Credentials {
        username: Some(username),
        auth_type,
        auth_data,
    };

    // Pass `None` for credentials_location so librespot NEVER writes credentials
    // directly behind the daemon's CredentialVault.
    let audio_dir = PathBuf::from(&cache_dir);
    let _ = std::fs::create_dir_all(&audio_dir);
    let runtime_cache = Cache::new(
        None::<&std::path::Path>,
        Some(audio_dir.as_path()),
        Some(audio_dir.as_path()),
        Some(1_073_741_824),
    )
    .context("failed to open audio cache")?;

    let mut session_config = SessionConfig {
        device_id,
        ap_port: Some(443),
        autoplay: Some(true),
        ..SessionConfig::default()
    };
    session_config.tmp_dir = std::env::temp_dir();

    let bitrate = match bitrate_kbps {
        96 => Bitrate::Bitrate96,
        160 => Bitrate::Bitrate160,
        _ => Bitrate::Bitrate320,
    };
    let mut player_config = PlayerConfig {
        bitrate,
        position_update_interval: Some(Duration::from_secs(1)),
        ..PlayerConfig::default()
    };
    player_config.gapless = true;

    let sink_builder = audio_backend::find(Some("pulseaudio".to_string()))
        .ok_or_else(|| anyhow::anyhow!("pulseaudio backend was not compiled in"))?;
    let mixer_builder = mixer::find(Some("softvol"))
        .ok_or_else(|| anyhow::anyhow!("soft volume mixer was not compiled in"))?;
    let mixer = mixer_builder(MixerConfig::default()).context("failed to create soft mixer")?;

    let session = Session::new(session_config, Some(runtime_cache));
    let player = Player::new(
        player_config,
        session.clone(),
        mixer.get_soft_volume(),
        move || sink_builder(None, AudioFormat::S16),
    );
    let events = player.get_player_event_channel();

    let connect_config = ConnectConfig {
        name: device_name,
        device_type: DeviceType::Computer,
        initial_volume,
        disable_volume: false,
        volume_steps: 64,
        ..ConnectConfig::default()
    };

    let (spirc, spirc_task) = match Spirc::new(
        connect_config,
        session.clone(),
        credentials,
        Arc::clone(&player),
        Arc::clone(&mixer),
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            let _ = out_tx
                .send(WorkerEvent::Lifecycle {
                    worker_gen,
                    lifecycle: ReceiverLifecycle::Error,
                    error_code: "receiver_error".into(),
                    error_message: format!("Local playback failed to connect: {err}"),
                })
                .await;
            drop(out_tx);
            let _ = writer.await;
            return Err(err.into());
        }
    };
    let spirc = Arc::new(spirc);

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let evt_tx = out_tx.clone();
    let event_task = tokio::spawn(forward_player_events(
        worker_gen,
        events,
        evt_tx,
        initial_volume,
    ));
    let spirc_handle = tokio::spawn(spirc_task);
    // Allow spirc_task to enter its poll loop before announcing Ready (H7).
    tokio::task::yield_now().await;

    let _ = out_tx
        .send(WorkerEvent::Lifecycle {
            worker_gen,
            lifecycle: ReceiverLifecycle::Ready,
            error_code: String::new(),
            error_message: String::new(),
        })
        .await;

    let spirc_cmd = Arc::clone(&spirc);
    let cmd_out = out_tx.clone();
    let cmd_task = tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(cmd) = serde_json::from_str::<WorkerCommand>(&line) else {
                continue;
            };
            if matches!(cmd, WorkerCommand::Shutdown) {
                let _ = spirc_cmd.disconnect(false);
                let _ = spirc_cmd.shutdown();
                let _ = shutdown_tx.send(true);
                break;
            }
            let cmd_id = command_id(&cmd);
            let result = execute_worker_command(&spirc_cmd, cmd);
            if let Some(cmd_id) = cmd_id {
                let evt = match result {
                    Ok(()) => WorkerEvent::CommandResult {
                        worker_gen,
                        cmd_id,
                        ok: true,
                        error_code: String::new(),
                        error_message: String::new(),
                    },
                    Err(err) => {
                        log::warn!("audio-worker command {cmd_id} failed: {err:#}");
                        WorkerEvent::CommandResult {
                            worker_gen,
                            cmd_id,
                            ok: false,
                            error_code: "receiver_error".into(),
                            error_message: err.to_string(),
                        }
                    }
                };
                let _ = cmd_out.send(evt).await;
            }
        }
        let _ = shutdown_tx.send(true);
    });

    tokio::select! {
        _ = spirc_handle => {
            let _ = out_tx.send(WorkerEvent::SessionDisconnected {
                worker_gen,
                reason: "Spotify audio session ended".into(),
            }).await;
        }
        _ = shutdown_rx.changed() => {}
    }

    cmd_task.abort();
    event_task.abort();
    let _ = spirc.shutdown();
    session.shutdown();
    drop(out_tx);
    let _ = writer.await;
    Ok(())
}

fn command_id(cmd: &WorkerCommand) -> Option<u64> {
    match cmd {
        WorkerCommand::Activate { cmd_id }
        | WorkerCommand::Play { cmd_id }
        | WorkerCommand::Pause { cmd_id }
        | WorkerCommand::Toggle { cmd_id }
        | WorkerCommand::Stop { cmd_id }
        | WorkerCommand::Next { cmd_id }
        | WorkerCommand::Previous { cmd_id }
        | WorkerCommand::Seek { cmd_id, .. }
        | WorkerCommand::SetVolume { cmd_id, .. }
        | WorkerCommand::SetShuffle { cmd_id, .. }
        | WorkerCommand::SetRepeat { cmd_id, .. }
        | WorkerCommand::Load { cmd_id, .. }
        | WorkerCommand::AddToQueue { cmd_id, .. } => Some(*cmd_id),
        WorkerCommand::Start { .. } | WorkerCommand::Shutdown => None,
    }
}

fn execute_worker_command(spirc: &Spirc, cmd: WorkerCommand) -> Result<()> {
    match cmd {
        WorkerCommand::Activate { .. } => spirc.activate()?,
        WorkerCommand::Play { .. } => {
            spirc.activate()?;
            spirc.play()?;
        }
        WorkerCommand::Pause { .. } => spirc.pause()?,
        WorkerCommand::Toggle { .. } => {
            spirc.activate()?;
            spirc.play_pause()?;
        }
        WorkerCommand::Stop { .. } => spirc.disconnect(false)?,
        WorkerCommand::Next { .. } => {
            spirc.activate()?;
            spirc.next()?;
        }
        WorkerCommand::Previous { .. } => {
            spirc.activate()?;
            spirc.prev()?;
        }
        WorkerCommand::Seek { position_ms, .. } => {
            spirc.activate()?;
            spirc.set_position_ms(position_ms)?;
        }
        WorkerCommand::SetVolume { volume, .. } => {
            spirc.activate()?;
            spirc.set_volume(volume)?;
        }
        WorkerCommand::SetShuffle { enabled, .. } => {
            spirc.activate()?;
            spirc.shuffle(enabled)?;
        }
        WorkerCommand::SetRepeat { mode, .. } => {
            spirc.activate()?;
            match mode {
                RepeatMode::Off => {
                    spirc.repeat_track(false)?;
                    spirc.repeat(false)?;
                }
                RepeatMode::Context => {
                    spirc.repeat_track(false)?;
                    spirc.repeat(true)?;
                }
                RepeatMode::Track => {
                    spirc.repeat(false)?;
                    spirc.repeat_track(true)?;
                }
            }
        }
        WorkerCommand::Load {
            context_uri,
            uris,
            offset_uri,
            offset_index,
            position_ms,
            play,
            ..
        } => {
            let playing_track = offset_uri
                .map(PlayingTrack::Uri)
                .or_else(|| offset_index.map(PlayingTrack::Index));
            let options = LoadRequestOptions {
                start_playing: play,
                seek_to: position_ms,
                playing_track,
                ..LoadRequestOptions::default()
            };
            let request = if let Some(ctx) = context_uri {
                LoadRequest::from_context_uri(ctx, options)
            } else if !uris.is_empty() {
                LoadRequest::from_tracks(uris, options)
            } else {
                bail!("load requires context_uri or uris");
            };
            spirc.activate()?;
            spirc.load(request)?;
        }
        WorkerCommand::AddToQueue { uri, .. } => {
            let uri = SpotifyUri::from_uri(&uri).context("invalid Spotify URI")?;
            spirc.activate()?;
            spirc.add_to_queue(uri)?;
        }
        WorkerCommand::Start { .. } | WorkerCommand::Shutdown => {}
    }
    Ok(())
}

async fn forward_player_events(
    worker_gen: u64,
    mut events: mpsc::UnboundedReceiver<PlayerEvent>,
    out: mpsc::Sender<WorkerEvent>,
    initial_volume: u16,
) {
    let mut play_request_id: Option<u64> = None;
    let mut status = PlaybackStatus::Idle;
    let mut item: Option<MediaItem> = None;
    let mut occurrence_seq: u64 = 0;
    let mut occurrence_id = String::new();
    let mut position_ms: u32 = 0;
    let mut duration_ms: u32 = 0;
    let mut volume = initial_volume;
    let mut shuffle = false;
    let mut repeat = RepeatMode::Off;

    while let Some(event) = events.recv().await {
        if let PlayerEvent::PlayRequestIdChanged {
            play_request_id: next,
        } = &event
        {
            play_request_id = Some(*next);
            continue;
        }
        if play_request_id
            .zip(event.get_play_request_id())
            .is_some_and(|(cur, ev)| cur != ev)
        {
            continue;
        }

        let mut emit_playback = false;
        match event {
            PlayerEvent::Stopped { .. } => {
                status = PlaybackStatus::Idle;
                position_ms = 0;
                item = None;
                occurrence_id.clear();
                duration_ms = 0;
                emit_playback = true;
            }
            PlayerEvent::Loading {
                position_ms: pos, ..
            } => {
                if status == PlaybackStatus::Idle {
                    status = PlaybackStatus::Loading;
                }
                position_ms = pos;
                emit_playback = true;
            }
            PlayerEvent::Playing {
                position_ms: pos, ..
            } => {
                status = PlaybackStatus::Playing;
                position_ms = pos;
                emit_playback = true;
            }
            PlayerEvent::Paused {
                position_ms: pos, ..
            } => {
                status = PlaybackStatus::Paused;
                position_ms = pos;
                emit_playback = true;
            }
            PlayerEvent::PositionChanged {
                position_ms: pos, ..
            }
            | PlayerEvent::PositionCorrection {
                position_ms: pos, ..
            }
            | PlayerEvent::Seeked {
                position_ms: pos, ..
            } => {
                position_ms = pos;
                emit_playback = true;
            }
            PlayerEvent::VolumeChanged { volume: next } => {
                volume = next;
                emit_playback = true;
            }
            PlayerEvent::ShuffleChanged { shuffle: next } => {
                shuffle = next;
                emit_playback = true;
            }
            PlayerEvent::RepeatChanged { context, track } => {
                repeat = if track {
                    RepeatMode::Track
                } else if context {
                    RepeatMode::Context
                } else {
                    RepeatMode::Off
                };
                emit_playback = true;
            }
            PlayerEvent::TrackChanged { audio_item } => {
                occurrence_seq = occurrence_seq.wrapping_add(1);
                occurrence_id = format!("local:{occurrence_seq}:{}", audio_item.uri);
                duration_ms = audio_item.duration_ms;
                item = Some(media_item_from_audio_item(&audio_item));
                emit_playback = true;
            }
            PlayerEvent::EndOfTrack { .. } => {
                let _ = out
                    .send(WorkerEvent::EndOfTrack {
                        worker_gen,
                        occurrence_id: occurrence_id.clone(),
                    })
                    .await;
            }
            PlayerEvent::AudioKeyUnavailable { .. } => {
                status = PlaybackStatus::Error;
                let _ = out
                    .send(WorkerEvent::AudioKeyUnavailable {
                        worker_gen,
                        message: AUDIO_KEY_UNAVAILABLE_MESSAGE.to_string(),
                    })
                    .await;
            }
            _ => {}
        }

        if emit_playback {
            let has_loaded_media = item.is_some()
                && matches!(
                    status,
                    PlaybackStatus::Playing
                        | PlaybackStatus::Paused
                        | PlaybackStatus::Loading
                        | PlaybackStatus::Buffering
                );
            let _ = out
                .send(WorkerEvent::Playback {
                    worker_gen,
                    status,
                    item: item.clone().map(Box::new),
                    occurrence_id: occurrence_id.clone(),
                    position_ms,
                    duration_ms,
                    observed_at_ms: chrono::Utc::now().timestamp_millis(),
                    volume,
                    shuffle,
                    repeat,
                    has_loaded_media,
                })
                .await;
        }
    }
}

fn media_item_from_audio_item(audio: &AudioItem) -> MediaItem {
    let artwork_url = audio
        .covers
        .first()
        .and_then(|c| validate_artwork_url(&c.url))
        .unwrap_or_default();
    let id = audio.track_id.to_id();
    match &audio.unique_fields {
        UniqueFields::Track { artists, album, .. } => {
            let artist_refs: Vec<ArtistRef> = artists
                .iter()
                .map(|a| ArtistRef {
                    id: a.id.to_id(),
                    uri: a.id.to_uri(),
                    name: a.name.clone(),
                })
                .collect();
            let subtitle = artist_refs
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            MediaItem {
                kind: MediaKind::Track,
                id,
                uri: audio.uri.clone(),
                name: audio.name.clone(),
                subtitle,
                artists: artist_refs,
                album: Some(AlbumRef {
                    id: String::new(),
                    uri: String::new(),
                    name: album.clone(),
                }),
                duration_ms: audio.duration_ms,
                artwork_url,
                playable: true,
                explicit: audio.is_explicit,
                ..Default::default()
            }
        }
        UniqueFields::Episode { show_name, .. } => MediaItem {
            kind: MediaKind::Episode,
            id,
            uri: audio.uri.clone(),
            name: audio.name.clone(),
            subtitle: show_name.clone(),
            duration_ms: audio.duration_ms,
            artwork_url,
            playable: true,
            explicit: audio.is_explicit,
            ..Default::default()
        },
        UniqueFields::Local { artists, album, .. } => MediaItem {
            kind: MediaKind::Track,
            id,
            uri: audio.uri.clone(),
            name: audio.name.clone(),
            subtitle: artists.clone().unwrap_or_default(),
            album: album.clone().map(|name| AlbumRef {
                id: String::new(),
                uri: String::new(),
                name,
            }),
            duration_ms: audio.duration_ms,
            artwork_url,
            playable: true,
            ..Default::default()
        },
    }
}
