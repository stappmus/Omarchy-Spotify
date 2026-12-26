use crate::error::ApiError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: u16 = 2;
pub const MAX_LINE_BYTES: usize = 1_048_576;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Request {
    pub v: u16,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub account_gen: Option<u64>,
    #[serde(default)]
    pub params: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Response {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub v: u16,
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            kind: "response",
            v: PROTOCOL_VERSION,
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, error: ApiError) -> Self {
        Self {
            kind: "response",
            v: PROTOCOL_VERSION,
            id,
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub v: u16,
    pub event: String,
    pub revision: u64,
    pub data: Value,
}

impl Event {
    pub fn new(event: impl Into<String>, revision: u64, data: Value) -> Self {
        Self {
            kind: "event",
            v: PROTOCOL_VERSION,
            event: event.into(),
            revision,
            data,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationMode {
    #[default]
    Automatic,
    AlwaysConnected,
    OnDemand,
}

impl ObservationMode {
    pub fn from_setting(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always_connected" | "always connected" => Self::AlwaysConnected,
            "on_demand" | "on demand" => Self::OnDemand,
            _ => Self::Automatic,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemCapabilities {
    pub listening_history: bool,
    pub top_rankings: bool,
    pub related_artists: bool,
    pub audiobooks: bool,
    pub lan_discovery: bool,
    pub sonos_control: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemState {
    pub protocol_version: u16,
    pub backend_version: String,
    pub mock_mode: bool,
    pub observation_mode: ObservationMode,
    pub idle_shutdown_minutes: u32,
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub capabilities: SystemCapabilities,
}

impl Default for SystemState {
    fn default() -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            backend_version: env!("CARGO_PKG_VERSION").to_string(),
            mock_mode: false,
            observation_mode: ObservationMode::Automatic,
            idle_shutdown_minutes: 15,
            device_name: "Omarchy Spotify".to_string(),
            bitrate_kbps: 320,
            capabilities: SystemCapabilities {
                listening_history: false,
                top_rankings: false,
                related_artists: false,
                audiobooks: false,
                lan_discovery: true,
                sonos_control: true,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthStatus {
    Unconfigured,
    Restoring,
    #[default]
    SignedOut,
    Pairing,
    Connected,
    Offline,
    CredentialRejected,
    EntitlementUnknown,
    PremiumRequired,
    ProviderIncompatible,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthState {
    pub status: AuthStatus,
    pub account_gen: u64,
    pub username: String,
    pub display_name: String,
    pub country: String,
    pub avatar_url: String,
    pub credential_store: String,
    pub pairing_url: String,
    pub pairing_code: String,
    pub error_code: String,
    pub error_message: String,
}

impl AuthState {
    pub fn signed_out(account_gen: u64) -> Self {
        Self {
            status: AuthStatus::SignedOut,
            account_gen,
            credential_store: "file".to_string(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiverLifecycle {
    #[default]
    Stopped,
    Starting,
    Ready,
    Recovering,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiverState {
    pub lifecycle: ReceiverLifecycle,
    pub explicitly_stopped: bool,
    pub device_id: String,
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub has_loaded_media: bool,
    pub error_code: String,
    pub error_message: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    #[default]
    Track,
    Episode,
    Album,
    Artist,
    Playlist,
    Show,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistRef {
    pub id: String,
    pub uri: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumRef {
    pub id: String,
    pub uri: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaItem {
    pub kind: MediaKind,
    pub id: String,
    pub uri: String,
    pub name: String,
    pub subtitle: String,
    pub artists: Vec<ArtistRef>,
    pub album: Option<AlbumRef>,
    pub duration_ms: u32,
    pub artwork_url: String,
    pub playable: bool,
    pub explicit: bool,
    pub saved: Option<bool>,
    pub release_date: String,
    pub owner_name: String,
    pub editable: bool,
    pub owned: bool,
    pub item_count: u32,
    pub snapshot_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionEntry {
    pub occurrence_id: String,
    pub source_index: u32,
    pub added_at: String,
    pub available: bool,
    pub item: MediaItem,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityTransport {
    Local,
    Connect,
    Lan,
    #[default]
    Unavailable,
}

impl CapabilityTransport {
    pub const fn is_available(self) -> bool {
        !matches!(self, Self::Unavailable)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCapabilities {
    pub play: CapabilityTransport,
    pub pause: CapabilityTransport,
    pub next: CapabilityTransport,
    pub previous: CapabilityTransport,
    pub seek: CapabilityTransport,
    pub volume: CapabilityTransport,
    pub shuffle: CapabilityTransport,
    pub repeat: CapabilityTransport,
    pub load_context: CapabilityTransport,
    pub add_to_queue: CapabilityTransport,
    pub transfer: CapabilityTransport,
    pub lan_activate: CapabilityTransport,
}

impl DeviceCapabilities {
    pub const fn full_local() -> Self {
        Self {
            play: CapabilityTransport::Local,
            pause: CapabilityTransport::Local,
            next: CapabilityTransport::Local,
            previous: CapabilityTransport::Local,
            seek: CapabilityTransport::Local,
            volume: CapabilityTransport::Local,
            shuffle: CapabilityTransport::Local,
            repeat: CapabilityTransport::Local,
            load_context: CapabilityTransport::Local,
            add_to_queue: CapabilityTransport::Local,
            transfer: CapabilityTransport::Connect,
            lan_activate: CapabilityTransport::Unavailable,
        }
    }

    pub const fn full_connect(supports_volume: bool) -> Self {
        Self {
            play: CapabilityTransport::Connect,
            pause: CapabilityTransport::Connect,
            next: CapabilityTransport::Connect,
            previous: CapabilityTransport::Connect,
            seek: CapabilityTransport::Connect,
            volume: if supports_volume {
                CapabilityTransport::Connect
            } else {
                CapabilityTransport::Unavailable
            },
            shuffle: CapabilityTransport::Connect,
            repeat: CapabilityTransport::Connect,
            load_context: CapabilityTransport::Connect,
            add_to_queue: CapabilityTransport::Connect,
            transfer: CapabilityTransport::Connect,
            lan_activate: CapabilityTransport::Unavailable,
        }
    }

    pub const fn sonos_lan(can_load_connect: bool) -> Self {
        let connect_or_unavail = if can_load_connect {
            CapabilityTransport::Connect
        } else {
            CapabilityTransport::Unavailable
        };
        Self {
            play: CapabilityTransport::Lan,
            pause: CapabilityTransport::Lan,
            next: CapabilityTransport::Lan,
            previous: CapabilityTransport::Lan,
            seek: CapabilityTransport::Lan,
            volume: CapabilityTransport::Lan,
            shuffle: CapabilityTransport::Lan,
            repeat: CapabilityTransport::Lan,
            load_context: connect_or_unavail,
            add_to_queue: connect_or_unavail,
            transfer: connect_or_unavail,
            lan_activate: CapabilityTransport::Lan,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceReachability {
    #[default]
    Online,
    Sleeping,
    Activating,
    Unavailable,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub is_local: bool,
    pub is_active: bool,
    pub is_selected: bool,
    pub reachability: DeviceReachability,
    pub volume_percent: Option<u8>,
    pub activation_required: bool,
    pub lan_brand: String,
    pub lan_model: String,
    pub capabilities: DeviceCapabilities,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackStatus {
    Unavailable,
    #[default]
    Idle,
    Resolving,
    Starting,
    Loading,
    Playing,
    Paused,
    Buffering,
    Transferring,
    Recovering,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    #[default]
    Off,
    Context,
    Track,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingOperation {
    pub kind: String,
    pub target_device_id: String,
    pub target_device_name: String,
    pub stage: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumePreview {
    pub uri: String,
    #[serde(default)]
    pub context_uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub artwork_url: String,
    pub duration_ms: u32,
    pub position_ms: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaybackState {
    pub status: PlaybackStatus,
    pub active_device_id: String,
    pub active_device_name: String,
    pub active_is_local: bool,
    pub selected_device_id: String,
    pub pending_operation: PendingOperation,
    pub item: Option<MediaItem>,
    pub occurrence_id: String,
    pub context_uri: String,
    pub context_title: String,
    pub context_kind: String,
    pub position_ms: u32,
    pub duration_ms: u32,
    pub position_observed_at_ms: i64,
    pub playback_rate: f64,
    pub volume_percent: Option<u8>,
    pub muted: bool,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub capabilities: DeviceCapabilities,
    pub error_code: String,
    pub error_message: String,
    pub resume_preview: Option<ResumePreview>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Idle,
            active_device_id: String::new(),
            active_device_name: String::new(),
            active_is_local: false,
            selected_device_id: String::new(),
            pending_operation: PendingOperation::default(),
            item: None,
            occurrence_id: String::new(),
            context_uri: String::new(),
            context_title: String::new(),
            context_kind: String::new(),
            position_ms: 0,
            duration_ms: 0,
            position_observed_at_ms: 0,
            playback_rate: 1.0,
            volume_percent: None,
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            capabilities: DeviceCapabilities::default(),
            error_code: String::new(),
            error_message: String::new(),
            resume_preview: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueState {
    pub current: Option<CollectionEntry>,
    pub upcoming: Vec<CollectionEntry>,
    pub complete: bool,
    #[serde(default)]
    pub owner_id: String,
    #[serde(default)]
    pub manual_order: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepMode {
    #[default]
    Off,
    Minutes,
    Track,
    Context,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepState {
    pub mode: SleepMode,
    pub ends_at_ms: i64,
    pub remaining_secs: u64,
    pub target_occurrence_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionPage {
    pub collection_key: String,
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub artwork_url: String,
    pub context_uri: String,
    pub snapshot_id: String,
    pub editable: bool,
    pub owned: bool,
    pub items: Vec<CollectionEntry>,
    pub total: u32,
    pub offset: u32,
    pub next_cursor: String,
    pub complete: bool,
    pub filter: String,
    pub sort: String,
    pub scanned_pages: u32,
    pub scan_paused: bool,
    pub unavailable_notice: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailSection {
    pub id: String,
    pub title: String,
    pub layout: String,
    pub entries: Vec<CollectionEntry>,
    pub next_cursor: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailPage {
    pub kind: String,
    pub item: MediaItem,
    pub followers: u64,
    pub saved: bool,
    pub sections: Vec<DetailSection>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomePage {
    pub continue_listening: Option<MediaItem>,
    pub local_recent: Vec<CollectionEntry>,
    pub recent_playlists: Vec<MediaItem>,
    pub saved_albums: Vec<MediaItem>,
    pub discover_playlists: Vec<MediaItem>,
    pub followed_artists: Vec<MediaItem>,
    pub local_history_note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FullSnapshot {
    pub system: SystemState,
    pub auth: AuthState,
    pub receiver: ReceiverState,
    pub playback: PlaybackState,
    pub devices: Vec<Device>,
    pub queue: QueueState,
    pub sleep: SleepState,
    pub sidebar_playlists: Vec<MediaItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapHint {
    pub schema_version: u16,
    pub protocol_version: u16,
    pub has_credentials: bool,
    pub credential_store: String,
    pub observation_mode: ObservationMode,
    pub last_account_display_name: String,
    pub resume_preview: Option<ResumePreview>,
}

impl Default for BootstrapHint {
    fn default() -> Self {
        Self {
            schema_version: 1,
            protocol_version: PROTOCOL_VERSION,
            has_credentials: false,
            credential_store: "file".to_string(),
            observation_mode: ObservationMode::Automatic,
            last_account_display_name: String::new(),
            resume_preview: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemNotice {
    pub level: NoticeLevel,
    pub code: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuspendingReason {
    Idle,
    Shutdown,
}

// --- Typed RPC parameter structs ---

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HelloParams {
    #[serde(default)]
    pub client_name: String,
    #[serde(default)]
    pub client_version: String,
    #[serde(default)]
    pub surfaces_visible: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct SetDemandParams {
    #[serde(default)]
    pub surfaces_visible: bool,
    #[serde(default)]
    pub devices_visible: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct UpdateConfigParams {
    pub device_name: Option<String>,
    pub bitrate_kbps: Option<u16>,
    pub idle_shutdown_minutes: Option<u32>,
    pub observation_mode: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CancelParams {
    pub request_id: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SeekParams {
    pub position_ms: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SetVolumeParams {
    pub percent: u8,
    #[serde(default)]
    pub live: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AdjustVolumeParams {
    pub delta: i8,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SetShuffleParams {
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SetRepeatParams {
    pub mode: RepeatMode,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct LoadPlaybackParams {
    pub context_uri: Option<String>,
    #[serde(default)]
    pub uris: Vec<String>,
    pub offset_uri: Option<String>,
    pub offset_occurrence_id: Option<String>,
    pub offset_index: Option<u32>,
    #[serde(default)]
    pub position_ms: u32,
    #[serde(default = "default_true")]
    pub play: bool,
    pub device_id: Option<String>,
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StartRadioParams {
    pub seed_uri: String,
    #[serde(default)]
    pub seed_name: String,
    #[serde(default)]
    pub seed_artist: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QueueAddParams {
    pub uri: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QueueMoveParams {
    pub owner_id: String,
    pub expected: Vec<String>,
    pub from: usize,
    pub to: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct DeviceListParams {
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DeviceIdParams {
    pub device_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TransferParams {
    pub device_id: String,
    pub play: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct HomeGetParams {
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CollectionGetParams {
    pub kind: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub cursor: String,
    pub limit: Option<u32>,
    #[serde(default)]
    pub sort: String,
    #[serde(default)]
    pub filter: String,
    pub scan_limit: Option<u32>,
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DetailGetParams {
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SearchQueryParams {
    pub query: String,
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub cursor: String,
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LibraryCheckParams {
    pub uris: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LibrarySetSavedParams {
    pub uris: Vec<String>,
    pub saved: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlaylistCreateParams {
    pub name: String,
    pub public: Option<bool>,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlaylistAddItemsParams {
    pub playlist_id: String,
    pub uris: Vec<String>,
    pub position: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlaylistRemovalOccurrence {
    pub uri: String,
    pub source_index: u32,
    #[serde(default)]
    pub occurrence_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlaylistRemoveItemsParams {
    pub playlist_id: String,
    #[serde(default)]
    pub snapshot_id: String,
    pub occurrences: Vec<PlaylistRemovalOccurrence>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlaylistReorderParams {
    pub playlist_id: String,
    #[serde(default)]
    pub snapshot_id: String,
    pub range_start: u32,
    pub insert_before: u32,
    pub range_length: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlaylistCopyParams {
    pub playlist_id: String,
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SleepSetParams {
    pub mode: SleepMode,
    pub minutes: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SearchResults {
    pub query: String,
    pub results: BTreeMap<String, CollectionPage>,
}
