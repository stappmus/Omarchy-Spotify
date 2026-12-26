//! Rich in-memory `--mock` Protocol v2 controller for UI development, visual
//! previews, and automated end-to-end socket tests without Spotify credentials.

use crate::ipc::{DisconnectFuture, EventBus, Handler, RpcFuture};
use serde_json::json;
use spotify_core::collections::{filter_entries, sort_entries};
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::protocol::*;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::Mutex;

struct MockState {
    system: SystemState,
    auth: AuthState,
    receiver: ReceiverState,
    playback: PlaybackState,
    devices: Vec<Device>,
    queue: QueueState,
    sleep: SleepState,
    playlists: Vec<MediaItem>,
    playlist_tracks: HashMap<String, Vec<CollectionEntry>>,
    liked: Vec<CollectionEntry>,
    saved_uris: HashMap<String, bool>,
    albums: Vec<CollectionEntry>,
    artists: Vec<CollectionEntry>,
    shows: Vec<CollectionEntry>,
    discover: Vec<MediaItem>,
    local_recent: Vec<CollectionEntry>,
}

pub struct MockController {
    state: Arc<Mutex<MockState>>,
    bus: EventBus,
}

impl MockController {
    pub fn new(bus: EventBus) -> Self {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let rhcp = ArtistRef {
            id: "0L8ExT028jH3ddEcZwqJJ5".into(),
            uri: "spotify:artist:0L8ExT028jH3ddEcZwqJJ5".into(),
            name: "Red Hot Chili Peppers".into(),
        };
        let ccr = ArtistRef {
            id: "3IYUhFvPQItj6xySrBmZkd".into(),
            uri: "spotify:artist:3IYUhFvPQItj6xySrBmZkd".into(),
            name: "Creedence Clearwater Revival".into(),
        };
        let doors = ArtistRef {
            id: "22WZ7M8sxp5THdruNY3gXt".into(),
            uri: "spotify:artist:22WZ7M8sxp5THdruNY3gXt".into(),
            name: "The Doors".into(),
        };

        let track1 = MediaItem {
            kind: MediaKind::Track,
            id: "3d9DChrdc6BOeFsbrZ3Is0".into(),
            uri: "spotify:track:3d9DChrdc6BOeFsbrZ3Is0".into(),
            name: "Under the Bridge".into(),
            subtitle: "Red Hot Chili Peppers".into(),
            artists: vec![rhcp.clone()],
            album: Some(AlbumRef {
                id: "30Perjew8HyGkdSmqguYyg".into(),
                uri: "spotify:album:30Perjew8HyGkdSmqguYyg".into(),
                name: "Blood Sugar Sex Magik (Deluxe Edition)".into(),
            }),
            duration_ms: 264_306,
            artwork_url: "https://i.scdn.co/image/ab67616d0000b273153d79816d853f2694b2cc70".into(),
            playable: true,
            saved: Some(true),
            release_date: "1991".into(),
            ..Default::default()
        };

        let track2 = MediaItem {
            kind: MediaKind::Track,
            id: "4BP3uh0hFLFRb5cjsgLqDh".into(),
            uri: "spotify:track:4BP3uh0hFLFRb5cjsgLqDh".into(),
            name: "Fortunate Son".into(),
            subtitle: "Creedence Clearwater Revival".into(),
            artists: vec![ccr.clone()],
            album: Some(AlbumRef {
                id: "5k3x000000000000000002".into(),
                uri: "spotify:album:5k3x000000000000000002".into(),
                name: "Chronicle: 20 Greatest Hits".into(),
            }),
            duration_ms: 141_773,
            artwork_url: "https://i.scdn.co/image/ab67616d0000b273f29a8f1b05363689600d24b9".into(),
            playable: true,
            saved: Some(true),
            release_date: "1969".into(),
            ..Default::default()
        };

        let track3 = MediaItem {
            kind: MediaKind::Track,
            id: "14XWXWv5FoCbFzLksawpEe".into(),
            uri: "spotify:track:14XWXWv5FoCbFzLksawpEe".into(),
            name: "Riders on the Storm".into(),
            subtitle: "The Doors".into(),
            artists: vec![doors.clone()],
            album: Some(AlbumRef {
                id: "5k3x000000000000000003".into(),
                uri: "spotify:album:5k3x000000000000000003".into(),
                name: "L.A. Woman".into(),
            }),
            duration_ms: 434_720,
            artwork_url: "https://i.scdn.co/image/ab67616d0000b273c1733b05d5c6f16d4c4902aa".into(),
            playable: true,
            saved: Some(false),
            release_date: "1971".into(),
            ..Default::default()
        };

        let pl1 = MediaItem {
            kind: MediaKind::Playlist,
            id: "mockpl1".into(),
            uri: "spotify:playlist:mockpl1".into(),
            name: "Classic Rock Essentials".into(),
            subtitle: "demo".into(),
            artwork_url: track2.artwork_url.clone(),
            playable: true,
            owner_name: "demo".into(),
            editable: true,
            owned: true,
            item_count: 3,
            snapshot_id: "snap-1".into(),
            ..Default::default()
        };

        let pl2 = MediaItem {
            kind: MediaKind::Playlist,
            id: "mockpl2".into(),
            uri: "spotify:playlist:mockpl2".into(),
            name: "Discover Weekly".into(),
            subtitle: "Spotify".into(),
            artwork_url: track1.artwork_url.clone(),
            playable: true,
            owner_name: "Spotify".into(),
            editable: false,
            owned: false,
            item_count: 2,
            snapshot_id: "snap-dw".into(),
            ..Default::default()
        };

        let entries_pl1 = vec![
            CollectionEntry {
                occurrence_id: "pl:mockpl1:0:track1".into(),
                source_index: 0,
                added_at: "2026-08-15T18:20:00Z".into(),
                available: true,
                item: track1.clone(),
            },
            CollectionEntry {
                occurrence_id: "pl:mockpl1:1:track2".into(),
                source_index: 1,
                added_at: "2026-08-16T10:00:00Z".into(),
                available: true,
                item: track2.clone(),
            },
            CollectionEntry {
                occurrence_id: "pl:mockpl1:2:track3".into(),
                source_index: 2,
                added_at: "2026-08-17T12:00:00Z".into(),
                available: true,
                item: track3.clone(),
            },
        ];

        let mut playlist_tracks = HashMap::new();
        playlist_tracks.insert("mockpl1".into(), entries_pl1.clone());
        playlist_tracks.insert("mockpl2".into(), entries_pl1[..2].to_vec());

        let mut saved_uris = HashMap::new();
        saved_uris.insert(track1.uri.clone(), true);
        saved_uris.insert(track2.uri.clone(), true);

        let local_dev = Device {
            id: "mock-local-device".into(),
            name: "Omarchy Spotify".into(),
            device_type: "Computer".into(),
            is_local: true,
            is_active: true,
            is_selected: false,
            reachability: DeviceReachability::Online,
            volume_percent: Some(78),
            activation_required: false,
            lan_brand: String::new(),
            lan_model: String::new(),
            capabilities: DeviceCapabilities::full_local(),
        };
        let sonos_dev = Device {
            id: "mock-sonos-era100".into(),
            name: "Living Room".into(),
            device_type: "Speaker".into(),
            is_local: false,
            is_active: false,
            is_selected: false,
            reachability: DeviceReachability::Online,
            volume_percent: Some(42),
            activation_required: false,
            lan_brand: "Sonos".into(),
            lan_model: "Era 100".into(),
            capabilities: DeviceCapabilities::sonos_lan(true),
        };
        let phone_dev = Device {
            id: "mock-phone".into(),
            name: "Pixel Phone".into(),
            device_type: "Smartphone".into(),
            is_local: false,
            is_active: false,
            is_selected: false,
            reachability: DeviceReachability::Online,
            volume_percent: Some(60),
            activation_required: false,
            lan_brand: String::new(),
            lan_model: String::new(),
            capabilities: DeviceCapabilities::full_connect(true),
        };

        let playback = PlaybackState {
            status: PlaybackStatus::Playing,
            active_device_id: local_dev.id.clone(),
            active_device_name: local_dev.name.clone(),
            active_is_local: true,
            selected_device_id: String::new(),
            pending_operation: PendingOperation::default(),
            item: Some(track1.clone()),
            occurrence_id: "mock:occ:1".into(),
            context_uri: pl1.uri.clone(),
            context_title: pl1.name.clone(),
            context_kind: "playlist".into(),
            position_ms: 42_000,
            duration_ms: track1.duration_ms,
            position_observed_at_ms: now_ms,
            playback_rate: 1.0,
            volume_percent: Some(78),
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            capabilities: DeviceCapabilities::full_local(),
            error_code: String::new(),
            error_message: String::new(),
            resume_preview: None,
        };

        let system = SystemState {
            mock_mode: true,
            ..Default::default()
        };

        let albums = vec![CollectionEntry {
            occurrence_id: "alb:0".into(),
            source_index: 0,
            added_at: "2026-08-10T10:00:00Z".into(),
            available: true,
            item: MediaItem {
                kind: MediaKind::Album,
                id: "30Perjew8HyGkdSmqguYyg".into(),
                uri: "spotify:album:30Perjew8HyGkdSmqguYyg".into(),
                name: "Blood Sugar Sex Magik (Deluxe Edition)".into(),
                subtitle: "Red Hot Chili Peppers".into(),
                artists: vec![rhcp.clone()],
                artwork_url: track1.artwork_url.clone(),
                playable: true,
                saved: Some(true),
                release_date: "1991".into(),
                item_count: 17,
                ..Default::default()
            },
        }];

        let artists = vec![CollectionEntry {
            occurrence_id: "art:0".into(),
            source_index: 0,
            added_at: "2026-08-10T10:00:00Z".into(),
            available: true,
            item: MediaItem {
                kind: MediaKind::Artist,
                id: rhcp.id.clone(),
                uri: rhcp.uri.clone(),
                name: rhcp.name.clone(),
                subtitle: "Artist".into(),
                artwork_url: track1.artwork_url.clone(),
                playable: true,
                saved: Some(true),
                ..Default::default()
            },
        }];

        let state = MockState {
            system,
            auth: AuthState {
                status: AuthStatus::Connected,
                account_gen: 1,
                username: "demo".into(),
                display_name: "Demo Listener".into(),
                country: "NO".into(),
                avatar_url: String::new(),
                credential_store: "file".into(),
                pairing_url: String::new(),
                pairing_code: String::new(),
                error_code: String::new(),
                error_message: String::new(),
            },
            receiver: ReceiverState {
                lifecycle: ReceiverLifecycle::Ready,
                explicitly_stopped: false,
                device_id: local_dev.id.clone(),
                device_name: local_dev.name.clone(),
                bitrate_kbps: 320,
                has_loaded_media: true,
                error_code: String::new(),
                error_message: String::new(),
            },
            playback,
            devices: vec![local_dev, sonos_dev, phone_dev],
            queue: QueueState {
                current: Some(entries_pl1[0].clone()),
                upcoming: entries_pl1[1..].to_vec(),
                complete: true,
                ..QueueState::default()
            },
            sleep: SleepState::default(),
            playlists: vec![pl1, pl2.clone()],
            playlist_tracks,
            liked: entries_pl1[..2].to_vec(),
            saved_uris,
            albums,
            artists,
            shows: Vec::new(),
            discover: vec![pl2],
            local_recent: entries_pl1,
        };

        Self {
            state: Arc::new(Mutex::new(state)),
            bus,
        }
    }

