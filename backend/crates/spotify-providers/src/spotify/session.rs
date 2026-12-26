//! Account-scoped Spotify session backed by `spotify_native::NativeSession`,
//! with in-process Premium verification (zero subprocess `auth-probe` hack),
//! bounded per-account caches, and push-driven Connect dealer observation.

use super::transport::{NativeApi, retry_read};
use crate::vault::StoredCredentials;
use anyhow::Result;
use prost::Message as ProstMessage;
use serde_json::Value;
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::playback::{
    ConnectClusterObservation, ConnectDeviceObservation, connect_volume_to_percent,
};
use spotify_core::protocol::RepeatMode;
use spotify_native::proto::connect::{self, Cluster};
use spotify_native::proto::metadata::{
    self, Album, Artist, BatchedEntityRequest, EntityRequest, Episode, ExtensionQuery, Show, Track,
};
use spotify_native::proto::playlist4::SelectedListContent;
use spotify_native::{Credentials, ErrorKind, NativeSession};
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, broadcast, watch};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(35);
const METADATA_BATCH_SIZE: usize = 100;
const METADATA_CACHE_CAP: usize = 1500;

#[derive(Clone, Debug)]
pub enum SessionConnectError {
    NoLogin,
    NotPremium,
    EntitlementUnknown,
    Offline(String),
}

impl SessionConnectError {
    pub fn to_api_error(&self) -> ApiError {
        match self {
            Self::NoLogin => ApiError::new(ErrorCode::Unauthenticated, "Not logged in to Spotify."),
            Self::NotPremium => ApiError::new(
                ErrorCode::PremiumRequired,
                "Spotify Premium is required for Omarchy Spotify.",
            ),
            Self::EntitlementUnknown => ApiError::new(
                ErrorCode::EntitlementUnknown,
                "Could not verify Spotify account type yet. Try again.",
            ),
            Self::Offline(msg) => ApiError::new(ErrorCode::Offline, msg.clone()),
        }
    }
}

fn map_native_connect_error(err: spotify_native::Error) -> SessionConnectError {
    match err.kind {
        ErrorKind::PremiumRequired => SessionConnectError::NotPremium,
        ErrorKind::Unauthenticated => SessionConnectError::NoLogin,
        ErrorKind::FailedPrecondition if err.message.contains("entitlement_unknown") => {
            SessionConnectError::EntitlementUnknown
        }
        _ => SessionConnectError::Offline(err.to_string()),
    }
}

#[derive(Clone)]
pub struct LibraryEntry {
    pub uri: String,
    pub added_at: i64,
}

pub type SearchCacheMap = HashMap<(String, usize, usize), (Value, Instant)>;

#[derive(Default)]
pub struct AccountCaches {
    pub tracks: StdMutex<HashMap<String, Arc<Track>>>,
    pub albums: StdMutex<HashMap<String, Arc<Album>>>,
    pub artists: StdMutex<HashMap<String, Arc<Artist>>>,
    pub episodes: StdMutex<HashMap<String, Arc<Episode>>>,
    pub shows: StdMutex<HashMap<String, Arc<Show>>>,
    pub library_sets: Mutex<HashMap<&'static str, (Vec<LibraryEntry>, Instant)>>,
    pub rootlist: Mutex<Option<(SelectedListContent, Instant)>>,
    pub search: Mutex<SearchCacheMap>,
}

/// Push-driven Connect dealer observer broadcasting `Cluster` updates live.
pub struct ConnectObserver {
    cluster: StdMutex<Cluster>,
    updates: broadcast::Sender<Cluster>,
    closed: watch::Receiver<bool>,
}

impl ConnectObserver {
    async fn get_or_start(
        slot: &Mutex<Option<Arc<Self>>>,
        start: impl Future<Output = Result<Arc<Self>>>,
    ) -> Result<Arc<Self>> {
        let mut guard = slot.lock().await;
        if let Some(existing) = guard.as_ref()
            && !existing.is_closed()
        {
            return Ok(Arc::clone(existing));
        }
        let observer = start.await?;
        *guard = Some(Arc::clone(&observer));
        Ok(observer)
    }

