//! Single-session native local audio engine (`WorkerAudioEngine`).
//!
//! Runs `spotify_native::NativeAudioController` directly on the daemon's single
//! `NativeSession` (no duplicate AP login, no duplicate dealer WebSocket, no
//! `/proc/self/exe` subprocess hack). Stopping playback tears down the audio
//! decode/PulseAudio thread and frees 100% of decoder and sink buffers.

use anyhow::{Result, anyhow};
use spotify_core::artwork::validate_artwork_url;
use spotify_core::protocol::{
    AlbumRef, ArtistRef, MediaItem, MediaKind, PlaybackStatus, ReceiverLifecycle, RepeatMode,
};
use spotify_core::worker_protocol::WorkerEvent;
use spotify_native::{
    LoadedMediaMeta, NativeAudioController, NativePlayerCommand, NativePlayerConfig,
    NativePlayerEvent, NativeRepeat, NativeSession,
};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

#[derive(Clone)]
pub struct WorkerStartConfig {
    pub account_gen: u64,
    pub session: Arc<NativeSession>,
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub cache_dir: String,
    pub initial_volume: u16,
}

impl fmt::Debug for WorkerStartConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerStartConfig")
            .field("account_gen", &self.account_gen)
            .field("device_name", &self.device_name)
            .field("bitrate_kbps", &self.bitrate_kbps)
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
    fn into_native(self) -> NativePlayerCommand {
        match self {
            Self::Activate => NativePlayerCommand::Activate,
            Self::Play => NativePlayerCommand::Play,
            Self::Pause => NativePlayerCommand::Pause,
            Self::Toggle => NativePlayerCommand::Toggle,
            Self::Stop => NativePlayerCommand::Stop,
            Self::Next => NativePlayerCommand::Next,
            Self::Previous => NativePlayerCommand::Previous,
            Self::Seek { position_ms } => NativePlayerCommand::Seek { position_ms },
            Self::SetVolume { volume } => NativePlayerCommand::SetVolume { volume },
            Self::SetShuffle { enabled } => NativePlayerCommand::SetShuffle { enabled },
            Self::SetRepeat { mode } => NativePlayerCommand::SetRepeat {
                mode: match mode {
                    RepeatMode::Off => NativeRepeat::Off,
                    RepeatMode::Context => NativeRepeat::Context,
                    RepeatMode::Track => NativeRepeat::Track,
                },
            },
            Self::Load {
                context_uri,
                uris,
                offset_uri,
                offset_index,
                position_ms,
                play,
            } => NativePlayerCommand::Load {
                context_uri,
                uris,
                offset_uri,
                offset_index,
                position_ms,
                play,
            },
            Self::AddToQueue { uri } => NativePlayerCommand::AddToQueue { uri },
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
    MoveQueueEntry {
        worker_gen: u64,
        expected: Vec<String>,
        from: usize,
        to: usize,
        reply: oneshot::Sender<bool>,
    },
    Stop {
        reply: oneshot::Sender<()>,
    },
}

struct ActiveReceiver {
    worker_gen: u64,
    account_gen: u64,
    controller: NativeAudioController,
    event_task: tokio::task::JoinHandle<()>,
}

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

    pub async fn start(&self, config: WorkerStartConfig, restart: bool) -> Result<u64> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(SupervisorCmd::Start {
                config,
                restart,
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("audio supervisor unavailable"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("audio supervisor dropped start reply"))?
    }

    pub async fn send(&self, payload: WorkerPayload) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(SupervisorCmd::Send {
                payload,
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("audio supervisor unavailable"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("audio supervisor dropped command reply"))?
    }

    pub async fn move_queue_entry(
        &self,
        worker_gen: u64,
        expected: Vec<String>,
        from: usize,
        to: usize,
    ) -> Result<bool> {
        let (reply, result) = oneshot::channel();
        self.tx
            .send(SupervisorCmd::MoveQueueEntry {
                worker_gen,
                expected,
                from,
                to,
                reply,
            })
            .await
            .map_err(|_| anyhow!("audio supervisor unavailable"))?;
        tokio::time::timeout(std::time::Duration::from_secs(3), result)
            .await
            .map_err(|_| anyhow!("Queue move could not be confirmed"))?
            .map_err(|_| anyhow!("Local audio receiver stopped"))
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

async fn supervisor_loop(
    mut rx: mpsc::Receiver<SupervisorCmd>,
    events: broadcast::Sender<WorkerEvent>,
    lifecycle_tx: watch::Sender<ReceiverLifecycle>,
    current_gen: Arc<AtomicU64>,
) {
    let mut next_gen: u64 = 0;
    let mut active: Option<ActiveReceiver> = None;
    let (exited_tx, mut exited_rx) = mpsc::unbounded_channel::<(u64, Option<String>)>();

    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    SupervisorCmd::Start {
                        config,
                        restart,
                        reply,
                    } => {
                        if !restart
                            && let Some(ref cur) = active
                            && cur.account_gen == config.account_gen
                            && !cur.controller.is_finished()
                        {
                            let _ = reply.send(Ok(cur.worker_gen));
                            continue;
                        }
                        if let Some(old) = active.take() {
                            old.event_task.abort();
                            old.controller.shutdown_and_wait().await;
                        }

                        next_gen = next_gen.saturating_add(1);
                        let worker_gen = next_gen;
                        current_gen.store(worker_gen, Ordering::Release);
                        let _ = lifecycle_tx.send(ReceiverLifecycle::Starting);
                        let _ = events.send(WorkerEvent::Lifecycle {
                            worker_gen,
                            lifecycle: ReceiverLifecycle::Starting,
                            error_code: String::new(),
                            error_message: String::new(),
                        });

                        let native_cfg = NativePlayerConfig {
                            device_name: config.device_name,
                            bitrate_kbps: config.bitrate_kbps,
                            cache_dir: PathBuf::from(config.cache_dir),
                            initial_volume: config.initial_volume,
                        };
                        let (controller, evt_rx) =
                            NativeAudioController::start(Arc::clone(&config.session), native_cfg);
                        let event_task = tokio::spawn(forward_native_events(
                            worker_gen,
                            evt_rx,
                            events.clone(),
                            exited_tx.clone(),
                            config.initial_volume,
                        ));

                        active = Some(ActiveReceiver {
                            worker_gen,
                            account_gen: config.account_gen,
                            controller,
                            event_task,
                        });
                        let _ = lifecycle_tx.send(ReceiverLifecycle::Ready);
                        let _ = events.send(WorkerEvent::Lifecycle {
                            worker_gen,
                            lifecycle: ReceiverLifecycle::Ready,
                            error_code: String::new(),
                            error_message: String::new(),
                        });
                        let _ = reply.send(Ok(worker_gen));
                    }
                    SupervisorCmd::Send { payload, reply } => {
                        let res = match active.as_ref() {
                            Some(cur) if !cur.controller.is_finished() => cur
                                .controller
                                .send(payload.into_native())
                                .map_err(|e| anyhow!(e.to_string())),
                            _ => Err(anyhow!("local audio receiver is not running")),
                        };
                        let _ = reply.send(res);
                    }
                    SupervisorCmd::MoveQueueEntry {worker_gen, expected, from, to, reply} => {
                        if let Some(cur) = active.as_ref().filter(|cur| cur.worker_gen == worker_gen) {
                            let _ = cur.controller.send(NativePlayerCommand::MoveQueueEntry {expected, from, to, reply});
                        } else {
                            let _ = reply.send(false);
                        }
                    }
                    SupervisorCmd::Stop { reply } => {
                        if let Some(old) = active.take() {
                            old.event_task.abort();
                            old.controller.shutdown_and_wait().await;
                            let _ = lifecycle_tx.send(ReceiverLifecycle::Stopped);
                            let _ = events.send(WorkerEvent::Lifecycle {
                                worker_gen: old.worker_gen,
                                lifecycle: ReceiverLifecycle::Stopped,
                                error_code: String::new(),
                                error_message: String::new(),
                            });
                        } else {
                            let _ = lifecycle_tx.send(ReceiverLifecycle::Stopped);
                        }
                        let _ = reply.send(());
                    }
                }
            }
            Some((exited_gen, reason)) = exited_rx.recv() => {
                if active.as_ref().is_some_and(|a| a.worker_gen == exited_gen)
                    && let Some(old) = active.take()
                {
                    old.controller.shutdown_and_wait().await;
                    let (lifecycle, error_code, error_message) = match reason {
                        Some(msg) if !msg.is_empty() => (
                            ReceiverLifecycle::Error,
                            "worker_disconnected".to_string(),
                            msg,
                        ),
                        _ => (ReceiverLifecycle::Stopped, String::new(), String::new()),
                    };
                    let _ = lifecycle_tx.send(lifecycle);
                    let _ = events.send(WorkerEvent::Lifecycle {
                        worker_gen: old.worker_gen,
                        lifecycle,
                        error_code,
                        error_message,
                    });
                }
            }
        }
    }

    if let Some(old) = active.take() {
        old.event_task.abort();
        old.controller.shutdown_and_wait().await;
    }
}

