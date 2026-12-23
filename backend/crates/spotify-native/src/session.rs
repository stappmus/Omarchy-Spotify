//! Unified single-AP, single-dealer `NativeSession` shared across browsing,
//! remote Connect observation, and local audio playback.

use crate::ap::{
    ApConnection, AudioKey, Credentials, KEYMASTER_CLIENT_ID, ResolvedEndpoints, resolve_endpoints,
};
use crate::dealer::DealerClient;
use crate::error::{Error, Result};
use crate::id::{FileId, SpotifyId};
use crate::proto::connect;
use crate::spclient::{SpClient, build_http_client};
use crate::tokens::TokenManager;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;

pub struct NativeSession {
    device_id: String,
    endpoints: ResolvedEndpoints,
    ap: Arc<ApConnection>,
    tokens: Arc<TokenManager>,
    spclient: Arc<SpClient>,
    connection_id: Arc<Mutex<String>>,
    dealer_live: Mutex<Option<Arc<DealerClient>>>,
    dealer_init: AsyncMutex<()>,
    put_state_lock: AsyncMutex<()>,
    local_player_owner: AtomicU64,
    local_player_seq: AtomicU64,
    shutting_down: AtomicBool,
}

impl Drop for NativeSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl NativeSession {
    /// Connects to a Spotify Access Point, authenticates, verifies Premium
    /// entitlement in-process (never calling `process::exit`), and returns a
    /// unified session holding reusable credentials.
    pub async fn connect(credentials: &Credentials, device_id: String) -> Result<Arc<Self>> {
        let http = build_http_client();
        let endpoints = resolve_endpoints(&http).await;
        let ap =
            ApConnection::connect_and_authenticate(&endpoints, credentials, &device_id).await?;

        match ap.user_attribute("type").as_deref() {
            Some("premium") => {}
            Some(_) => {
                ap.shutdown();
                return Err(Error::premium_required(
                    "Spotify Premium is required for Omarchy Spotify.",
                ));
            }
            None => {
                ap.shutdown();
                return Err(Error::failed_precondition(
                    "entitlement_unknown: Could not verify Spotify account type yet.",
                ));
            }
        }

        let reusable = ap.reusable_credentials();
        let tokens = Arc::new(TokenManager::new(
            http.clone(),
            device_id.clone(),
            ap.username().to_string(),
            reusable.auth_data.clone(),
        ));
        let connection_id = Arc::new(Mutex::new(String::new()));
        let spclient = Arc::new(SpClient::new(
            http,
            Arc::clone(&ap),
            Arc::clone(&tokens),
            device_id.clone(),
            Arc::clone(&connection_id),
            &endpoints,
        ));

        Ok(Arc::new(Self {
            device_id,
            endpoints,
            ap,
            tokens,
            spclient,
            connection_id,
            dealer_live: Mutex::new(None),
            dealer_init: AsyncMutex::new(()),
            put_state_lock: AsyncMutex::new(()),
            local_player_owner: AtomicU64::new(0),
            local_player_seq: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
        }))
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn username(&self) -> &str {
        self.ap.username()
    }

    pub fn country(&self) -> String {
        self.ap.country()
    }

    pub fn reusable_credentials(&self) -> &Credentials {
        self.ap.reusable_credentials()
    }

    pub fn spclient(&self) -> &Arc<SpClient> {
        &self.spclient
    }

    pub fn tokens(&self) -> &Arc<TokenManager> {
        &self.tokens
    }

    pub fn ap(&self) -> &Arc<ApConnection> {
        &self.ap
    }

    pub fn connection_id(&self) -> String {
        self.connection_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn dealer(&self) -> Result<Arc<DealerClient>> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(Error::unavailable("Spotify session is shutting down"));
        }
        let _init_guard = self.dealer_init.lock().await;
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(Error::unavailable("Spotify session is shutting down"));
        }
        if let Some(existing) = self
            .dealer_live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            && !existing.is_closed()
        {
            return Ok(Arc::clone(existing));
        }
        let fresh = DealerClient::start(
            Arc::clone(&self.tokens),
            Arc::clone(&self.connection_id),
            &self.endpoints,
        )
        .await?;
        if self.shutting_down.load(Ordering::SeqCst) {
            fresh.shutdown();
            return Err(Error::unavailable("Spotify session is shutting down"));
        }
        *self.dealer_live.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&fresh));
        Ok(fresh)
    }

    pub async fn request_audio_key(
        &self,
        track_id: SpotifyId,
        file_id: FileId,
    ) -> Result<AudioKey> {
        self.ap.request_audio_key(track_id, file_id).await
    }

    pub fn is_valid(&self) -> bool {
        if self.ap.is_closed() {
            return false;
        }
        if let Some(d) = self
            .dealer_live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            && d.is_closed()
        {
            return false;
        }
        true
    }

    pub fn ap_closed_receiver(&self) -> tokio::sync::watch::Receiver<bool> {
        self.ap.closed_receiver()
    }

    /// Allocates and installs a monotonically increasing owner generation for
    /// the local Connect receiver so old actors cannot clobber newer ones.
    pub fn acquire_local_player(&self) -> u64 {
        let owner = self.local_player_seq.fetch_add(1, Ordering::SeqCst);
        self.local_player_owner.store(owner, Ordering::SeqCst);
        owner
    }

    /// Releases local player ownership only if `owner` is still the current owner.
    pub fn release_local_player(&self, owner: u64) -> bool {
        self.local_player_owner
            .compare_exchange(owner, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn is_local_player_active(&self) -> bool {
        self.local_player_owner.load(Ordering::SeqCst) != 0
    }

    /// Serializes a local-player `PutState` call against observer registrations
    /// and skips sending if `owner` has already been superseded.
    pub async fn put_player_state(
        &self,
        owner: u64,
        req: &connect::PutStateRequest,
    ) -> Result<Option<connect::Cluster>> {
        let _guard = self.put_state_lock.lock().await;
        if self.local_player_owner.load(Ordering::SeqCst) != owner {
            return Ok(None);
        }
        let cluster = self.spclient.put_connect_state(req).await?;
        if let Some(dealer) = self
            .dealer_live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
        {
            dealer.publish_cluster(cluster.clone());
        }
        Ok(Some(cluster))
    }

    /// Serializes a local-player inactive `PutState` call, skipping if a newer
    /// local player actor has already taken ownership.
    pub async fn put_player_inactive(&self, owner: u64, only_if_active: bool) -> Result<()> {
        let _guard = self.put_state_lock.lock().await;
        let current = self.local_player_owner.load(Ordering::SeqCst);
        if current != owner && current != 0 {
            return Ok(());
        }
        self.spclient.put_connect_inactive(only_if_active).await
    }

    /// Atomically checks that no local player owns the shared `device_id` under
    /// `put_state_lock` and registers the hidden `DEVICE_OBSERVER` state.
    pub async fn register_connect_observer_if_idle(&self) -> Result<Option<connect::Cluster>> {
        let _guard = self.put_state_lock.lock().await;
        if self.is_local_player_active() {
            return Ok(None);
        }
        let request = connect::PutStateRequest {
            member_type: connect::MEMBER_CONNECT_STATE,
            put_state_reason: connect::REASON_NEW_DEVICE,
            client_side_timestamp: chrono::Utc::now().timestamp_millis() as u64,
            device: Some(connect::Device {
                device_info: Some(connect::DeviceInfo {
                    device_id: self.device_id.clone(),
                    name: "Omarchy Spotify Observer".into(),
                    client_id: KEYMASTER_CLIENT_ID.into(),
                    device_type: connect::DEVICE_OBSERVER,
                    capabilities: Some(connect::Capabilities {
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
                player_state: None,
            }),
            ..Default::default()
        };
        self.spclient.put_connect_state(&request).await.map(Some)
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        if let Some(dealer) = self
            .dealer_live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            dealer.shutdown();
        }
        self.ap.shutdown();
    }
}