    pub async fn start(session: &Arc<NativeSession>) -> Result<Arc<Self>> {
        let dealer = session.dealer().await?;
        let mut conn_ids = dealer.subscribe_connection_ids();
        let mut dealer_clusters = dealer.subscribe_clusters();
        let mut dealer_closed = dealer.closed_receiver();

        let initial = session
            .register_connect_observer_if_idle()
            .await?
            .unwrap_or_default();
        let (updates_tx, _) = broadcast::channel(64);
        let (closed_tx, closed_rx) = watch::channel(false);
        let observer = Arc::new(Self {
            cluster: StdMutex::new(initial),
            updates: updates_tx,
            closed: closed_rx,
        });

        let weak = Arc::downgrade(&observer);
        let session_bg = Arc::clone(session);
        tokio::spawn(async move {
            loop {
                let next_cluster = tokio::select! {
                    id = conn_ids.recv() => match id {
                        Ok(_) => {
                            match session_bg.register_connect_observer_if_idle().await {
                                Ok(cluster) => cluster,
                                Err(err) => {
                                    log::warn!("Connect observer re-registration failed: {err}");
                                    break;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => None,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    upd = dealer_clusters.recv() => match upd {
                        Ok(cluster) => Some(cluster),
                        Err(broadcast::error::RecvError::Lagged(_)) => None,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    res = dealer_closed.changed() => {
                        if res.is_err() || *dealer_closed.borrow() {
                            break;
                        }
                        None
                    }
                };
                let Some(obs) = weak.upgrade() else {
                    break;
                };
                if let Some(cluster) = next_cluster {
                    *obs.cluster.lock().unwrap_or_else(|e| e.into_inner()) = cluster.clone();
                    let _ = obs.updates.send(cluster);
                }
            }
            let _ = closed_tx.send(true);
        });
        Ok(observer)
    }

    pub fn cluster(&self) -> Cluster {
        self.cluster
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Subscribes BEFORE reading the initial cluster snapshot so no dealer
    /// update between initial read and subscription can be missed.
    pub fn subscribe_with_initial(
        &self,
    ) -> (Cluster, broadcast::Receiver<Cluster>, watch::Receiver<bool>) {
        let rx = self.updates.subscribe();
        let initial = self.cluster();
        (initial, rx, self.closed.clone())
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }
}

pub struct SpotifySession {
    session: Arc<NativeSession>,
    pub caches: AccountCaches,
    observer: Mutex<Option<Arc<ConnectObserver>>>,
    pub display_name: String,
    pub avatar_url: String,
}

impl SpotifySession {
    /// Connects using stored credentials with in-process Premium verification.
    pub async fn connect_stored(
        stored: &StoredCredentials,
        device_id: String,
    ) -> Result<Arc<Self>, SessionConnectError> {
        let credentials = stored
            .to_native()
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        Self::connect_inner(&credentials, device_id).await
    }

    /// Connects fresh pairing credentials, verifies Premium in-process, and
    /// extracts reusable credentials directly from APWelcome (zero temp files).
    pub async fn connect_fresh(
        credentials: Credentials,
        device_id: String,
    ) -> Result<(Arc<Self>, StoredCredentials), SessionConnectError> {
        let wrapped = Self::connect_inner(&credentials, device_id).await?;
        let stored = StoredCredentials::from_native(wrapped.session.reusable_credentials())
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        Ok((wrapped, stored))
    }

    async fn connect_inner(
        credentials: &Credentials,
        device_id: String,
    ) -> Result<Arc<Self>, SessionConnectError> {
        let session = tokio::time::timeout(
            CONNECT_TIMEOUT,
            NativeSession::connect(credentials, device_id),
        )
        .await
        .map_err(|_| SessionConnectError::Offline("Timed out connecting to Spotify.".into()))?
        .map_err(map_native_connect_error)?;

        let username = session.username().to_string();
        let profile = NativeApi::new(&session)
            .get_user_profile(&username, Some(0), Some(0))
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .unwrap_or(Value::Null);
        let display_name = profile["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&username)
            .to_string();
        let avatar_url = profile["image_url"]
            .as_str()
            .and_then(spotify_core::artwork::validate_artwork_url)
            .unwrap_or_default();

        Ok(Arc::new(Self {
            session,
            caches: AccountCaches::default(),
            observer: Mutex::new(None),
            display_name,
            avatar_url,
        }))
    }

    pub fn api(&self) -> NativeApi {
        NativeApi::new(&self.session)
    }

    pub fn native(&self) -> &Arc<NativeSession> {
        &self.session
    }

    pub fn username(&self) -> String {
        self.session.username().to_string()
    }

    pub fn country(&self) -> String {
        self.session.country()
    }

    pub fn is_valid(&self) -> bool {
        self.session.is_valid()
    }

    pub fn ap_closed_receiver(&self) -> watch::Receiver<bool> {
        self.session.ap_closed_receiver()
    }

    pub fn shutdown(&self) {
        self.session.shutdown();
    }

    pub async fn shutdown_async(&self) {
        self.session.shutdown();
    }

    pub async fn streaming_token(&self) -> Result<String> {
        Ok(self.session.tokens().auth_token().await?)
    }

    pub async fn observer(&self) -> Result<Arc<ConnectObserver>> {
        ConnectObserver::get_or_start(&self.observer, ConnectObserver::start(&self.session)).await
    }

    pub async fn get_tracks(&self, uris: &[String]) -> Result<Vec<Option<Arc<Track>>>> {
        fetch_metadata(self, &self.caches.tracks, metadata::EXT_TRACK_V4, uris).await
    }

    pub async fn get_albums(&self, uris: &[String]) -> Result<Vec<Option<Arc<Album>>>> {
        fetch_metadata(self, &self.caches.albums, metadata::EXT_ALBUM_V4, uris).await
    }

    pub async fn get_artists(&self, uris: &[String]) -> Result<Vec<Option<Arc<Artist>>>> {
        fetch_metadata(self, &self.caches.artists, metadata::EXT_ARTIST_V4, uris).await
    }

    pub async fn get_episodes(&self, uris: &[String]) -> Result<Vec<Option<Arc<Episode>>>> {
        fetch_metadata(self, &self.caches.episodes, metadata::EXT_EPISODE_V4, uris).await
    }

    pub async fn get_shows(&self, uris: &[String]) -> Result<Vec<Option<Arc<Show>>>> {
        fetch_metadata(self, &self.caches.shows, metadata::EXT_SHOW_V4, uris).await
    }

    /// Converts a protobuf `Cluster` into a domain `ConnectClusterObservation`,
    /// enriching the active track via the metadata cache.
    pub async fn cluster_to_observation(&self, cluster: &Cluster) -> ConnectClusterObservation {
        let own_id = self.session.device_id();
        let devices: Vec<ConnectDeviceObservation> = cluster
            .device
            .iter()
            .filter(|(id, info)| {
                id.as_str() != own_id && !info.capabilities.as_ref().is_some_and(|c| c.hidden)
            })
            .map(|(id, info)| ConnectDeviceObservation {
                id: id.clone(),
                name: device_display_name(id, info),
                device_type: map_device_type(info.device_type).to_string(),
                is_active: *id == cluster.active_device_id,
                supports_volume: info
                    .capabilities
                    .as_ref()
                    .is_some_and(|c| !c.disable_volume),
                is_restricted: info
                    .capabilities
                    .as_ref()
                    .is_some_and(|c| !c.is_controllable),
                volume_percent: Some(connect_volume_to_percent(info.volume.min(65535) as u16)),
            })
            .collect();

        let default_state = connect::PlayerState::default();
        let state = cluster.player_state.as_ref().unwrap_or(&default_state);
        let default_track = connect::ProvidedTrack::default();
        let track = state.track.as_ref().unwrap_or(&default_track);
        let track_uri = track.uri.as_str();
        let item = if track_uri.starts_with("spotify:track:") {
            self.get_tracks(&[track_uri.to_string()])
                .await
                .ok()
                .and_then(|mut v| v.pop().flatten())
                .map(|t| super::mapping::map_track(&t))
        } else if track_uri.starts_with("spotify:episode:") {
            self.get_episodes(&[track_uri.to_string()])
                .await
                .ok()
                .and_then(|mut v| v.pop().flatten())
                .map(|e| super::mapping::map_episode(&e))
        } else {
            None
        };

        let opts = state.options.as_ref();
        let repeat = if opts.is_some_and(|o| o.repeating_track) {
            RepeatMode::Track
        } else if opts.is_some_and(|o| o.repeating_context) {
            RepeatMode::Context
        } else {
            RepeatMode::Off
        };

        let context_kind = state
            .context_uri
            .split(':')
            .nth(1)
            .unwrap_or_default()
            .to_string();
        let context_title = state
            .context_metadata
            .get("context_description")
            .cloned()
            .unwrap_or_default();

        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut position_ms = state.position_as_of_timestamp.max(0);
        if state.is_playing && !state.is_paused {
            let speed = if state.playback_speed > 0.0 {
                state.playback_speed
            } else {
                1.0
            };
            position_ms += ((now_ms - state.timestamp).max(0) as f64 * speed) as i64;
        }
        if state.duration > 0 {
            position_ms = position_ms.min(state.duration);
        }

        ConnectClusterObservation {
            active_device_id: cluster.active_device_id.clone(),
            devices,
            playing: state.is_playing && !state.is_paused,
            paused: state.is_paused,
            item,
            occurrence_id: format!("connect:{}:{}", state.session_id, track.uid),
            context_uri: state.context_uri.clone(),
            context_title,
            context_kind,
            position_ms: position_ms.max(0) as u32,
            duration_ms: state.duration.max(0) as u32,
            observed_at_ms: now_ms,
            playback_rate: if state.playback_speed > 0.0 {
                state.playback_speed
            } else {
                1.0
            },
            shuffle: opts.is_some_and(|o| o.shuffling_context),
            repeat,
        }
    }
}

async fn fetch_metadata<T: ProstMessage + Default + Send + Sync + 'static>(
    session: &SpotifySession,
    cache_mutex: &StdMutex<HashMap<String, Arc<T>>>,
    ext: i32,
    uris: &[String],
) -> Result<Vec<Option<Arc<T>>>> {
    let mut found: HashMap<String, Arc<T>> = HashMap::new();
    let mut missing = Vec::new();
    {
        let cache = cache_mutex.lock().unwrap_or_else(|e| e.into_inner());
        for uri in uris {
            match cache.get(uri) {
                Some(item) => {
                    found.insert(uri.clone(), item.clone());
                }
                None if !missing.contains(uri) => missing.push(uri.clone()),
                None => {}
            }
        }
    }

    for batch in missing.chunks(METADATA_BATCH_SIZE) {
        let request = BatchedEntityRequest {
            entity_request: batch
                .iter()
                .map(|uri| EntityRequest {
                    entity_uri: uri.clone(),
                    query: vec![ExtensionQuery {
                        extension_kind: ext,
                        etag: String::new(),
                    }],
                })
                .collect(),
        };
        let spclient = session.api();
        let response = retry_read(|| spclient.get_extended_metadata(&request)).await?;
        let mut fetched = Vec::new();
        for array in response.extended_metadata {
            for data in array.extension_data {
                let Some(any) = data.extension_data.as_ref() else {
                    continue;
                };
                if let Ok(message) = T::decode(any.value.as_slice()) {
                    fetched.push((data.entity_uri.clone(), Arc::new(message)));
                }
            }
        }
        let mut cache = cache_mutex.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() + fetched.len() > METADATA_CACHE_CAP {
            let drop_count = (cache.len() / 2).max(fetched.len());
            let keys: Vec<String> = cache.keys().take(drop_count).cloned().collect();
            for k in keys {
                cache.remove(&k);
            }
        }
        for (uri, item) in fetched {
            cache.insert(uri.clone(), item.clone());
            found.insert(uri, item);
        }
    }

    Ok(uris.iter().map(|u| found.get(u).cloned()).collect())
}

fn device_display_name(id: &str, info: &connect::DeviceInfo) -> String {
    if info.selected_alias_id != 0
        && let Some(alias) = info
            .device_aliases
            .get(&info.selected_alias_id)
            .or_else(|| {
                info.device_aliases
                    .values()
                    .find(|a| a.id == info.selected_alias_id)
            })
            .filter(|a| !a.display_name.trim().is_empty())
    {
        return alias.display_name.trim().to_string();
    }

    let raw_name = info.name.trim();
    if !raw_name.is_empty() && raw_name != id {
        return raw_name.to_string();
    }

    let mut aliases: Vec<&connect::DeviceAlias> = info
        .device_aliases
        .values()
        .filter(|a| !a.display_name.trim().is_empty())
        .collect();
    aliases.sort_by_key(|a| (a.is_group, a.id));
    if let Some(alias) = aliases.first() {
        return alias.display_name.trim().to_string();
    }

    if !raw_name.is_empty() {
        raw_name.to_string()
    } else {
        id.to_string()
    }
}

fn map_device_type(device_type: i32) -> &'static str {
    match device_type {
        connect::DEVICE_COMPUTER | connect::DEVICE_CHROMEBOOK => "Computer",
        connect::DEVICE_TABLET => "Tablet",
        connect::DEVICE_SMARTPHONE => "Smartphone",
        connect::DEVICE_SPEAKER => "Speaker",
        connect::DEVICE_TV => "TV",
        connect::DEVICE_AVR => "AVR",
        connect::DEVICE_STB => "STB",
        connect::DEVICE_AUDIO_DONGLE => "AudioDongle",
        connect::DEVICE_GAME_CONSOLE => "GameConsole",
        connect::DEVICE_CAST_VIDEO => "CastVideo",
        connect::DEVICE_CAST_AUDIO => "CastAudio",
        connect::DEVICE_AUTOMOBILE | connect::DEVICE_CAR_THING => "Automobile",
        connect::DEVICE_SMARTWATCH => "Smartwatch",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interrupted_observer_start_does_not_block_retry() {
        let slot = Mutex::new(None);
        let mut started = false;
        {
            let mut first = Box::pin(ConnectObserver::get_or_start(&slot, async {
                started = true;
                std::future::pending().await
            }));
            tokio::select! {
                biased;
                _ = &mut first => panic!("observer should still be starting"),
                _ = std::future::ready(()) => {}
            }
        }
        assert!(started);
        assert!(
            slot.try_lock()
                .expect("cancelled startup released the lock")
                .is_none()
        );

        let failed = ConnectObserver::get_or_start(&slot, async {
            Err(anyhow::anyhow!("registration failed"))
        })
        .await;
        assert!(failed.is_err());
        assert!(
            slot.try_lock()
                .expect("failed startup released the lock")
                .is_none()
        );

        let (updates, _) = broadcast::channel(1);
        let (_closed_tx, closed) = watch::channel(false);
        let observer = Arc::new(ConnectObserver {
            cluster: StdMutex::new(Cluster::default()),
            updates,
            closed,
        });
        let retry = ConnectObserver::get_or_start(&slot, async { Ok(Arc::clone(&observer)) })
            .await
            .expect("observer startup can be retried");
        let cached = ConnectObserver::get_or_start(&slot, async {
            panic!("a live observer should be reused")
        })
        .await
        .unwrap();
        assert!(Arc::ptr_eq(&retry, &observer));
        assert!(Arc::ptr_eq(&cached, &observer));
    }

    #[test]
    fn device_display_name_prefers_selected_or_fallback_alias_over_raw_device_id() {
        let id = "7a22488d45cc7259f48adee484b6446954e386aa";
        let mut aliases = HashMap::new();
        aliases.insert(
            1,
            connect::DeviceAlias {
                id: 1,
                display_name: "Lyd på fuggeln".into(),
                is_group: false,
            },
        );
        let mut info = connect::DeviceInfo {
            name: id.into(),
            selected_alias_id: 1,
            device_aliases: aliases,
            ..Default::default()
        };
        assert_eq!(device_display_name(id, &info), "Lyd på fuggeln");

        // Also works if selected_alias_id is 0 and name is the raw device id.
        info.selected_alias_id = 0;
        assert_eq!(device_display_name(id, &info), "Lyd på fuggeln");

        // Regular device name is preserved when no selected alias overrides it.
        info.name = "Stue".into();
        assert_eq!(device_display_name(id, &info), "Stue");
    }
}