async fn forward_native_events(
    worker_gen: u64,
    mut rx: mpsc::UnboundedReceiver<NativePlayerEvent>,
    out: broadcast::Sender<WorkerEvent>,
    exited_tx: mpsc::UnboundedSender<(u64, Option<String>)>,
    initial_volume: u16,
) {
    let mut exit_reason: Option<String> = None;
    let mut status = PlaybackStatus::Idle;
    let mut item: Option<MediaItem> = None;
    let mut occurrence_seq: u64 = 0;
    let mut occurrence_id = String::new();
    let mut position_ms: u32 = 0;
    let mut duration_ms: u32 = 0;
    let mut volume = initial_volume;
    let mut shuffle = false;
    let mut repeat = RepeatMode::Off;

    while let Some(evt) = rx.recv().await {
        let mut emit_playback = false;
        match evt {
            NativePlayerEvent::Loading {
                meta,
                position_ms: p,
            } => {
                let next_item = media_item_from_native(&meta);
                if item.as_ref().map(|i| i.uri.as_str()) != Some(next_item.uri.as_str()) {
                    occurrence_seq = occurrence_seq.wrapping_add(1);
                    occurrence_id = format!("local:{occurrence_seq}:{}", next_item.uri);
                }
                duration_ms = next_item.duration_ms;
                item = Some(next_item);
                status = PlaybackStatus::Loading;
                position_ms = p;
                emit_playback = true;
            }
            NativePlayerEvent::Playing {
                meta,
                position_ms: p,
            } => {
                let next_item = media_item_from_native(&meta);
                if item.as_ref().map(|i| i.uri.as_str()) != Some(next_item.uri.as_str()) {
                    occurrence_seq = occurrence_seq.wrapping_add(1);
                    occurrence_id = format!("local:{occurrence_seq}:{}", next_item.uri);
                }
                duration_ms = next_item.duration_ms;
                item = Some(next_item);
                status = PlaybackStatus::Playing;
                position_ms = p;
                emit_playback = true;
            }
            NativePlayerEvent::Paused {
                meta,
                position_ms: p,
            } => {
                let next_item = media_item_from_native(&meta);
                duration_ms = next_item.duration_ms;
                item = Some(next_item);
                status = PlaybackStatus::Paused;
                position_ms = p;
                emit_playback = true;
            }
            NativePlayerEvent::PositionChanged { position_ms: p } => {
                position_ms = p;
                emit_playback = true;
            }
            NativePlayerEvent::Stopped => {
                status = PlaybackStatus::Idle;
                position_ms = 0;
                item = None;
                occurrence_id.clear();
                duration_ms = 0;
                emit_playback = true;
            }
            NativePlayerEvent::EndOfTrack { .. } => {
                let _ = out.send(WorkerEvent::EndOfTrack {
                    worker_gen,
                    occurrence_id: occurrence_id.clone(),
                });
            }
            NativePlayerEvent::VolumeChanged { volume: v } => {
                volume = v;
                emit_playback = true;
            }
            NativePlayerEvent::ShuffleChanged { shuffle: s } => {
                shuffle = s;
                emit_playback = true;
            }
            NativePlayerEvent::RepeatChanged { repeat: r } => {
                repeat = match r {
                    NativeRepeat::Off => RepeatMode::Off,
                    NativeRepeat::Context => RepeatMode::Context,
                    NativeRepeat::Track => RepeatMode::Track,
                };
                emit_playback = true;
            }
            NativePlayerEvent::AudioKeyUnavailable { message } => {
                status = PlaybackStatus::Error;
                let _ = out.send(WorkerEvent::AudioKeyUnavailable {
                    worker_gen,
                    message,
                });
                emit_playback = true;
            }
            NativePlayerEvent::Error { message } => {
                log::warn!("Native audio engine error: {message}");
                status = PlaybackStatus::Error;
                emit_playback = true;
            }
            NativePlayerEvent::Disconnected { reason } => {
                exit_reason = Some(reason.clone());
                let _ = out.send(WorkerEvent::SessionDisconnected { worker_gen, reason });
                break;
            }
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
            let _ = out.send(WorkerEvent::Playback {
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
            });
        }
    }
    let _ = exited_tx.send((worker_gen, exit_reason));
}

fn media_item_from_native(meta: &LoadedMediaMeta) -> MediaItem {
    let artwork_url = validate_artwork_url(&meta.artwork_url).unwrap_or_default();
    let artists: Vec<ArtistRef> = meta
        .artists
        .iter()
        .map(|(id, uri, name)| ArtistRef {
            id: id.clone(),
            uri: uri.clone(),
            name: name.clone(),
        })
        .collect();
    let album = meta.album.as_ref().map(|(id, uri, name)| AlbumRef {
        id: id.clone(),
        uri: uri.clone(),
        name: name.clone(),
    });
    MediaItem {
        kind: if meta.is_episode {
            MediaKind::Episode
        } else {
            MediaKind::Track
        },
        id: meta.id.clone(),
        uri: meta.uri.clone(),
        name: meta.name.clone(),
        subtitle: meta.subtitle.clone(),
        artists,
        album,
        duration_ms: meta.duration_ms,
        artwork_url,
        playable: true,
        explicit: meta.explicit,
        ..Default::default()
    }
}