    fn snapshot_from(s: &MockState) -> FullSnapshot {
        FullSnapshot {
            system: s.system.clone(),
            auth: s.auth.clone(),
            receiver: s.receiver.clone(),
            playback: s.playback.clone(),
            devices: s.devices.clone(),
            queue: s.queue.clone(),
            sleep: s.sleep.clone(),
            sidebar_playlists: s.playlists.clone(),
        }
    }
}

impl Handler for MockController {
    fn handle(&self, _client_id: u64, req: Request) -> RpcFuture<'_> {
        Box::pin(async move {
            let mut s = self.state.lock().await;
            let now_ms = chrono::Utc::now().timestamp_millis();

            let requires_gen = !req.method.starts_with("system.")
                && !matches!(
                    req.method.as_str(),
                    "auth.restore" | "auth.begin_login" | "auth.cancel_login"
                );
            if requires_gen {
                match req.account_gen {
                    None => {
                        return Err(ApiError::new(
                            ErrorCode::InvalidRequest,
                            "Missing required account_gen for account-scoped request.",
                        ));
                    }
                    Some(g) if g != s.auth.account_gen => {
                        return Err(ApiError::new(
                            ErrorCode::StaleAccount,
                            "Account changed; discarding stale request.",
                        ));
                    }
                    Some(_) => {}
                }
            }

            match req.method.as_str() {
                "system.hello" | "system.get_snapshot" => Ok(json!({
                    "revision": self.bus.current_revision(),
                    "snapshot": Self::snapshot_from(&s),
                })),
                "system.set_demand" => Ok(json!({})),
                "system.update_config" => {
                    let params: UpdateConfigParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    if let Some(name) = params.device_name.filter(|v| !v.trim().is_empty()) {
                        s.system.device_name = name.clone();
                        s.receiver.device_name = name.clone();
                        if let Some(dev) = s.devices.iter_mut().find(|d| d.is_local) {
                            dev.name = name.clone();
                        }
                        if s.playback.active_is_local {
                            s.playback.active_device_name = name;
                        }
                    }
                    if let Some(br) = params.bitrate_kbps {
                        s.system.bitrate_kbps = br;
                        s.receiver.bitrate_kbps = br;
                    }
                    if let Some(mins) = params.idle_shutdown_minutes {
                        s.system.idle_shutdown_minutes = mins.min(1440);
                    }
                    if let Some(mode) = params.observation_mode {
                        s.system.observation_mode = ObservationMode::from_setting(&mode);
                    }
                    self.bus
                        .emit("system.changed", serde_json::to_value(&s.system).unwrap());
                    self.bus
                        .emit("devices.changed", json!({ "devices": s.devices }));
                    Ok(json!({ "system": s.system }))
                }
                "system.diagnostics" => Ok(json!({
                    "report": format!("Omarchy Spotify v{} (mock mode)\nProtocol: v{}\nAuth: {:?}", s.system.backend_version, PROTOCOL_VERSION, s.auth.status),
                    "structured": { "mock_mode": true, "protocol_version": PROTOCOL_VERSION }
                })),
                "auth.restore" => Ok(json!({ "auth": s.auth })),
                "auth.begin_login" => {
                    s.auth.status = AuthStatus::Connected;
                    s.auth.account_gen += 1;
                    s.auth.username = "demo".into();
                    s.auth.display_name = "Demo Listener".into();
                    self.bus
                        .emit("auth.changed", serde_json::to_value(&s.auth).unwrap());
                    Ok(json!({ "auth": s.auth }))
                }
                "auth.cancel_login" | "auth.logout" => {
                    s.auth.account_gen += 1;
                    s.auth = AuthState::signed_out(s.auth.account_gen);
                    self.bus
                        .emit("auth.changed", serde_json::to_value(&s.auth).unwrap());
                    Ok(json!({ "auth": s.auth }))
                }
                "playback.play" => {
                    s.playback.status = PlaybackStatus::Playing;
                    s.playback.position_observed_at_ms = now_ms;
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "playback": s.playback }))
                }
                "playback.pause" => {
                    s.playback.status = PlaybackStatus::Paused;
                    s.playback.position_observed_at_ms = now_ms;
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "playback": s.playback }))
                }
                "playback.toggle" => {
                    s.playback.status = if s.playback.status == PlaybackStatus::Playing {
                        PlaybackStatus::Paused
                    } else {
                        PlaybackStatus::Playing
                    };
                    s.playback.position_observed_at_ms = now_ms;
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "playback": s.playback }))
                }
                "playback.stop_local" => {
                    s.receiver.lifecycle = ReceiverLifecycle::Stopped;
                    s.receiver.explicitly_stopped = true;
                    s.receiver.has_loaded_media = false;
                    s.playback.status = PlaybackStatus::Idle;
                    s.playback.item = None;
                    self.bus.emit(
                        "receiver.changed",
                        serde_json::to_value(&s.receiver).unwrap(),
                    );
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "receiver": s.receiver, "playback": s.playback }))
                }
                "playback.next" | "playback.previous" => {
                    if let Some(next_entry) = s.queue.upcoming.first().cloned() {
                        s.playback.item = Some(next_entry.item.clone());
                        s.playback.duration_ms = next_entry.item.duration_ms;
                        s.playback.position_ms = 0;
                        s.playback.position_observed_at_ms = now_ms;
                        s.playback.occurrence_id = next_entry.occurrence_id.clone();
                    }
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "playback": s.playback }))
                }
                "playback.seek" => {
                    let p: SeekParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    s.playback.position_ms = p.position_ms.min(s.playback.duration_ms.max(1));
                    s.playback.position_observed_at_ms = now_ms;
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "playback": s.playback }))
                }
                "playback.set_volume" => {
                    let p: SetVolumeParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let pct = p.percent.min(100);
                    s.playback.volume_percent = Some(pct);
                    s.playback.muted = pct == 0;
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "volume_percent": pct }))
                }
                "playback.adjust_volume" => {
                    let p: AdjustVolumeParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let cur = i16::from(s.playback.volume_percent.unwrap_or(50));
                    let next = (cur + i16::from(p.delta)).clamp(0, 100) as u8;
                    s.playback.volume_percent = Some(next);
                    s.playback.muted = next == 0;
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "volume_percent": next }))
                }
                "playback.toggle_mute" => {
                    s.playback.muted = !s.playback.muted;
                    let pct = if s.playback.muted { 0 } else { 78 };
                    s.playback.volume_percent = Some(pct);
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "muted": s.playback.muted, "volume_percent": pct }))
                }
                "playback.set_shuffle" => {
                    let p: SetShuffleParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    s.playback.shuffle = p.enabled;
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "shuffle": p.enabled }))
                }
                "playback.set_repeat" => {
                    let p: SetRepeatParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    s.playback.repeat = p.mode;
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "repeat": p.mode }))
                }
                "playback.load" | "playback.resume_last" | "playback.start_radio" => {
                    s.receiver.explicitly_stopped = false;
                    s.receiver.lifecycle = ReceiverLifecycle::Ready;
                    s.playback.status = PlaybackStatus::Playing;
                    s.playback.position_ms = 0;
                    s.playback.position_observed_at_ms = now_ms;
                    if let Some(first) = s.local_recent.first().cloned() {
                        s.playback.item = Some(first.item.clone());
                        s.playback.duration_ms = first.item.duration_ms;
                    }
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    if req.method == "playback.start_radio" {
                        Ok(
                            json!({ "source": "spotify_radio", "title": "Track Radio", "playback": s.playback }),
                        )
                    } else {
                        Ok(json!({ "playback": s.playback }))
                    }
                }
                "queue.get" => Ok(json!({ "queue": s.queue })),
                "queue.add" => Ok(json!({})),
                "devices.list" | "devices.discover_lan" => {
                    Ok(json!({ "devices": s.devices, "partial": false }))
                }
                "devices.select" | "devices.transfer" | "devices.activate_lan" => {
                    let id = req.params["device_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    for dev in &mut s.devices {
                        dev.is_active = dev.id == id;
                        dev.is_selected = dev.id == id;
                    }
                    if let Some(dev) = s.devices.iter().find(|d| d.id == id).cloned() {
                        s.playback.active_device_id = dev.id.clone();
                        s.playback.active_device_name = dev.name.clone();
                        s.playback.active_is_local = dev.is_local;
                        s.playback.capabilities = dev.capabilities;
                        s.playback.volume_percent = dev.volume_percent;
                    }
                    self.bus
                        .emit("devices.changed", json!({ "devices": s.devices }));
                    self.bus.emit(
                        "playback.changed",
                        serde_json::to_value(&s.playback).unwrap(),
                    );
                    Ok(json!({ "devices": s.devices, "playback": s.playback }))
                }
                "home.get" => Ok(serde_json::to_value(HomePage {
                    continue_listening: s.playback.item.clone(),
                    local_recent: s.local_recent.clone(),
                    recent_playlists: s.playlists.clone(),
                    saved_albums: s.albums.iter().map(|e| e.item.clone()).collect(),
                    discover_playlists: s.discover.clone(),
                    followed_artists: s.artists.iter().map(|e| e.item.clone()).collect(),
                    local_history_note: "Recently played through Omarchy Spotify on this device."
                        .into(),
                })
                .unwrap()),
                "home.clear_local_history" => {
                    s.local_recent.clear();
                    Ok(serde_json::to_value(HomePage {
                        continue_listening: s.playback.item.clone(),
                        local_recent: Vec::new(),
                        recent_playlists: s.playlists.clone(),
                        saved_albums: s.albums.iter().map(|e| e.item.clone()).collect(),
                        discover_playlists: s.discover.clone(),
                        followed_artists: s.artists.iter().map(|e| e.item.clone()).collect(),
                        local_history_note:
                            "Recently played through Omarchy Spotify on this device.".into(),
                    })
                    .unwrap())
                }
                "collections.get" => {
                    let p: CollectionGetParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let mut items = match p.kind.as_str() {
                        "liked_tracks" => s.liked.clone(),
                        "saved_albums" => s.albums.clone(),
                        "followed_artists" => s.artists.clone(),
                        "saved_shows" => s.shows.clone(),
                        "discover" => s
                            .discover
                            .iter()
                            .enumerate()
                            .map(|(i, item)| CollectionEntry {
                                occurrence_id: format!("disc:{i}"),
                                source_index: i as u32,
                                added_at: String::new(),
                                available: true,
                                item: item.clone(),
                            })
                            .collect(),
                        "playlist" => s.playlist_tracks.get(&p.id).cloned().unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    if !p.filter.trim().is_empty() {
                        items = filter_entries(&items, &p.filter);
                    }
                    sort_entries(&mut items, &p.sort);
                    let total = items.len() as u32;
                    let pl_meta = s.playlists.iter().find(|pl| pl.id == p.id);
                    Ok(serde_json::to_value(CollectionPage {
                        collection_key: format!("{}:{}", p.kind, p.id),
                        kind: p.kind.clone(),
                        title: pl_meta.map(|pl| pl.name.clone()).unwrap_or(p.kind),
                        subtitle: format!("{total} items"),
                        context_uri: pl_meta.map(|pl| pl.uri.clone()).unwrap_or_default(),
                        snapshot_id: pl_meta.map(|pl| pl.snapshot_id.clone()).unwrap_or_default(),
                        editable: pl_meta.is_some_and(|pl| pl.editable),
                        owned: pl_meta.is_some_and(|pl| pl.owned),
                        items,
                        total,
                        complete: true,
                        filter: p.filter,
                        sort: if p.sort.is_empty() {
                            "default".into()
                        } else {
                            p.sort
                        },
                        scanned_pages: 1,
                        ..Default::default()
                    })
                    .unwrap())
                }
                "detail.get" => {
                    let p: DetailGetParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let item = s
                        .artists
                        .first()
                        .map(|e| e.item.clone())
                        .unwrap_or_default();
                    Ok(serde_json::to_value(DetailPage {
                        kind: p.kind,
                        item,
                        followers: 38_400_000,
                        saved: true,
                        sections: vec![
                            DetailSection {
                                id: "top_tracks".into(),
                                title: "Top songs".into(),
                                layout: "list".into(),
                                entries: s.local_recent.clone(),
                                next_cursor: String::new(),
                            },
                            DetailSection {
                                id: "albums".into(),
                                title: "Albums & EPs".into(),
                                layout: "grid".into(),
                                entries: s.albums.clone(),
                                next_cursor: String::new(),
                            },
                        ],
                    })
                    .unwrap())
                }
                "search.query" => {
                    let p: SearchQueryParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let matched = filter_entries(&s.local_recent, &p.query);
                    let mut results = BTreeMap::new();
                    results.insert(
                        "track".into(),
                        CollectionPage {
                            collection_key: format!("search:track:{}", p.query),
                            kind: "track".into(),
                            title: p.query.clone(),
                            total: matched.len() as u32,
                            items: matched,
                            complete: true,
                            ..Default::default()
                        },
                    );
                    Ok(serde_json::to_value(SearchResults {
                        query: p.query,
                        results,
                    })
                    .unwrap())
                }
                "library.check" => {
                    let p: LibraryCheckParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let mut out = BTreeMap::new();
                    for u in p.uris {
                        let saved = s.saved_uris.get(&u).copied().unwrap_or(false);
                        out.insert(u, saved);
                    }
                    Ok(json!({ "saved": out }))
                }
                "library.set_saved" => {
                    let p: LibrarySetSavedParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let mut out = BTreeMap::new();
                    for u in p.uris {
                        s.saved_uris.insert(u.clone(), p.saved);
                        out.insert(u, p.saved);
                    }
                    self.bus
                        .emit("library.saved_changed", json!({ "saved": out }));
                    Ok(json!({ "saved": out }))
                }
                "playlists.create" => {
                    let p: PlaylistCreateParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let id = format!("mockpl{}", s.playlists.len() + 1);
                    let pl = MediaItem {
                        kind: MediaKind::Playlist,
                        id: id.clone(),
                        uri: format!("spotify:playlist:{id}"),
                        name: p.name,
                        subtitle: "demo".into(),
                        playable: true,
                        owner_name: "demo".into(),
                        editable: true,
                        owned: true,
                        snapshot_id: "snap-new".into(),
                        ..Default::default()
                    };
                    s.playlists.insert(0, pl.clone());
                    s.playlist_tracks.insert(id.clone(), Vec::new());
                    self.bus.emit(
                        "playlists.changed",
                        json!({ "sidebar_playlists": s.playlists, "changed_playlist_id": id }),
                    );
                    Ok(json!({ "playlist": pl }))
                }
                "playlists.add_items" | "playlists.remove_items" | "playlists.reorder" => {
                    Ok(json!({ "snapshot_id": "snap-updated" }))
                }
                "playlists.make_editable_copy" => {
                    let p: PlaylistCopyParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let pl = MediaItem {
                        kind: MediaKind::Playlist,
                        id: "mockcopy".into(),
                        uri: "spotify:playlist:mockcopy".into(),
                        name: p.name.unwrap_or_else(|| "My Copy".into()),
                        owner_name: "demo".into(),
                        editable: true,
                        owned: true,
                        ..Default::default()
                    };
                    Ok(json!({
                        "playlist": pl,
                        "copied_count": 2,
                        "omitted_count": 0,
                        "original_removed": true
                    }))
                }
                "sleep.set" => {
                    let p: SleepSetParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let mins = p.minutes.unwrap_or(15);
                    s.sleep = SleepState {
                        mode: p.mode,
                        ends_at_ms: if p.mode == SleepMode::Minutes {
                            now_ms + i64::from(mins) * 60_000
                        } else {
                            0
                        },
                        remaining_secs: if p.mode == SleepMode::Minutes {
                            u64::from(mins) * 60
                        } else {
                            0
                        },
                        target_occurrence_id: s.playback.occurrence_id.clone(),
                    };
                    self.bus
                        .emit("sleep.changed", serde_json::to_value(&s.sleep).unwrap());
                    Ok(json!({ "sleep": s.sleep }))
                }
                "sleep.clear" => {
                    s.sleep = SleepState::default();
                    self.bus
                        .emit("sleep.changed", serde_json::to_value(&s.sleep).unwrap());
                    Ok(json!({ "sleep": s.sleep }))
                }
                _ => Err(ApiError::new(
                    ErrorCode::UnknownMethod,
                    format!("Unknown method: {}", req.method),
                )),
            }
        })
    }

    fn on_client_disconnected(&self, _client_id: u64) -> DisconnectFuture<'_> {
        Box::pin(async {})
    }
}
