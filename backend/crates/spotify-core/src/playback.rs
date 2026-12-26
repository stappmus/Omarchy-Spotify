//! Pure playback coordinator, device registry, Sonos mode mapping, and
//! volume coalescing state machine. Zero I/O, deterministic given timestamps.

use crate::error::{ApiError, ErrorCode};
use crate::protocol::{
    CapabilityTransport, Device, DeviceCapabilities, DeviceReachability, MediaItem,
    PendingOperation, PlaybackState, PlaybackStatus, ReceiverLifecycle, ReceiverState, RepeatMode,
    ResumePreview,
};
use std::collections::HashMap;

pub const LOCAL_VOLUME_INTERVAL_MS: i64 = 80;
pub const SONOS_VOLUME_INTERVAL_MS: i64 = 120;
pub const CONNECT_VOLUME_INTERVAL_MS: i64 = 250;

/// Bidirectional Sonos UPnP PlayMode mapping covering all 6 supported modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SonosPlayMode {
    Normal,
    RepeatAll,
    RepeatOne,
    ShuffleNoRepeat,
    Shuffle,
    ShuffleRepeatOne,
}

impl SonosPlayMode {
    pub const fn from_flags(shuffle: bool, repeat: RepeatMode) -> Self {
        match (shuffle, repeat) {
            (false, RepeatMode::Off) => Self::Normal,
            (false, RepeatMode::Context) => Self::RepeatAll,
            (false, RepeatMode::Track) => Self::RepeatOne,
            (true, RepeatMode::Off) => Self::ShuffleNoRepeat,
            (true, RepeatMode::Context) => Self::Shuffle,
            (true, RepeatMode::Track) => Self::ShuffleRepeatOne,
        }
    }

    pub const fn to_flags(self) -> (bool, RepeatMode) {
        match self {
            Self::Normal => (false, RepeatMode::Off),
            Self::RepeatAll => (false, RepeatMode::Context),
            Self::RepeatOne => (false, RepeatMode::Track),
            Self::ShuffleNoRepeat => (true, RepeatMode::Off),
            Self::Shuffle => (true, RepeatMode::Context),
            Self::ShuffleRepeatOne => (true, RepeatMode::Track),
        }
    }

    pub const fn as_upnp_str(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::RepeatAll => "REPEAT_ALL",
            Self::RepeatOne => "REPEAT_ONE",
            Self::ShuffleNoRepeat => "SHUFFLE_NOREPEAT",
            Self::Shuffle => "SHUFFLE",
            Self::ShuffleRepeatOne => "SHUFFLE_REPEAT_ONE",
        }
    }

    pub fn parse_upnp(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "NORMAL" => Some(Self::Normal),
            "REPEAT_ALL" => Some(Self::RepeatAll),
            "REPEAT_ONE" => Some(Self::RepeatOne),
            "SHUFFLE_NOREPEAT" => Some(Self::ShuffleNoRepeat),
            "SHUFFLE" => Some(Self::Shuffle),
            "SHUFFLE_REPEAT_ONE" => Some(Self::ShuffleRepeatOne),
            _ => None,
        }
    }
}

pub fn connect_volume_to_percent(raw: u16) -> u8 {
    (((u32::from(raw) * 100) + 32767) / 65535).min(100) as u8
}

pub fn percent_to_connect_volume(percent: u8) -> u16 {
    let clamped = u32::from(percent.min(100));
    ((clamped * 65535 + 50) / 100).min(65535) as u16
}

