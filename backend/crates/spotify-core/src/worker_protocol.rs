//! Private NDJSON protocol between `spotify-daemon` and its isolated
//! `audio-worker` child process over private stdin/stdout pipes.

use crate::protocol::{MediaItem, PlaybackStatus, ReceiverLifecycle, RepeatMode};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum WorkerCommand {
    Start {
        worker_gen: u64,
        device_id: String,
        device_name: String,
        bitrate_kbps: u16,
        cache_dir: String,
        /// Reusable credential payload passed strictly over private stdin.
        /// Never logged or persisted by the audio worker.
        username: String,
        auth_type: i32,
        auth_data: Vec<u8>,
        initial_volume: u16,
    },
    Activate {
        cmd_id: u64,
    },
    Play {
        cmd_id: u64,
    },
    Pause {
        cmd_id: u64,
    },
    Toggle {
        cmd_id: u64,
    },
    Stop {
        cmd_id: u64,
    },
    Next {
        cmd_id: u64,
    },
    Previous {
        cmd_id: u64,
    },
    Seek {
        cmd_id: u64,
        position_ms: u32,
    },
    SetVolume {
        cmd_id: u64,
        volume: u16,
    },
    SetShuffle {
        cmd_id: u64,
        enabled: bool,
    },
    SetRepeat {
        cmd_id: u64,
        mode: RepeatMode,
    },
    Load {
        cmd_id: u64,
        context_uri: Option<String>,
        uris: Vec<String>,
        offset_uri: Option<String>,
        offset_index: Option<u32>,
        position_ms: u32,
        play: bool,
    },
    AddToQueue {
        cmd_id: u64,
        uri: String,
    },
    Shutdown,
}

impl fmt::Debug for WorkerCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start {
                worker_gen,
                device_id,
                device_name,
                bitrate_kbps,
                ..
            } => f
                .debug_struct("Start")
                .field("worker_gen", worker_gen)
                .field("device_id", device_id)
                .field("device_name", device_name)
                .field("bitrate_kbps", bitrate_kbps)
                .field("credentials", &"[redacted]")
                .finish(),
            Self::Activate { cmd_id } => write!(f, "Activate({cmd_id})"),
            Self::Play { cmd_id } => write!(f, "Play({cmd_id})"),
            Self::Pause { cmd_id } => write!(f, "Pause({cmd_id})"),
            Self::Toggle { cmd_id } => write!(f, "Toggle({cmd_id})"),
            Self::Stop { cmd_id } => write!(f, "Stop({cmd_id})"),
            Self::Next { cmd_id } => write!(f, "Next({cmd_id})"),
            Self::Previous { cmd_id } => write!(f, "Previous({cmd_id})"),
            Self::Seek {
                cmd_id,
                position_ms,
            } => write!(f, "Seek({cmd_id}, {position_ms})"),
            Self::SetVolume { cmd_id, volume } => write!(f, "SetVolume({cmd_id}, {volume})"),
            Self::SetShuffle { cmd_id, enabled } => write!(f, "SetShuffle({cmd_id}, {enabled})"),
            Self::SetRepeat { cmd_id, mode } => write!(f, "SetRepeat({cmd_id}, {mode:?})"),
            Self::Load { cmd_id, .. } => write!(f, "Load({cmd_id})"),
            Self::AddToQueue { cmd_id, .. } => write!(f, "AddToQueue({cmd_id})"),
            Self::Shutdown => write!(f, "Shutdown"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "evt", rename_all = "snake_case")]
pub enum WorkerEvent {
    Lifecycle {
        worker_gen: u64,
        lifecycle: ReceiverLifecycle,
        error_code: String,
        error_message: String,
    },
    CommandResult {
        worker_gen: u64,
        cmd_id: u64,
        ok: bool,
        error_code: String,
        error_message: String,
    },
    Playback {
        worker_gen: u64,
        status: PlaybackStatus,
        item: Option<Box<MediaItem>>,
        occurrence_id: String,
        position_ms: u32,
        duration_ms: u32,
        observed_at_ms: i64,
        volume: u16,
        shuffle: bool,
        repeat: RepeatMode,
        has_loaded_media: bool,
    },
    EndOfTrack {
        worker_gen: u64,
        occurrence_id: String,
    },
    AudioKeyUnavailable {
        worker_gen: u64,
        message: String,
    },
    SessionDisconnected {
        worker_gen: u64,
        reason: String,
    },
}

impl WorkerEvent {
    pub const fn worker_gen(&self) -> u64 {
        match self {
            Self::Lifecycle { worker_gen, .. }
            | Self::CommandResult { worker_gen, .. }
            | Self::Playback { worker_gen, .. }
            | Self::EndOfTrack { worker_gen, .. }
            | Self::AudioKeyUnavailable { worker_gen, .. }
            | Self::SessionDisconnected { worker_gen, .. } => *worker_gen,
        }
    }
}
