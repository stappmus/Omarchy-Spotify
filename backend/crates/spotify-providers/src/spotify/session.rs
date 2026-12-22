//! Account-scoped Spotify session, isolated auth-probe child for Premium
//! verification (protecting the main daemon from librespot's `exit(1)` on
//! non-Premium accounts), bounded per-account caches, and push-driven Connect
//! dealer observer. Dropping a session discards 100% of its caches.

use super::transport::{NativeApi, retry_read};
use crate::vault::{CredentialVault, StoredCredentials};
use anyhow::{Context, Result, anyhow};
use futures::StreamExt;
use librespot_core::{
    SpotifyUri, authentication::Credentials, cache::Cache, config::SessionConfig,
    dealer::protocol::Message as DealerMessage, session::Session,
};
use librespot_metadata::{Album, Artist, Episode, Metadata, Show, Track};
use librespot_protocol::{
    authentication::AuthenticationType,
    connect::{
        Capabilities, Cluster, ClusterUpdate, Device as ProtoDevice, DeviceInfo, MemberType,
        PutStateReason, PutStateRequest,
    },
    devices::DeviceType,
    extended_metadata::{BatchedEntityRequest, EntityRequest, ExtensionQuery},
    extension_kind::ExtensionKind,
    playlist4_external::SelectedListContent,
};
use protobuf::{EnumOrUnknown, Message as _, MessageField};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::playback::{
    ConnectClusterObservation, ConnectDeviceObservation, connect_volume_to_percent,
};
use spotify_core::protocol::RepeatMode;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, OnceCell, broadcast, watch};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(35);
const PROBE_TIMEOUT: Duration = Duration::from_secs(40);
const PRODUCT_INFO_WAIT: Duration = Duration::from_secs(4);
const CONNECTION_ID_TIMEOUT: Duration = Duration::from_secs(10);
const METADATA_BATCH_SIZE: usize = 100;
const METADATA_CACHE_CAP: usize = 1500;
const MAX_PROBE_STDIO: u64 = 256 * 1024;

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