#[derive(Clone, Debug, Default)]
pub struct ConnectDeviceObservation {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub is_active: bool,
    pub supports_volume: bool,
    pub is_restricted: bool,
    pub volume_percent: Option<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct ConnectClusterObservation {
    pub active_device_id: String,
    pub devices: Vec<ConnectDeviceObservation>,
    pub playing: bool,
    pub paused: bool,
    pub item: Option<MediaItem>,
    pub occurrence_id: String,
    pub context_uri: String,
    pub context_title: String,
    pub context_kind: String,
    pub position_ms: u32,
    pub duration_ms: u32,
    pub observed_at_ms: i64,
    pub playback_rate: f64,
    pub shuffle: bool,
    pub repeat: RepeatMode,
}

#[derive(Clone, Debug, Default)]
pub struct LanDeviceObservation {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub brand: String,
    pub model: String,
    pub activation_required: bool,
    pub volume_percent: Option<u8>,
    pub observed_at_ms: i64,
}

impl LanDeviceObservation {
    pub fn is_sonos(&self) -> bool {
        self.brand.to_ascii_lowercase().contains("sonos")
            || self.model.to_ascii_lowercase().contains("sonos")
    }
}

#[derive(Clone, Debug, Default)]
pub struct LocalPlaybackObservation {
    pub status: PlaybackStatus,
    pub item: Option<MediaItem>,
    pub occurrence_id: String,
    pub position_ms: u32,
    pub duration_ms: u32,
    pub observed_at_ms: i64,
    pub volume_percent: u8,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    pub has_loaded_media: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackAction {
    Play,
    Pause,
    Next,
    Previous,
    Seek,
    Volume,
    Shuffle,
    Repeat,
    LoadContext,
    AddToQueue,
    Transfer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub device_id: String,
    pub device_name: String,
    pub is_local: bool,
    pub transport: CapabilityTransport,
    pub needs_local_start: bool,
    pub needs_lan_activation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingVolume {
    pub account_gen: u64,
    pub intent_gen: u64,
    pub device_id: String,
    pub transport: CapabilityTransport,
    pub percent: u8,
}

/// Per-target volume coalescing state: binds queued values to account/intent
/// generation and transport, guarantees immediate first dispatch (even at t=0),
/// and cancels cleanly on mute, stop, logout, or target change (H10).
#[derive(Clone, Debug, Default)]
pub struct VolumeCoalescer {
    last_sent_at_ms: Option<i64>,
    last_sent_target: String,
    queued: Option<PendingVolume>,
    pre_mute_by_device: HashMap<String, u8>,
}

impl VolumeCoalescer {
    pub const fn interval_for(transport: CapabilityTransport) -> i64 {
        match transport {
            CapabilityTransport::Local => LOCAL_VOLUME_INTERVAL_MS,
            CapabilityTransport::Lan => SONOS_VOLUME_INTERVAL_MS,
            CapabilityTransport::Connect | CapabilityTransport::Unavailable => {
                CONNECT_VOLUME_INTERVAL_MS
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &mut self,
        account_gen: u64,
        intent_gen: u64,
        device_id: &str,
        percent: u8,
        transport: CapabilityTransport,
        live: bool,
        now_ms: i64,
    ) -> Option<u8> {
        let clamped = percent.min(100);
        if self.last_sent_target != device_id {
            self.last_sent_target = device_id.to_string();
            self.last_sent_at_ms = None;
            self.queued = None;
        }
        let interval = Self::interval_for(transport);
        let ready = !live
            || self
                .last_sent_at_ms
                .is_none_or(|prev| now_ms.saturating_sub(prev) >= interval);
        if ready {
            self.last_sent_at_ms = Some(now_ms);
            self.queued = None;
            Some(clamped)
        } else {
            self.queued = Some(PendingVolume {
                account_gen,
                intent_gen,
                device_id: device_id.to_string(),
                transport,
                percent: clamped,
            });
            None
        }
    }

    pub fn poll_flush(
        &mut self,
        current_account_gen: u64,
        current_intent_gen: u64,
        now_ms: i64,
    ) -> Option<PendingVolume> {
        let pending = self.queued.as_ref()?;
        if pending.account_gen != current_account_gen || pending.intent_gen != current_intent_gen {
            self.queued = None;
            return None;
        }
        let interval = Self::interval_for(pending.transport);
        if self
            .last_sent_at_ms
            .is_none_or(|prev| now_ms.saturating_sub(prev) >= interval)
        {
            self.last_sent_at_ms = Some(now_ms);
            self.queued.take()
        } else {
            None
        }
    }

    pub fn pending_percent_for(&self, device_id: &str) -> Option<u8> {
        self.queued
            .as_ref()
            .filter(|p| p.device_id == device_id)
            .map(|p| p.percent)
    }

    pub fn cancel_pending(&mut self) {
        self.queued = None;
    }

    pub fn clear_all(&mut self) {
        self.last_sent_at_ms = None;
        self.last_sent_target.clear();
        self.queued = None;
        self.pre_mute_by_device.clear();
    }

    pub fn toggle_mute(&mut self, device_id: &str, current_percent: u8) -> (bool, u8) {
        self.cancel_pending();
        if current_percent > 0 {
            self.pre_mute_by_device
                .insert(device_id.to_string(), current_percent);
            (true, 0)
        } else {
            let restored = self
                .pre_mute_by_device
                .remove(device_id)
                .filter(|&v| v > 0)
                .unwrap_or(50);
            (false, restored)
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlaybackCoordinator {
    pub receiver: ReceiverState,
    pub connect: Option<ConnectClusterObservation>,
    pub local: LocalPlaybackObservation,
    pub lan_devices: HashMap<String, LanDeviceObservation>,
    pub selected_device_id: String,
    pub pending_operation: PendingOperation,
    pub pending_started_at_ms: i64,
    pub intent_generation: u64,
    pub resume_preview: Option<ResumePreview>,
    pub volume: VolumeCoalescer,
    pub muted: bool,
    pub last_error_code: String,
    pub last_error_message: String,
}

impl PlaybackCoordinator {
    pub fn new(device_id: String, device_name: String, bitrate_kbps: u16) -> Self {
        Self {
            receiver: ReceiverState {
                lifecycle: ReceiverLifecycle::Stopped,
                explicitly_stopped: false,
                device_id,
                device_name,
                bitrate_kbps,
                has_loaded_media: false,
                error_code: String::new(),
                error_message: String::new(),
            },
            connect: None,
            local: LocalPlaybackObservation {
                volume_percent: 90,
                ..Default::default()
            },
            lan_devices: HashMap::new(),
            selected_device_id: String::new(),
            pending_operation: PendingOperation::default(),
            pending_started_at_ms: 0,
            intent_generation: 0,
            resume_preview: None,
            volume: VolumeCoalescer::default(),
            muted: false,
            last_error_code: String::new(),
            last_error_message: String::new(),
        }
    }

    /// Reconstructs clean coordinator state on logout/account change while
    /// preserving only immutable installation receiver configuration (H3).
    pub fn reset_for_account_change(&mut self) {
        let device_id = self.receiver.device_id.clone();
        let device_name = self.receiver.device_name.clone();
        let bitrate_kbps = self.receiver.bitrate_kbps;
        let next_gen = self.intent_generation.saturating_add(1);
        *self = Self::new(device_id, device_name, bitrate_kbps);
        self.intent_generation = next_gen;
    }

    pub fn update_receiver_config(&mut self, device_name: String, bitrate_kbps: u16) {
        self.receiver.device_name = device_name;
        self.receiver.bitrate_kbps = bitrate_kbps;
    }

    pub fn apply_connect_cluster(&mut self, cluster: ConnectClusterObservation) {
        let prev_active = self
            .connect
            .as_ref()
            .map(|c| c.active_device_id.as_str())
            .unwrap_or("");
        let ownership_changed = prev_active != cluster.active_device_id;

        if !self.pending_operation.target_device_id.is_empty()
            && cluster.active_device_id == self.pending_operation.target_device_id
        {
            self.pending_operation = PendingOperation::default();
            self.pending_started_at_ms = 0;
        }
        if !cluster.active_device_id.is_empty()
            && !self.selected_device_id.is_empty()
            && cluster.active_device_id != self.selected_device_id
            && self.pending_operation.kind.is_empty()
        {
            self.selected_device_id.clear();
        }
        if ownership_changed {
            self.volume.cancel_pending();
            if self.pending_operation.kind.is_empty() {
                self.intent_generation = self.intent_generation.saturating_add(1);
            }
        }
        self.connect = Some(cluster);
    }

    pub fn apply_local_observation(&mut self, obs: LocalPlaybackObservation) {
        self.receiver.has_loaded_media = obs.has_loaded_media;
        if obs.volume_percent > 0 {
            self.muted = false;
        }
        if let Some(ref item) = obs.item
            && matches!(obs.status, PlaybackStatus::Playing | PlaybackStatus::Paused)
        {
            self.resume_preview = Some(ResumePreview {
                uri: item.uri.clone(),
                context_uri: self
                    .connect
                    .as_ref()
                    .filter(|c| c.active_device_id == self.receiver.device_id)
                    .map(|c| c.context_uri.clone())
                    .unwrap_or_default(),
                title: item.name.clone(),
                artist: item.subtitle.clone(),
                album: item
                    .album
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_default(),
                artwork_url: item.artwork_url.clone(),
                duration_ms: obs.duration_ms,
                position_ms: obs.position_ms,
            });
        }
        if matches!(obs.status, PlaybackStatus::Playing | PlaybackStatus::Paused) {
            self.last_error_code.clear();
            self.last_error_message.clear();
        }
        self.local = obs;
    }

    pub fn apply_receiver_lifecycle(
        &mut self,
        lifecycle: ReceiverLifecycle,
        error_code: String,
        error_message: String,
    ) {
        self.receiver.lifecycle = lifecycle;
        self.receiver.error_code = error_code.clone();
        self.receiver.error_message = error_message.clone();
        if matches!(
            lifecycle,
            ReceiverLifecycle::Stopped | ReceiverLifecycle::Error | ReceiverLifecycle::Recovering
        ) {
            self.receiver.has_loaded_media = false;
            self.local.status = PlaybackStatus::Idle;
            self.local.item = None;
            self.local.occurrence_id.clear();
            self.local.position_ms = 0;
            self.local.duration_ms = 0;
            self.local.has_loaded_media = false;
            self.volume.cancel_pending();
        }
        if lifecycle == ReceiverLifecycle::Ready
            && matches!(
                self.last_error_code.as_str(),
                "worker_disconnected" | "receiver_error"
            )
        {
            self.last_error_code.clear();
            self.last_error_message.clear();
        }
        if !error_code.is_empty() {
            self.last_error_code = error_code;
            self.last_error_message = error_message;
        }
    }

    pub fn clear_transient_disconnect_error(&mut self) {
        if matches!(
            self.last_error_code.as_str(),
            "worker_disconnected" | "receiver_error"
        ) {
            self.last_error_code.clear();
            self.last_error_message.clear();
        }
        if self.receiver.lifecycle == ReceiverLifecycle::Error
            && matches!(
                self.receiver.error_code.as_str(),
                "worker_disconnected" | "receiver_error"
            )
        {
            self.receiver.lifecycle = ReceiverLifecycle::Stopped;
            self.receiver.error_code.clear();
            self.receiver.error_message.clear();
            self.receiver.has_loaded_media = false;
        }
    }

    pub fn mark_explicit_local_stop(&mut self) {
        self.receiver.explicitly_stopped = true;
        self.receiver.lifecycle = ReceiverLifecycle::Stopped;
        self.receiver.has_loaded_media = false;
        self.local.status = PlaybackStatus::Idle;
        self.local.item = None;
        self.local.occurrence_id.clear();
        self.local.position_ms = 0;
        self.local.duration_ms = 0;
        self.local.has_loaded_media = false;
        self.volume.cancel_pending();
        if self.selected_device_id == self.receiver.device_id {
            self.selected_device_id.clear();
        }
        if self.pending_operation.target_device_id == self.receiver.device_id {
            self.pending_operation = PendingOperation::default();
        }
        self.intent_generation = self.intent_generation.saturating_add(1);
    }

    pub fn record_audio_key_unavailable(&mut self, message: String) {
        self.last_error_code = ErrorCode::AudioKeyUnavailable.as_str().to_string();
        self.last_error_message = message.clone();
        self.receiver.error_code = self.last_error_code.clone();
        self.receiver.error_message = message;
        self.local.status = PlaybackStatus::Error;
        self.pending_operation = PendingOperation::default();
    }

    pub fn apply_lan_discovery(&mut self, observed: Vec<LanDeviceObservation>) {
        self.lan_devices.clear();
        for dev in observed {
            self.lan_devices.insert(dev.id.clone(), dev);
        }
    }

    pub fn mark_lan_activated(&mut self, device_id: &str) {
        if let Some(dev) = self.lan_devices.get_mut(device_id) {
            dev.activation_required = false;
        }
    }

    pub fn update_lan_volume(&mut self, device_id: &str, volume_percent: u8, observed_at_ms: i64) {
        if let Some(dev) = self.lan_devices.get_mut(device_id) {
            dev.volume_percent = Some(volume_percent.min(100));
            dev.observed_at_ms = observed_at_ms;
        }
    }

    pub fn select_device(&mut self, device_id: String) -> u64 {
        self.selected_device_id = device_id.clone();
        self.volume.cancel_pending();
        self.pending_operation = PendingOperation::default();
        if device_id == self.receiver.device_id {
            self.receiver.explicitly_stopped = false;
        }
        self.intent_generation = self.intent_generation.saturating_add(1);
        self.intent_generation
    }

    pub fn begin_pending_operation(
        &mut self,
        kind: impl Into<String>,
        target_device_id: impl Into<String>,
        target_device_name: impl Into<String>,
        stage: impl Into<String>,
        now_ms: i64,
    ) -> u64 {
        self.intent_generation = self.intent_generation.saturating_add(1);
        self.pending_started_at_ms = now_ms;
        self.pending_operation = PendingOperation {
            kind: kind.into(),
            target_device_id: target_device_id.into(),
            target_device_name: target_device_name.into(),
            stage: stage.into(),
        };
        self.intent_generation
    }

    pub fn expire_stale_pending(&mut self, now_ms: i64, max_age_ms: i64) -> bool {
        if !self.pending_operation.kind.is_empty()
            && self.pending_started_at_ms > 0
            && now_ms.saturating_sub(self.pending_started_at_ms) >= max_age_ms
        {
            self.pending_operation = PendingOperation::default();
            self.pending_started_at_ms = 0;
            return true;
        }
        false
    }

    pub fn clear_pending_if_current(&mut self, gen_id: u64) {
        if self.intent_generation == gen_id {
            self.pending_operation = PendingOperation::default();
            self.pending_started_at_ms = 0;
        }
    }

    pub fn devices(&self) -> Vec<Device> {
        let mut by_id: HashMap<String, Device> = HashMap::new();

        // Enforce explicit_stop independently of stale Connect activity (H6).
        let local_active_connect = !self.receiver.explicitly_stopped
            && self.receiver.lifecycle != ReceiverLifecycle::Stopped
            && self
                .connect
                .as_ref()
                .is_some_and(|c| c.active_device_id == self.receiver.device_id);
        let local_playing = !self.receiver.explicitly_stopped
            && matches!(
                self.local.status,
                PlaybackStatus::Playing | PlaybackStatus::Buffering | PlaybackStatus::Loading
            );
        let local_active = local_active_connect
            || local_playing
            || (!self.receiver.explicitly_stopped
                && self.local.has_loaded_media
                && self
                    .connect
                    .as_ref()
                    .is_none_or(|c| c.active_device_id.is_empty()));

        let local_reachability = match self.receiver.lifecycle {
            ReceiverLifecycle::Ready => DeviceReachability::Online,
            ReceiverLifecycle::Starting | ReceiverLifecycle::Recovering => {
                DeviceReachability::Activating
            }
            ReceiverLifecycle::Stopped => DeviceReachability::Sleeping,
            ReceiverLifecycle::Error => DeviceReachability::Unavailable,
        };

        by_id.insert(
            self.receiver.device_id.clone(),
            Device {
                id: self.receiver.device_id.clone(),
                name: self.receiver.device_name.clone(),
                device_type: "Computer".to_string(),
                is_local: true,
                is_active: local_active,
                is_selected: self.selected_device_id == self.receiver.device_id,
                reachability: local_reachability,
                volume_percent: Some(self.local.volume_percent),
                activation_required: false,
                lan_brand: String::new(),
                lan_model: String::new(),
                capabilities: DeviceCapabilities::full_local(),
            },
        );

        if let Some(cluster) = &self.connect {
            for obs in &cluster.devices {
                let is_local = obs.id == self.receiver.device_id;
                if is_local {
                    if let Some(local) = by_id.get_mut(&obs.id)
                        && !self.receiver.explicitly_stopped
                        && self.receiver.lifecycle != ReceiverLifecycle::Stopped
                    {
                        local.is_active = obs.is_active || local_playing;
                        local.reachability = DeviceReachability::Online;
                    }
                    continue;
                }
                let lan = self.lan_devices.get(&obs.id);
                let is_sonos = lan.is_some_and(LanDeviceObservation::is_sonos);
                let capabilities = if is_sonos {
                    DeviceCapabilities::sonos_lan(!obs.is_restricted)
                } else if obs.is_restricted {
                    DeviceCapabilities::default()
                } else {
                    DeviceCapabilities::full_connect(obs.supports_volume)
                };
                let volume = lan.and_then(|l| l.volume_percent).or(obs.volume_percent);
                let name = if (obs.name.is_empty() || obs.name == obs.id)
                    && let Some(lan_name) = lan.map(|l| l.name.as_str()).filter(|n| !n.is_empty())
                {
                    lan_name.to_string()
                } else {
                    obs.name.clone()
                };
                by_id.insert(
                    obs.id.clone(),
                    Device {
                        id: obs.id.clone(),
                        name,
                        device_type: obs.device_type.clone(),
                        is_local: false,
                        is_active: obs.is_active,
                        is_selected: self.selected_device_id == obs.id,
                        reachability: DeviceReachability::Online,
                        volume_percent: volume,
                        activation_required: false,
                        lan_brand: lan.map(|l| l.brand.clone()).unwrap_or_default(),
                        lan_model: lan.map(|l| l.model.clone()).unwrap_or_default(),
                        capabilities,
                    },
                );
            }
        }

        for lan in self.lan_devices.values() {
            if by_id.contains_key(&lan.id) || lan.id == self.receiver.device_id {
                continue;
            }
            let capabilities = if lan.is_sonos() {
                DeviceCapabilities::sonos_lan(false)
            } else {
                DeviceCapabilities {
                    lan_activate: CapabilityTransport::Lan,
                    ..Default::default()
                }
            };
            by_id.insert(
                lan.id.clone(),
                Device {
                    id: lan.id.clone(),
                    name: lan.name.clone(),
                    device_type: lan.device_type.clone(),
                    is_local: false,
                    is_active: false,
                    is_selected: self.selected_device_id == lan.id,
                    reachability: DeviceReachability::Sleeping,
                    volume_percent: lan.volume_percent,
                    activation_required: lan.activation_required,
                    lan_brand: lan.brand.clone(),
                    lan_model: lan.model.clone(),
                    capabilities,
                },
            );
        }

        let mut list: Vec<Device> = by_id.into_values().collect();
        list.sort_by(|a, b| {
            b.is_active
                .cmp(&a.is_active)
                .then_with(|| b.is_local.cmp(&a.is_local))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        list
    }

    /// Single canonical effective-device selector shared by BOTH `snapshot()`
    /// and `resolve_target()` so presented capabilities and command routing
    /// never disagree (H6).
    fn effective_device<'a>(
        &self,
        devices: &'a [Device],
        explicit_device_id: Option<&str>,
    ) -> Result<Option<&'a Device>, ApiError> {
        let requested_id = explicit_device_id.filter(|id| !id.is_empty()).or_else(|| {
            (!self.selected_device_id.is_empty()).then_some(self.selected_device_id.as_str())
        });
        if let Some(id) = requested_id {
            return match devices.iter().find(|d| d.id == id) {
                Some(dev) => Ok(Some(dev)),
                None => Err(ApiError::new(
                    ErrorCode::DeviceUnavailable,
                    "The selected device is no longer available. Choose another device.",
                )),
            };
        }
        if let Some(active_remote) = devices.iter().find(|d| d.is_active && !d.is_local) {
            return Ok(Some(active_remote));
        }
        if let Some(active_local) = devices.iter().find(|d| d.is_active && d.is_local) {
            return Ok(Some(active_local));
        }
        Ok(devices.iter().find(|d| d.is_local))
    }

    pub fn resolve_target(
        &self,
        action: PlaybackAction,
        explicit_device_id: Option<&str>,
    ) -> Result<ResolvedTarget, ApiError> {
        let devices = self.devices();
        let chosen = self.effective_device(&devices, explicit_device_id)?;
        let Some(dev) = chosen else {
            return Err(ApiError::new(
                ErrorCode::DeviceUnavailable,
                "No Spotify playback device is available.",
            ));
        };

        if dev.is_local
            && self.receiver.explicitly_stopped
            && !matches!(action, PlaybackAction::Play | PlaybackAction::LoadContext)
        {
            return Err(ApiError::new(
                ErrorCode::DeviceUnavailable,
                "Local playback is stopped. Start playback or select a device.",
            ));
        }

        let transport = match action {
            PlaybackAction::Play => dev.capabilities.play,
            PlaybackAction::Pause => dev.capabilities.pause,
            PlaybackAction::Next => dev.capabilities.next,
            PlaybackAction::Previous => dev.capabilities.previous,
            PlaybackAction::Seek => dev.capabilities.seek,
            PlaybackAction::Volume => dev.capabilities.volume,
            PlaybackAction::Shuffle => dev.capabilities.shuffle,
            PlaybackAction::Repeat => dev.capabilities.repeat,
            PlaybackAction::LoadContext => dev.capabilities.load_context,
            PlaybackAction::AddToQueue => dev.capabilities.add_to_queue,
            PlaybackAction::Transfer => dev.capabilities.transfer,
        };

        if !transport.is_available() {
            if dev.activation_required && dev.capabilities.lan_activate.is_available() {
                return Ok(ResolvedTarget {
                    device_id: dev.id.clone(),
                    device_name: dev.name.clone(),
                    is_local: false,
                    transport: CapabilityTransport::Connect,
                    needs_local_start: false,
                    needs_lan_activation: true,
                });
            }
            return Err(ApiError::new(
                ErrorCode::DeviceRestricted,
                format!("{} does not support this control.", dev.name),
            ));
        }

        let needs_local_start = dev.is_local && self.receiver.lifecycle != ReceiverLifecycle::Ready;
        Ok(ResolvedTarget {
            device_id: dev.id.clone(),
            device_name: dev.name.clone(),
            is_local: dev.is_local,
            transport,
            needs_local_start,
            needs_lan_activation: dev.activation_required,
        })
    }

    pub fn snapshot(&self) -> PlaybackState {
        let devices = self.devices();
        let effective = self.effective_device(&devices, None).ok().flatten();

        // Present whichever device `effective_device()` selected so `snapshot()`
        // and `resolve_target()` ALWAYS agree (H6).
        let use_remote = effective.is_some_and(|d| !d.is_local);

        if use_remote {
            let dev = effective.expect("checked");
            let cluster = self.connect.as_ref();
            let status = if !self.pending_operation.kind.is_empty()
                && self.pending_operation.kind == "transfer"
            {
                PlaybackStatus::Transferring
            } else if let Some(c) = cluster {
                if c.playing && !c.paused {
                    PlaybackStatus::Playing
                } else if c.item.is_some() {
                    PlaybackStatus::Paused
                } else {
                    PlaybackStatus::Idle
                }
            } else {
                PlaybackStatus::Idle
            };

            return PlaybackState {
                status,
                active_device_id: dev.id.clone(),
                active_device_name: dev.name.clone(),
                active_is_local: false,
                selected_device_id: self.selected_device_id.clone(),
                pending_operation: self.pending_operation.clone(),
                item: cluster.and_then(|c| c.item.clone()),
                occurrence_id: cluster.map(|c| c.occurrence_id.clone()).unwrap_or_default(),
                context_uri: cluster.map(|c| c.context_uri.clone()).unwrap_or_default(),
                context_title: cluster.map(|c| c.context_title.clone()).unwrap_or_default(),
                context_kind: cluster.map(|c| c.context_kind.clone()).unwrap_or_default(),
                position_ms: cluster.map(|c| c.position_ms).unwrap_or(0),
                duration_ms: cluster.map(|c| c.duration_ms).unwrap_or(0),
                position_observed_at_ms: cluster.map(|c| c.observed_at_ms).unwrap_or(0),
                playback_rate: cluster
                    .map(|c| {
                        if c.playback_rate > 0.0 {
                            c.playback_rate
                        } else {
                            1.0
                        }
                    })
                    .unwrap_or(1.0),
                volume_percent: dev.volume_percent,
                muted: dev.volume_percent == Some(0),
                shuffle: cluster.is_some_and(|c| c.shuffle),
                repeat: cluster.map(|c| c.repeat).unwrap_or(RepeatMode::Off),
                capabilities: dev.capabilities,
                error_code: if matches!(
                    self.last_error_code.as_str(),
                    "worker_disconnected" | "receiver_error" | "audio_key_unavailable"
                ) {
                    String::new()
                } else {
                    self.last_error_code.clone()
                },
                error_message: if matches!(
                    self.last_error_code.as_str(),
                    "worker_disconnected" | "receiver_error" | "audio_key_unavailable"
                ) {
                    String::new()
                } else {
                    self.last_error_message.clone()
                },
                resume_preview: self.resume_preview.clone(),
            };
        }

        let local_dev = devices.iter().find(|d| d.is_local);
        let status = if !self.pending_operation.kind.is_empty()
            && self.pending_operation.kind == "transfer"
        {
            PlaybackStatus::Transferring
        } else if self.receiver.lifecycle == ReceiverLifecycle::Starting {
            PlaybackStatus::Starting
        } else if self.receiver.lifecycle == ReceiverLifecycle::Recovering {
            PlaybackStatus::Recovering
        } else if self.last_error_code == ErrorCode::AudioKeyUnavailable.as_str() {
            PlaybackStatus::Error
        } else {
            self.local.status
        };

        let local_context = self
            .connect
            .as_ref()
            .filter(|c| c.active_device_id == self.receiver.device_id);

        PlaybackState {
            status,
            active_device_id: if local_dev.is_some_and(|d| d.is_active) {
                self.receiver.device_id.clone()
            } else {
                String::new()
            },
            active_device_name: self.receiver.device_name.clone(),
            active_is_local: true,
            selected_device_id: self.selected_device_id.clone(),
            pending_operation: self.pending_operation.clone(),
            item: self.local.item.clone(),
            occurrence_id: self.local.occurrence_id.clone(),
            context_uri: local_context
                .map(|c| c.context_uri.clone())
                .unwrap_or_default(),
            context_title: local_context
                .map(|c| c.context_title.clone())
                .unwrap_or_default(),
            context_kind: local_context
                .map(|c| c.context_kind.clone())
                .unwrap_or_default(),
            position_ms: self.local.position_ms,
            duration_ms: self.local.duration_ms,
            position_observed_at_ms: self.local.observed_at_ms,
            playback_rate: 1.0,
            volume_percent: Some(self.local.volume_percent),
            muted: self.muted || self.local.volume_percent == 0,
            shuffle: self.local.shuffle,
            repeat: self.local.repeat,
            capabilities: DeviceCapabilities::full_local(),
            error_code: self.last_error_code.clone(),
            error_message: self.last_error_message.clone(),
            resume_preview: self.resume_preview.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sonos_six_mode_round_trip() {
        let cases = [
            (false, RepeatMode::Off, "NORMAL"),
            (false, RepeatMode::Context, "REPEAT_ALL"),
            (false, RepeatMode::Track, "REPEAT_ONE"),
            (true, RepeatMode::Off, "SHUFFLE_NOREPEAT"),
            (true, RepeatMode::Context, "SHUFFLE"),
            (true, RepeatMode::Track, "SHUFFLE_REPEAT_ONE"),
        ];
        for (shuffle, repeat, wire) in cases {
            let mode = SonosPlayMode::from_flags(shuffle, repeat);
            assert_eq!(mode.as_upnp_str(), wire);
            assert_eq!(SonosPlayMode::parse_upnp(wire), Some(mode));
            assert_eq!(mode.to_flags(), (shuffle, repeat));
        }
    }

    #[test]
    fn sonos_gets_lan_capabilities_even_when_connect_reports_unrestricted() {
        let mut coord = PlaybackCoordinator::new("local-1".into(), "Omarchy".into(), 320);
        coord.apply_lan_discovery(vec![LanDeviceObservation {
            id: "sonos-1".into(),
            name: "Living Room".into(),
            device_type: "Speaker".into(),
            brand: "Sonos".into(),
            model: "Era 100".into(),
            activation_required: false,
            volume_percent: Some(45),
            observed_at_ms: 1000,
        }]);
        coord.apply_connect_cluster(ConnectClusterObservation {
            active_device_id: "sonos-1".into(),
            devices: vec![ConnectDeviceObservation {
                id: "sonos-1".into(),
                name: "Living Room".into(),
                device_type: "Speaker".into(),
                is_active: true,
                supports_volume: false,
                is_restricted: false,
                volume_percent: None,
            }],
            playing: true,
            ..Default::default()
        });

        let target = coord.resolve_target(PlaybackAction::Volume, None).unwrap();
        assert_eq!(target.device_id, "sonos-1");
        assert_eq!(target.transport, CapabilityTransport::Lan);

        let snap = coord.snapshot();
        assert!(!snap.active_is_local);
        assert_eq!(snap.volume_percent, Some(45));
        assert_eq!(snap.capabilities.pause, CapabilityTransport::Lan);
    }

    #[test]
    fn active_remote_playback_is_never_stolen_by_local_receiver() {
        let mut coord = PlaybackCoordinator::new("local-1".into(), "Omarchy".into(), 320);
        coord.apply_receiver_lifecycle(ReceiverLifecycle::Ready, String::new(), String::new());
        coord.apply_connect_cluster(ConnectClusterObservation {
            active_device_id: "phone-1".into(),
            devices: vec![ConnectDeviceObservation {
                id: "phone-1".into(),
                name: "My Phone".into(),
                device_type: "Smartphone".into(),
                is_active: true,
                supports_volume: true,
                is_restricted: false,
                volume_percent: Some(60),
            }],
            playing: true,
            ..Default::default()
        });

        let target = coord.resolve_target(PlaybackAction::Pause, None).unwrap();
        assert_eq!(target.device_id, "phone-1");
        assert!(!target.is_local);
        assert_eq!(target.transport, CapabilityTransport::Connect);
        assert!(!coord.snapshot().active_is_local);
    }

    #[test]
    fn explicit_local_stop_clears_item_and_blocks_non_wake_actions() {
        let mut coord = PlaybackCoordinator::new("local-1".into(), "Omarchy".into(), 320);
        coord.apply_local_observation(LocalPlaybackObservation {
            status: PlaybackStatus::Playing,
            item: Some(MediaItem {
                uri: "spotify:track:3d9DChrdc6BOeFsbrZ3Is0".into(),
                name: "Under the Bridge".into(),
                ..Default::default()
            }),
            has_loaded_media: true,
            ..Default::default()
        });
        coord.select_device("local-1".into());
        coord.mark_explicit_local_stop();
        assert!(coord.selected_device_id.is_empty());
        assert!(coord.snapshot().item.is_none());
        assert!(coord.resolve_target(PlaybackAction::Next, None).is_err());
        let wake = coord
            .resolve_target(PlaybackAction::LoadContext, None)
            .unwrap();
        assert!(wake.is_local);
        assert!(wake.needs_local_start);
    }

    #[test]
    fn volume_coalescer_tracks_transport_and_cancels_on_mute_and_timestamp_zero() {
        let mut vc = VolumeCoalescer::default();
        assert_eq!(
            vc.submit(1, 1, "d1", 20, CapabilityTransport::Lan, true, 0),
            Some(20)
        );
        assert_eq!(
            vc.submit(1, 1, "d1", 50, CapabilityTransport::Lan, true, 40),
            None
        );
        // Stale intent generation cancels queued flush.
        assert_eq!(vc.poll_flush(1, 2, 200), None);

        // Mute cancels any queued drag value so it never unmutes afterward.
        assert_eq!(
            vc.submit(1, 3, "d1", 70, CapabilityTransport::Local, true, 500),
            Some(70)
        );
        assert_eq!(
            vc.submit(1, 3, "d1", 80, CapabilityTransport::Local, true, 520),
            None
        );
        let (muted, pct) = vc.toggle_mute("d1", 70);
        assert!(muted);
        assert_eq!(pct, 0);
        assert_eq!(vc.poll_flush(1, 3, 700), None);
    }

    #[test]
    fn logout_reset_clears_all_account_state_except_device_config() {
        let mut coord = PlaybackCoordinator::new("local-1".into(), "My PC".into(), 320);
        coord.apply_local_observation(LocalPlaybackObservation {
            status: PlaybackStatus::Playing,
            item: Some(MediaItem {
                name: "Private Song".into(),
                ..Default::default()
            }),
            has_loaded_media: true,
            ..Default::default()
        });
        coord.select_device("sonos-1".into());
        coord.reset_for_account_change();
        let snap = coord.snapshot();
        assert!(snap.item.is_none());
        assert!(snap.resume_preview.is_none());
        assert!(coord.selected_device_id.is_empty());
        assert_eq!(coord.receiver.device_id, "local-1");
        assert_eq!(coord.receiver.device_name, "My PC");
    }

    #[test]
    fn audio_key_refusal_sets_classified_error_state() {
        let mut coord = PlaybackCoordinator::new("local-1".into(), "Omarchy".into(), 320);
        coord.record_audio_key_unavailable("Spotify refused the audio key".into());
        let snap = coord.snapshot();
        assert_eq!(snap.status, PlaybackStatus::Error);
        assert_eq!(snap.error_code, "audio_key_unavailable");
    }

    #[test]
    fn receiver_disconnect_clears_loaded_media_preserves_resume_and_clears_error_on_ready() {
        let mut coord = PlaybackCoordinator::new("local-1".into(), "Omarchy".into(), 320);
        coord.apply_receiver_lifecycle(ReceiverLifecycle::Ready, String::new(), String::new());
        coord.apply_local_observation(LocalPlaybackObservation {
            status: PlaybackStatus::Paused,
            item: Some(MediaItem {
                uri: "spotify:track:2LD2gT7gwAurzdQDQtILds".into(),
                name: "Test Song".into(),
                duration_ms: 210_000,
                ..Default::default()
            }),
            position_ms: 42_500,
            duration_ms: 210_000,
            has_loaded_media: true,
            ..Default::default()
        });
        assert!(coord.receiver.has_loaded_media);
        assert_eq!(
            coord
                .resume_preview
                .as_ref()
                .map(|r| (r.uri.as_str(), r.position_ms)),
            Some(("spotify:track:2LD2gT7gwAurzdQDQtILds", 42_500))
        );

        // AP disconnect puts the receiver into Recovering or Error:
        // has_loaded_media must clear so Play reloads from resume_preview,
        // and resume_preview must stay intact.
        coord.apply_receiver_lifecycle(
            ReceiverLifecycle::Error,
            "worker_disconnected".into(),
            "Spotify AP connection closed".into(),
        );
        assert!(!coord.receiver.has_loaded_media);
        assert_eq!(coord.local.status, PlaybackStatus::Idle);
        assert_eq!(
            coord
                .resume_preview
                .as_ref()
                .map(|r| (r.uri.as_str(), r.position_ms)),
            Some(("spotify:track:2LD2gT7gwAurzdQDQtILds", 42_500))
        );
        assert_eq!(coord.snapshot().error_code, "worker_disconnected");

        // Once the recovered worker comes back Ready, the stale transient
        // disconnect error must clear automatically.
        coord.apply_receiver_lifecycle(ReceiverLifecycle::Ready, String::new(), String::new());
        let snap = coord.snapshot();
        assert!(snap.error_code.is_empty());
        assert!(snap.error_message.is_empty());
        assert_eq!(
            snap.resume_preview
                .as_ref()
                .map(|r| (r.uri.as_str(), r.position_ms)),
            Some(("spotify:track:2LD2gT7gwAurzdQDQtILds", 42_500))
        );
    }

    #[test]
    fn remote_playback_hides_local_worker_disconnect_and_clear_transient_resets_receiver() {
        let mut coord = PlaybackCoordinator::new("local-1".into(), "Omarchy".into(), 320);
        coord.apply_connect_cluster(ConnectClusterObservation {
            active_device_id: "tv-1".into(),
            devices: vec![ConnectDeviceObservation {
                id: "tv-1".into(),
                name: "Stue".into(),
                device_type: "TV".into(),
                is_active: true,
                supports_volume: true,
                is_restricted: false,
                volume_percent: Some(80),
            }],
            playing: true,
            ..Default::default()
        });
        coord.apply_receiver_lifecycle(
            ReceiverLifecycle::Error,
            "worker_disconnected".into(),
            "Spotify AP connection closed".into(),
        );
        // Remote playback snapshot must not leak local worker disconnect errors.
        let remote_snap = coord.snapshot();
        assert!(!remote_snap.active_is_local);
        assert!(remote_snap.error_code.is_empty());
        assert!(remote_snap.error_message.is_empty());

        // Clearing transient disconnect errors resets the idle receiver cleanly.
        coord.clear_transient_disconnect_error();
        assert_eq!(coord.receiver.lifecycle, ReceiverLifecycle::Stopped);
        assert!(coord.receiver.error_code.is_empty());
        assert!(coord.receiver.error_message.is_empty());
    }

    #[test]
    fn connect_device_with_raw_id_name_falls_back_to_lan_friendly_name() {
        let mut coord = PlaybackCoordinator::new("local-1".into(), "Omarchy".into(), 320);
        let id = "7a22488d45cc7259f48adee484b6446954e386aa";
        coord.apply_lan_discovery(vec![LanDeviceObservation {
            id: id.into(),
            name: "Lyd på fuggeln".into(),
            device_type: "Speaker".into(),
            brand: "JBL".into(),
            model: "BAR_800".into(),
            activation_required: true,
            volume_percent: None,
            observed_at_ms: 1000,
        }]);
        coord.apply_connect_cluster(ConnectClusterObservation {
            active_device_id: id.into(),
            devices: vec![ConnectDeviceObservation {
                id: id.into(),
                name: id.into(),
                device_type: "Speaker".into(),
                is_active: true,
                supports_volume: true,
                is_restricted: false,
                volume_percent: Some(30),
            }],
            playing: true,
            ..Default::default()
        });
        let devices = coord.devices();
        let speaker = devices.iter().find(|d| d.id == id).unwrap();
        assert_eq!(speaker.name, "Lyd på fuggeln");
    }
}