#[derive(Serialize, Deserialize)]
struct AuthProbeRequest {
    username: Option<String>,
    auth_type: i32,
    auth_data: Vec<u8>,
    capture_reusable: bool,
    staging_dir: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum AuthProbeResponse {
    Premium { stored: Option<StoredCredentials> },
    NotPremium,
    EntitlementUnknown,
    Offline { message: String },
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

/// Runs inside `/proc/self/exe auth-probe`. Connects to Spotify with the
/// supplied credentials in an isolated child process so that librespot's
/// `Session::check_catalogue` `process::exit(1)` on Free accounts can never
/// kill the main daemon.
pub async fn run_auth_probe() -> Result<()> {
    let mut line = String::new();
    let mut reader = BufReader::new(tokio::io::stdin());
    reader.read_line(&mut line).await?;
    let req: AuthProbeRequest =
        serde_json::from_str(line.trim()).context("invalid auth-probe request")?;

    let auth_type = <AuthenticationType as protobuf::Enum>::from_i32(req.auth_type)
        .context("unknown credential auth_type")?;
    let credentials = Credentials {
        username: req.username,
        auth_type,
        auth_data: req.auth_data,
    };

    let cache = if req.capture_reusable {
        let dir = PathBuf::from(
            req.staging_dir
                .context("staging_dir required for reusable credential capture")?,
        );
        Cache::new(Some(dir), None, None, None)?
    } else {
        Cache::new(None::<PathBuf>, None, None, None)?
    };

    let session = Session::new(SessionConfig::default(), Some(cache.clone()));
    let response = match tokio::time::timeout(
        CONNECT_TIMEOUT,
        session.connect(credentials, req.capture_reusable),
    )
    .await
    {
        Err(_) => AuthProbeResponse::Offline {
            message: "Timed out connecting to Spotify.".into(),
        },
        Ok(Err(err)) => AuthProbeResponse::Offline {
            message: format!("Could not connect to Spotify: {err}"),
        },
        Ok(Ok(())) => {
            let started = Instant::now();
            while session.get_user_attribute("type").is_none()
                && started.elapsed() < PRODUCT_INFO_WAIT
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            match session.get_user_attribute("type").as_deref() {
                Some("premium") => {
                    let stored = if req.capture_reusable {
                        match cache
                            .credentials()
                            .and_then(|c| StoredCredentials::from_librespot(&c).ok())
                        {
                            Some(s) => Some(s),
                            None => {
                                session.shutdown();
                                let resp = AuthProbeResponse::Offline {
                                    message: "Spotify did not return reusable credentials".into(),
                                };
                                write_probe_response(&resp).await?;
                                return Ok(());
                            }
                        }
                    } else {
                        None
                    };
                    AuthProbeResponse::Premium { stored }
                }
                Some(_) => AuthProbeResponse::NotPremium,
                None => AuthProbeResponse::EntitlementUnknown,
            }
        }
    };
    session.shutdown();
    write_probe_response(&response).await
}

async fn write_probe_response(resp: &AuthProbeResponse) -> Result<()> {
    let mut bytes = serde_json::to_vec(resp)?;
    bytes.push(b'\n');
    let mut stdout = tokio::io::stdout();
    stdout.write_all(&bytes).await?;
    stdout.flush().await?;
    Ok(())
}

async fn probe_credentials_isolated(
    req: &AuthProbeRequest,
) -> Result<Option<StoredCredentials>, SessionConnectError> {
    let mut child = Command::new(self_exe_path())
        .arg("auth-probe")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            SessionConnectError::Offline(format!("Failed to launch auth verification helper: {e}"))
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        let mut bytes =
            serde_json::to_vec(req).map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        bytes.push(b'\n');
        stdin
            .write_all(&bytes)
            .await
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        stdin
            .shutdown()
            .await
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
    }

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| SessionConnectError::Offline("auth probe stdout missing".into()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| SessionConnectError::Offline("auth probe stderr missing".into()))?;

    let outcome = tokio::time::timeout(PROBE_TIMEOUT, async move {
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let mut out_reader = stdout_pipe.take(MAX_PROBE_STDIO);
        let mut err_reader = stderr_pipe.take(MAX_PROBE_STDIO);
        let (out_res, err_res, status_res) = tokio::join!(
            out_reader.read_to_end(&mut out_buf),
            err_reader.read_to_end(&mut err_buf),
            child.wait()
        );
        out_res?;
        err_res?;
        let status = status_res?;
        Ok::<(Vec<u8>, Vec<u8>, std::process::ExitStatus), std::io::Error>((
            out_buf, err_buf, status,
        ))
    })
    .await;

    let (stdout, stderr, status) = match outcome {
        Ok(Ok(tuple)) => tuple,
        Ok(Err(err)) => {
            return Err(SessionConnectError::Offline(format!(
                "Auth verification I/O failed: {err}"
            )));
        }
        Err(_) => {
            return Err(SessionConnectError::Offline(
                "Timed out verifying Spotify account.".into(),
            ));
        }
    };

    if let Ok(parsed) = serde_json::from_slice::<AuthProbeResponse>(&stdout) {
        return match parsed {
            AuthProbeResponse::Premium { stored } => Ok(stored),
            AuthProbeResponse::NotPremium => Err(SessionConnectError::NotPremium),
            AuthProbeResponse::EntitlementUnknown => Err(SessionConnectError::EntitlementUnknown),
            AuthProbeResponse::Offline { message } => Err(SessionConnectError::Offline(message)),
        };
    }

    // librespot calls `error!("librespot does not support {account_type:?} accounts."); exit(1);`
    // on non-Premium accounts before setting user attributes.
    let stderr_text = String::from_utf8_lossy(&stderr);
    if status.code() == Some(1) && stderr_text.contains("librespot does not support") {
        return Err(SessionConnectError::NotPremium);
    }

    Err(SessionConnectError::Offline(
        "Spotify account verification ended unexpectedly.".into(),
    ))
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
    pub async fn start(session: &Session) -> Result<Arc<Self>> {
        let mut connection_ids =
            session
                .dealer()
                .listen_for("hm://pusher/v1/connections/", |message| {
                    Ok(message
                        .headers
                        .get("Spotify-Connection-Id")
                        .cloned()
                        .unwrap_or_default())
                })?;
        let mut dealer_updates = session.dealer().listen_for(
            "hm://connect-state/v1/cluster",
            DealerMessage::from_raw::<ClusterUpdate>,
        )?;
        session.dealer().start().await?;
        let connection_id = tokio::time::timeout(CONNECTION_ID_TIMEOUT, connection_ids.next())
            .await
            .map_err(|_| anyhow!("no dealer connection id"))?
            .ok_or_else(|| anyhow!("dealer closed"))??;
        session.set_connection_id(&connection_id);
        let initial = register_observer(session).await?;
        let (updates_tx, _) = broadcast::channel(64);
        let (closed_tx, closed_rx) = watch::channel(false);
        let observer = Arc::new(Self {
            cluster: StdMutex::new(initial),
            updates: updates_tx,
            closed: closed_rx,
        });

        let weak = Arc::downgrade(&observer);
        let session_bg = session.clone();
        tokio::spawn(async move {
            loop {
                let next_cluster = tokio::select! {
                    id = connection_ids.next() => match id {
                        Some(Ok(id)) => {
                            session_bg.set_connection_id(&id);
                            match register_observer(&session_bg).await {
                                Ok(cluster) => Some(cluster),
                                Err(err) => {
                                    log::warn!("Connect observer re-registration failed: {err}");
                                    break;
                                }
                            }
                        }
                        Some(Err(_)) => None,
                        None => break,
                    },
                    upd = dealer_updates.next() => match upd {
                        Some(Ok(mut update)) => update.cluster.take(),
                        Some(Err(_)) => None,
                        None => break,
                    },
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

async fn register_observer(session: &Session) -> Result<Cluster> {
    let request = PutStateRequest {
        member_type: EnumOrUnknown::new(MemberType::CONNECT_STATE),
        put_state_reason: EnumOrUnknown::new(PutStateReason::NEW_DEVICE),
        client_side_timestamp: chrono::Utc::now().timestamp_millis() as u64,
        device: MessageField::some(ProtoDevice {
            device_info: MessageField::some(DeviceInfo {
                device_id: session.device_id().to_string(),
                name: "Omarchy Spotify Observer".into(),
                client_id: session.client_id(),
                device_type: EnumOrUnknown::new(DeviceType::OBSERVER),
                capabilities: MessageField::some(Capabilities {
                    can_be_player: false,
                    hidden: true,
                    is_observable: true,
                    supports_command_request: true,
                    supports_transfer_command: true,
                    supports_gzip_pushes: true,
                    command_acks: true,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let bytes = session
        .spclient()
        .put_connect_state_request(&request)
        .await?;
    Ok(Cluster::parse_from_bytes(&bytes)?)
}

pub struct SpotifySession {
    session: Session,
    pub caches: AccountCaches,
    observer: OnceCell<Arc<ConnectObserver>>,
    pub display_name: String,
    pub avatar_url: String,
}

impl SpotifySession {
    /// Verifies Premium in an isolated child process first, then connects the
    /// main daemon session using stored credentials (no credential write path).
    pub async fn connect_stored(
        stored: &StoredCredentials,
    ) -> Result<Arc<Self>, SessionConnectError> {
        let probe_req = AuthProbeRequest {
            username: Some(stored.username.clone()),
            auth_type: stored.auth_type,
            auth_data: stored.auth_data.clone(),
            capture_reusable: false,
            staging_dir: None,
        };
        probe_credentials_isolated(&probe_req).await?;

        let credentials = stored
            .to_librespot()
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        let cache = Cache::new(None::<PathBuf>, None, None, None)
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        Self::connect_inner(credentials, cache, false).await
    }

    /// Connects fresh pairing credentials inside the isolated `auth-probe`
    /// child to verify Premium and capture reusable credentials without risking
    /// a daemon crash on Free accounts, then opens the live main-daemon session.
    ///
    /// Owns the `StagingGuard` in the parent process so even forced termination
    /// of the child never leaves credential staging files behind (H17).
    pub async fn connect_fresh(
        credentials: Credentials,
        vault: &CredentialVault,
    ) -> Result<(Arc<Self>, StoredCredentials), SessionConnectError> {
        let staging_guard = vault
            .create_staging_dir()
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        let probe_req = AuthProbeRequest {
            username: credentials.username.clone(),
            auth_type: protobuf::Enum::value(&credentials.auth_type),
            auth_data: credentials.auth_data.clone(),
            capture_reusable: true,
            staging_dir: Some(staging_guard.path().to_string_lossy().into_owned()),
        };
        let stored = probe_credentials_isolated(&probe_req)
            .await?
            .ok_or_else(|| {
                SessionConnectError::Offline("Spotify did not return reusable credentials".into())
            })?;
        drop(staging_guard);

        let reusable = stored
            .to_librespot()
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        let cache = Cache::new(None::<PathBuf>, None, None, None)
            .map_err(|e| SessionConnectError::Offline(e.to_string()))?;
        let session = Self::connect_inner(reusable, cache, false).await?;
        Ok((session, stored))
    }

    async fn connect_inner(
        credentials: Credentials,
        cache: Cache,
        cache_creds: bool,
    ) -> Result<Arc<Self>, SessionConnectError> {
        let session = Session::new(SessionConfig::default(), Some(cache));
        tokio::time::timeout(CONNECT_TIMEOUT, session.connect(credentials, cache_creds))
            .await
            .map_err(|_| SessionConnectError::Offline("Timed out connecting to Spotify.".into()))?
            .map_err(|e| {
                SessionConnectError::Offline(format!("Could not connect to Spotify: {e}"))
            })?;

        let started = Instant::now();
        while session.get_user_attribute("type").is_none() && started.elapsed() < PRODUCT_INFO_WAIT
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        match session.get_user_attribute("type").as_deref() {
            Some("premium") => {}
            Some(_) => {
                session.shutdown();
                return Err(SessionConnectError::NotPremium);
            }
            None => {
                session.shutdown();
                return Err(SessionConnectError::EntitlementUnknown);
            }
        }

        let username = session.username();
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
            observer: OnceCell::new(),
            display_name,
            avatar_url,
        }))
    }

    pub fn api(&self) -> NativeApi {
        NativeApi::new(&self.session)
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn username(&self) -> String {
        self.session.username()
    }

    pub fn country(&self) -> String {
        self.session.country()
    }

    pub fn is_valid(&self) -> bool {
        !self.session.is_invalid()
    }

    pub fn shutdown(&self) {
        let session = self.session.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                session.dealer().close().await;
                session.shutdown();
            });
        } else {
            self.session.shutdown();
        }
    }

    pub async fn shutdown_async(&self) {
        self.session.dealer().close().await;
        self.session.shutdown();
    }

    pub async fn streaming_token(&self) -> Result<String> {
        let token = self.session.login5().auth_token().await?;
        Ok(token.access_token)
    }

    pub async fn observer(&self) -> Result<Arc<ConnectObserver>> {
        self.observer
            .get_or_try_init(|| ConnectObserver::start(&self.session))
            .await
            .cloned()
    }

    pub async fn get_tracks(&self, uris: &[String]) -> Result<Vec<Option<Arc<Track>>>> {
        fetch_metadata(self, &self.caches.tracks, ExtensionKind::TRACK_V4, uris).await
    }

    pub async fn get_albums(&self, uris: &[String]) -> Result<Vec<Option<Arc<Album>>>> {
        fetch_metadata(self, &self.caches.albums, ExtensionKind::ALBUM_V4, uris).await
    }

    pub async fn get_artists(&self, uris: &[String]) -> Result<Vec<Option<Arc<Artist>>>> {
        fetch_metadata(self, &self.caches.artists, ExtensionKind::ARTIST_V4, uris).await
    }

    pub async fn get_episodes(&self, uris: &[String]) -> Result<Vec<Option<Arc<Episode>>>> {
        fetch_metadata(self, &self.caches.episodes, ExtensionKind::EPISODE_V4, uris).await
    }

    pub async fn get_shows(&self, uris: &[String]) -> Result<Vec<Option<Arc<Show>>>> {
        fetch_metadata(self, &self.caches.shows, ExtensionKind::SHOW_V4, uris).await
    }

    /// Converts a protobuf `Cluster` into a domain `ConnectClusterObservation`,
    /// enriching the active track via the metadata cache.
    pub async fn cluster_to_observation(&self, cluster: &Cluster) -> ConnectClusterObservation {
        let own_id = self.session.device_id().to_string();
        let devices: Vec<ConnectDeviceObservation> = cluster
            .device
            .iter()
            .filter(|(id, info)| {
                id.as_str() != own_id && !info.capabilities.as_ref().is_some_and(|c| c.hidden)
            })
            .map(|(id, info)| ConnectDeviceObservation {
                id: id.clone(),
                name: info.name.clone(),
                device_type: map_device_type(info.device_type.enum_value_or(DeviceType::UNKNOWN))
                    .to_string(),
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

        let state = &cluster.player_state;
        let track_uri = state.track.uri.as_str();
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

        let repeat = if state.options.repeating_track {
            RepeatMode::Track
        } else if state.options.repeating_context {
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
            occurrence_id: format!("connect:{}:{}", state.session_id, state.track.uid),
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
            shuffle: state.options.shuffling_context,
            repeat,
        }
    }
}

async fn fetch_metadata<T: Metadata + Send + Sync>(
    session: &SpotifySession,
    cache_mutex: &StdMutex<HashMap<String, Arc<T>>>,
    ext: ExtensionKind,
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
                        extension_kind: EnumOrUnknown::new(ext),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let spclient = session.api();
        let response = retry_read(|| spclient.get_extended_metadata(request.clone())).await?;
        let mut fetched = Vec::new();
        for array in response.extended_metadata {
            for data in array.extension_data {
                let Some(any) = data.extension_data.as_ref() else {
                    continue;
                };
                let Ok(uri) = SpotifyUri::from_uri(&data.entity_uri) else {
                    continue;
                };
                let Ok(message) = T::Message::parse_from_bytes(&any.value) else {
                    continue;
                };
                if let Ok(item) = T::parse(&message, &uri) {
                    fetched.push((data.entity_uri.clone(), Arc::new(item)));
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

fn map_device_type(device_type: DeviceType) -> &'static str {
    match device_type {
        DeviceType::COMPUTER | DeviceType::CHROMEBOOK => "Computer",
        DeviceType::TABLET => "Tablet",
        DeviceType::SMARTPHONE => "Smartphone",
        DeviceType::SPEAKER | DeviceType::HOME_THING => "Speaker",
        DeviceType::TV => "TV",
        DeviceType::AVR => "AVR",
        DeviceType::STB => "STB",
        DeviceType::AUDIO_DONGLE => "AudioDongle",
        DeviceType::GAME_CONSOLE => "GameConsole",
        DeviceType::CAST_VIDEO => "CastVideo",
        DeviceType::CAST_AUDIO => "CastAudio",
        DeviceType::AUTOMOBILE | DeviceType::CAR_THING => "Automobile",
        DeviceType::SMARTWATCH => "Smartwatch",
        _ => "Unknown",
    }
}
