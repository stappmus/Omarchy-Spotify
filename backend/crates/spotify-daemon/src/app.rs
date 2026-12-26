//! Live authoritative `AppController` coordinating `spotify-core`,
//! `spotify-providers` (native Spotify, isolated audio worker, credential vault,
//! LAN/Sonos, MPRIS), demand-driven idle suspension, and Protocol v2 RPC.

use crate::ipc::{DisconnectFuture, EventBus, Handler, RpcFuture};
use serde_json::json;
use spotify_core::artwork::{validate_spotify_id, validate_spotify_uri};
use spotify_core::collections::MAX_CUSTOM_PLAYBACK_URIS;
use spotify_core::error::{ApiError, ErrorCode};
use spotify_core::lifecycle::{DaemonDemands, ReconnectBudget, SleepTimer};
use spotify_core::playback::{
    LocalPlaybackObservation, PlaybackAction, PlaybackCoordinator, SonosPlayMode,
    connect_volume_to_percent, percent_to_connect_volume,
};
use spotify_core::protocol::*;
use spotify_core::worker_protocol::WorkerEvent;
use spotify_providers::audio_engine::{WorkerAudioEngine, WorkerPayload, WorkerStartConfig};
use spotify_providers::lan::{HelperLanController, LanControlCommand};
use spotify_providers::mpris::MprisAction;
use spotify_providers::spotify::catalog;
use spotify_providers::spotify::device_login::PendingLogin;
use spotify_providers::spotify::library;
use spotify_providers::spotify::playlists;
use spotify_providers::spotify::search;
use spotify_providers::spotify::session::{SessionConnectError, SpotifySession};
use spotify_providers::vault::{CredentialVault, PersistedConfig, StoredCredentials};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::AbortHandle;

const RECONNECT_LIMIT: usize = 5;
const RECONNECT_WINDOW_MS: i64 = 10 * 60 * 1000;
const WORKER_STABLE_RESET_SECS: u64 = 30;

/// RAII guard tracking active mutating RPCs so idle daemon suspension never
/// interrupts an in-flight write, transfer, or playback command.
struct MutationGuard {
    counter: Arc<AtomicUsize>,
}

impl MutationGuard {
    fn acquire(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self {
            counter: Arc::clone(counter),
        }
    }
}

impl Drop for MutationGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

struct InnerState {
    system: SystemState,
    auth: AuthState,
    auth_epoch: u64,
    account_session: Option<Arc<SpotifySession>>,
    stored_credentials: Option<StoredCredentials>,
    observer_task: Option<AbortHandle>,
    login_task: Option<AbortHandle>,
    coordinator: PlaybackCoordinator,
    active_worker_gen: u64,
    worker_ready_since: Option<Instant>,
    last_recorded_playing_occurrence: String,
    queue: QueueState,
    sidebar_playlists: Vec<MediaItem>,
    sleep_timer: SleepTimer,
    reconnect_budget: ReconnectBudget,
    client_demands: HashMap<u64, SetDemandParams>,
    idle_since: Option<Instant>,
    receiver_idle_since: Option<Instant>,
}

pub struct AppController {
    vault: CredentialVault,
    worker: WorkerAudioEngine,
    lan: HelperLanController,
    bus: EventBus,
    mpris_state_tx: watch::Sender<PlaybackState>,
    shutdown_tx: watch::Sender<bool>,
    pending_mutations: Arc<AtomicUsize>,
    auth_op_lock: Arc<Mutex<()>>,
    connect_volume_lock: Arc<Mutex<()>>,
    inner: Arc<Mutex<InnerState>>,
    self_weak: std::sync::OnceLock<std::sync::Weak<Self>>,
}

impl AppController {
    pub fn new(
        vault: CredentialVault,
        lan: HelperLanController,
        bus: EventBus,
        shutdown_tx: watch::Sender<bool>,
    ) -> anyhow::Result<(
        Arc<Self>,
        watch::Receiver<PlaybackState>,
        mpsc::Sender<MprisAction>,
    )> {
        let config = vault.load_config();
        let device_id = vault.load_or_create_device_id()?;
        let resume_preview = vault.load_resume();
        let has_creds = vault.inspect_has_credentials();

        let system = SystemState {
            protocol_version: PROTOCOL_VERSION,
            backend_version: env!("CARGO_PKG_VERSION").to_string(),
            mock_mode: false,
            observation_mode: config.observation_mode,
            idle_shutdown_minutes: config.idle_shutdown_minutes,
            device_name: config.device_name.clone(),
            bitrate_kbps: config.bitrate_kbps,
            capabilities: SystemCapabilities {
                listening_history: false,
                top_rankings: false,
                related_artists: false,
                audiobooks: false,
                lan_discovery: lan.is_available(),
                sonos_control: lan.is_available(),
            },
        };

        let mut coordinator =
            PlaybackCoordinator::new(device_id, config.device_name.clone(), config.bitrate_kbps);
        coordinator.resume_preview = resume_preview.clone();
        let initial_playback = coordinator.snapshot();
        let (mpris_state_tx, mpris_state_rx) = watch::channel(initial_playback);

        let auth = if has_creds {
            AuthState {
                status: AuthStatus::Restoring,
                credential_store: "file".into(),
                ..Default::default()
            }
        } else {
            AuthState::signed_out(0)
        };

        let worker = WorkerAudioEngine::new();
        let inner = Arc::new(Mutex::new(InnerState {
            system,
            auth,
            auth_epoch: 0,
            account_session: None,
            stored_credentials: None,
            observer_task: None,
            login_task: None,
            coordinator,
            active_worker_gen: 0,
            worker_ready_since: None,
            last_recorded_playing_occurrence: String::new(),
            queue: QueueState::default(),
            sidebar_playlists: Vec::new(),
            sleep_timer: SleepTimer::default(),
            reconnect_budget: ReconnectBudget::new(RECONNECT_LIMIT, RECONNECT_WINDOW_MS),
            client_demands: HashMap::new(),
            idle_since: None,
            receiver_idle_since: None,
        }));

        let controller = Arc::new(Self {
            vault,
            worker,
            lan,
            bus,
            mpris_state_tx,
            shutdown_tx,
            pending_mutations: Arc::new(AtomicUsize::new(0)),
            auth_op_lock: Arc::new(Mutex::new(())),
            connect_volume_lock: Arc::new(Mutex::new(())),
            inner,
            self_weak: std::sync::OnceLock::new(),
        });
        let _ = controller.self_weak.set(Arc::downgrade(&controller));

        let _ = controller.write_bootstrap_sync(has_creds, &config, "", resume_preview);

        // Background worker event pump.
        let ctrl_worker = Arc::clone(&controller);
        tokio::spawn(async move {
            ctrl_worker.run_worker_event_loop().await;
        });

        // Background lifecycle, sleep timer, and volume-coalescer tick loop.
        let ctrl_tick = Arc::clone(&controller);
        tokio::spawn(async move {
            ctrl_tick.run_housekeeping_loop().await;
        });

        // Background MPRIS action consumer.
        let (mpris_tx, mut mpris_rx) = mpsc::channel::<MprisAction>(32);
        let ctrl_mpris = Arc::clone(&controller);
        tokio::spawn(async move {
            while let Some(action) = mpris_rx.recv().await {
                ctrl_mpris.handle_mpris_action(action).await;
            }
        });

        // Auto-restore saved credentials if present.
        if has_creds {
            let ctrl_restore = Arc::clone(&controller);
            tokio::spawn(async move {
                let _ = ctrl_restore.restore_session().await;
            });
        }

        Ok((controller, mpris_state_rx, mpris_tx))
    }

    fn write_bootstrap_sync(
        &self,
        has_credentials: bool,
        config: &PersistedConfig,
        display_name: &str,
        resume_preview: Option<ResumePreview>,
    ) -> anyhow::Result<()> {
        self.vault.write_bootstrap(&BootstrapHint {
            schema_version: 1,
            protocol_version: PROTOCOL_VERSION,
            has_credentials,
            credential_store: "file".into(),
            observation_mode: config.observation_mode,
            last_account_display_name: display_name.to_string(),
            resume_preview,
        })
    }

    fn publish_playback(&self, st: &InnerState) {
        let snap = st.coordinator.snapshot();
        let _ = self.mpris_state_tx.send(snap.clone());
        self.bus
            .emit("playback.changed", serde_json::to_value(&snap).unwrap());
    }

    fn publish_devices(&self, st: &InnerState) {
        let devices = st.coordinator.devices();
        self.bus
            .emit("devices.changed", json!({ "devices": devices }));
    }

    async fn snapshot(&self) -> FullSnapshot {
        let st = self.inner.lock().await;
        let now_ms = chrono::Utc::now().timestamp_millis();
        FullSnapshot {
            system: st.system.clone(),
            auth: st.auth.clone(),
            receiver: st.coordinator.receiver.clone(),
            playback: st.coordinator.snapshot(),
            devices: st.coordinator.devices(),
            queue: st.queue.clone(),
            sleep: st.sleep_timer.state(now_ms),
            sidebar_playlists: st.sidebar_playlists.clone(),
        }
    }

    /// Central `account_gen` check for every account-scoped method (H1).
    async fn check_account_gen(&self, expected_gen: Option<u64>) -> Result<u64, ApiError> {
        let st = self.inner.lock().await;
        if let Some(gen_id) = expected_gen
            && gen_id != st.auth.account_gen
        {
            return Err(ApiError::new(
                ErrorCode::StaleAccount,
                "Account changed; discarding stale request.",
            ));
        }
        Ok(st.auth.account_gen)
    }

    async fn require_session(
        &self,
        expected_gen: Option<u64>,
    ) -> Result<(Arc<SpotifySession>, u64), ApiError> {
        let needs_reconnect = {
            let st = self.inner.lock().await;
            if let Some(gen_id) = expected_gen
                && gen_id != st.auth.account_gen
            {
                return Err(ApiError::new(
                    ErrorCode::StaleAccount,
                    "Account changed; discarding stale request.",
                ));
            }
            match st.account_session.as_ref() {
                Some(sess) if sess.is_valid() => {
                    return Ok((Arc::clone(sess), st.auth.account_gen));
                }
                Some(_)
                    if st.auth.status == AuthStatus::Connected
                        && st.stored_credentials.is_some() =>
                {
                    Some(st.auth.account_gen)
                }
                _ => None,
            }
        };

        if let Some(account_gen) = needs_reconnect {
            let sess = self.reconnect_dead_session(account_gen).await?;
            return Ok((sess, account_gen));
        }

        Err(ApiError::new(
            ErrorCode::Unauthenticated,
            "Log in to Spotify first.",
        ))
    }

    /// Transparently re-establishes an expired/closed Spotify AP session using
    /// saved credentials while preserving the current `account_gen`, so sleep,
    /// idle AP closes, or brief Wi-Fi drops never trigger spurious "Log in to
    /// Spotify first." errors.
    async fn reconnect_dead_session(
        &self,
        account_gen: u64,
    ) -> Result<Arc<SpotifySession>, ApiError> {
        let _auth_lock = self.auth_op_lock.lock().await;
        let (stored, device_id, epoch) = {
            let st = self.inner.lock().await;
            if st.auth.account_gen != account_gen {
                return Err(ApiError::new(
                    ErrorCode::StaleAccount,
                    "Account changed; discarding stale request.",
                ));
            }
            if let Some(sess) = st.account_session.as_ref()
                && sess.is_valid()
            {
                return Ok(Arc::clone(sess));
            }
            let Some(creds) = st.stored_credentials.clone() else {
                return Err(ApiError::new(
                    ErrorCode::Unauthenticated,
                    "Log in to Spotify first.",
                ));
            };
            (
                creds,
                st.coordinator.receiver.device_id.clone(),
                st.auth_epoch,
            )
        };

        log::info!("Spotify AP session closed; reconnecting transparently");
        match SpotifySession::connect_stored(&stored, device_id).await {
            Ok(new_session) => {
                let worker_was_running = self.worker.is_running();
                let old_session = {
                    let mut st = self.inner.lock().await;
                    if st.auth_epoch != epoch || st.auth.account_gen != account_gen {
                        new_session.shutdown();
                        return Err(ApiError::new(
                            ErrorCode::StaleAccount,
                            "Account changed; discarding stale request.",
                        ));
                    }
                    if let Some(prev) = st.observer_task.take() {
                        prev.abort();
                    }
                    let old = st.account_session.replace(Arc::clone(&new_session));
                    st.auth.status = AuthStatus::Connected;
                    st.auth.error_code.clear();
                    st.auth.error_message.clear();
                    st.coordinator.clear_transient_disconnect_error();
                    self.bus.emit(
                        "receiver.changed",
                        serde_json::to_value(&st.coordinator.receiver).unwrap(),
                    );
                    self.publish_devices(&st);
                    self.publish_playback(&st);
                    old
                };
                if let Some(old) = old_session {
                    old.shutdown();
                }
                if worker_was_running {
                    // Stop the old receiver bound to the dead session so the next
                    // playback action starts cleanly on the fresh AP session.
                    self.worker.stop().await;
                }
                if let Some(ctrl) = self.self_weak.get().and_then(|w| w.upgrade()) {
                    let sess_obs = Arc::clone(&new_session);
                    let obs_handle = tokio::spawn(ctrl.run_connect_observer(sess_obs, account_gen))
                        .abort_handle();
                    let mut st = self.inner.lock().await;
                    if st.auth_epoch == epoch && st.auth.account_gen == account_gen {
                        st.observer_task = Some(obs_handle);
                    } else {
                        obs_handle.abort();
                    }
                }
                log::info!("Spotify AP session reconnected transparently");
                Ok(new_session)
            }
            Err(err @ (SessionConnectError::NoLogin | SessionConnectError::NotPremium)) => {
                let api_err = err.to_api_error();
                let _ = self.handle_connect_error(err, false, epoch).await;
                Err(api_err)
            }
            Err(err) => {
                log::warn!(
                    "Transparent Spotify AP reconnect failed: {}",
                    err.to_api_error().message
                );
                Err(err.to_api_error())
            }
        }
    }

    async fn stored_creds_for_gen(&self, expected_gen: u64) -> Result<StoredCredentials, ApiError> {
        let st = self.inner.lock().await;
        if st.auth.account_gen != expected_gen {
            return Err(ApiError::new(
                ErrorCode::StaleAccount,
                "Account changed; discarding stale request.",
            ));
        }
        st.stored_credentials
            .clone()
            .ok_or_else(|| ApiError::new(ErrorCode::Unauthenticated, "Log in to Spotify first."))
    }

    /// Explicitly tears down the isolated audio worker, dealer observer, active
    /// Spotify session, and queued LAN actors before daemon exit (H15).
    pub async fn shutdown(&self) {
        let old_session = {
            let mut st = self.inner.lock().await;
            st.auth_epoch = st.auth_epoch.saturating_add(1);
            if let Some(h) = st.login_task.take() {
                h.abort();
            }
            if let Some(h) = st.observer_task.take() {
                h.abort();
            }
            st.account_session.take()
        };
        if let Some(sess) = old_session {
            sess.shutdown_async().await;
        }
        self.worker.stop().await;
        self.lan.discard_all_queues().await;
    }

    async fn restore_session(self: &Arc<Self>) -> Result<AuthState, ApiError> {
        let _guard = MutationGuard::acquire(&self.pending_mutations);
        let _auth_lock = self.auth_op_lock.lock().await;
        let epoch = {
            let mut st = self.inner.lock().await;
            if let Some(h) = st.login_task.take() {
                h.abort();
            }
            st.auth_epoch = st.auth_epoch.saturating_add(1);
            st.auth_epoch
        };

        let stored = match self.vault.load_or_migrate_credentials() {
            Ok(Some(c)) => c,
            Ok(None) => {
                let mut st = self.inner.lock().await;
                if st.auth_epoch != epoch {
                    return Ok(st.auth.clone());
                }
                st.auth = AuthState::signed_out(st.auth.account_gen);
                let out = st.auth.clone();
                self.bus
                    .emit("auth.changed", serde_json::to_value(&out).unwrap());
                return Ok(out);
            }
            Err(err) => {
                let mut st = self.inner.lock().await;
                if st.auth_epoch != epoch {
                    return Ok(st.auth.clone());
                }
                st.auth.status = AuthStatus::CredentialRejected;
                st.auth.error_code = ErrorCode::Unauthenticated.as_str().into();
                st.auth.error_message = format!("Saved login could not be read: {err}");
                let out = st.auth.clone();
                self.bus
                    .emit("auth.changed", serde_json::to_value(&out).unwrap());
                return Ok(out);
            }
        };

        {
            let mut st = self.inner.lock().await;
            if st.auth_epoch != epoch {
                return Ok(st.auth.clone());
            }
            st.auth.status = AuthStatus::Restoring;
            st.auth.error_code.clear();
            st.auth.error_message.clear();
            self.bus
                .emit("auth.changed", serde_json::to_value(&st.auth).unwrap());
        }

        let device_id = self
            .inner
            .lock()
            .await
            .coordinator
            .receiver
            .device_id
            .clone();
        match SpotifySession::connect_stored(&stored, device_id).await {
            Ok(session) => Ok(self.install_connected_session(session, stored, epoch).await),
            Err(err) => Ok(self.handle_connect_error(err, false, epoch).await),
        }
    }

    async fn handle_connect_error(
        &self,
        err: SessionConnectError,
        clear_on_non_premium: bool,
        expected_epoch: u64,
    ) -> AuthState {
        let api_err = err.to_api_error();
        let should_clear = clear_on_non_premium && matches!(err, SessionConnectError::NotPremium);
        let status = match err {
            SessionConnectError::NoLogin => AuthStatus::SignedOut,
            SessionConnectError::NotPremium => AuthStatus::PremiumRequired,
            SessionConnectError::EntitlementUnknown => AuthStatus::EntitlementUnknown,
            SessionConnectError::Offline(_) => AuthStatus::Offline,
        };
        let mut st = self.inner.lock().await;
        if st.auth_epoch != expected_epoch {
            return st.auth.clone();
        }
        if should_clear {
            let _ = self.vault.clear_credentials();
        }
        st.auth.status = status;
        st.auth.pairing_url.clear();
        st.auth.pairing_code.clear();
        st.auth.error_code = api_err.code.as_str().into();
        st.auth.error_message = api_err.message;
        let out = st.auth.clone();
        self.bus
            .emit("auth.changed", serde_json::to_value(&out).unwrap());
        out
    }

    async fn install_connected_session(
        self: &Arc<Self>,
        session: Arc<SpotifySession>,
        stored: StoredCredentials,
        expected_epoch: u64,
    ) -> AuthState {
        // Stop any previous account's worker and discard pending LAN commands
        // BEFORE installing the new session (C4, H2/H3, H11).
        self.worker.stop().await;
        self.lan.discard_all_queues().await;

        let new_username = session.username();
        let (installed, switched_user, receiver_out, queue_out, sleep_out) = {
            let mut st = self.inner.lock().await;
            if st.auth_epoch != expected_epoch {
                session.shutdown();
                return st.auth.clone();
            }
            let prev_username = st.auth.username.clone();
            let switched_user = !prev_username.is_empty() && prev_username != new_username;
            let had_prior_account =
                st.account_session.is_some() || st.auth.account_gen > 0 || switched_user;

            if let Some(prev) = st.observer_task.take() {
                prev.abort();
            }
            if let Some(old_sess) = st.account_session.take() {
                old_sess.shutdown();
            }

            let now_ms = chrono::Utc::now().timestamp_millis();
            st.active_worker_gen = 0;
            st.worker_ready_since = None;
            st.reconnect_budget.reset();
            if had_prior_account {
                st.last_recorded_playing_occurrence.clear();
                st.sidebar_playlists.clear();
                st.queue = QueueState::default();
                st.sleep_timer.clear();
                st.coordinator.reset_for_account_change();
            }
            st.auth.account_gen = st.auth.account_gen.saturating_add(1);
            st.auth = AuthState {
                status: AuthStatus::Connected,
                account_gen: st.auth.account_gen,
                username: new_username.clone(),
                display_name: session.display_name.clone(),
                country: session.country(),
                avatar_url: session.avatar_url.clone(),
                credential_store: "file".into(),
                pairing_url: String::new(),
                pairing_code: String::new(),
                error_code: String::new(),
                error_message: String::new(),
            };
            st.account_session = Some(Arc::clone(&session));
            st.stored_credentials = Some(stored);
            let cfg = self.vault.load_config();
            let _ = self.write_bootstrap_sync(
                true,
                &cfg,
                &st.auth.display_name,
                st.coordinator.resume_preview.clone(),
            );
            if had_prior_account {
                self.publish_devices(&st);
                self.publish_playback(&st);
            }
            (
                st.auth.clone(),
                switched_user,
                st.coordinator.receiver.clone(),
                st.queue.clone(),
                st.sleep_timer.state(now_ms),
            )
        };

        if switched_user {
            let _ = self.vault.clear_local_history();
        }
        self.bus
            .emit("auth.changed", serde_json::to_value(&installed).unwrap());
        self.bus.emit(
            "receiver.changed",
            serde_json::to_value(&receiver_out).unwrap(),
        );
        self.bus
            .emit("queue.changed", serde_json::to_value(&queue_out).unwrap());
        self.bus
            .emit("sleep.changed", serde_json::to_value(&sleep_out).unwrap());

        // Spawn push-driven Connect dealer observer task for this account scope.
        let ctrl = Arc::clone(self);
        let sess_obs = Arc::clone(&session);
        let account_gen = installed.account_gen;
        let obs_handle = tokio::spawn(async move {
            ctrl.run_connect_observer(sess_obs, account_gen).await;
        })
        .abort_handle();
        {
            let mut st = self.inner.lock().await;
            if st.auth.account_gen == account_gen {
                st.observer_task = Some(obs_handle);
            } else {
                obs_handle.abort();
            }
        }

        // Fetch initial sidebar playlists in the background.
        let ctrl_pl = Arc::clone(self);
        let sess_pl = Arc::clone(&session);
        tokio::spawn(async move {
            if let Ok(list) = playlists::user_playlists(&sess_pl, false).await {
                let mut st = ctrl_pl.inner.lock().await;
                if st.auth.account_gen == account_gen {
                    st.sidebar_playlists = list.clone();
                    ctrl_pl
                        .bus
                        .emit("playlists.changed", json!({ "sidebar_playlists": list }));
                }
            }
        });

        installed
    }

    fn run_connect_observer(
        self: Arc<Self>,
        session: Arc<SpotifySession>,
        account_gen: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            let mut backoff_secs: u64 = 1;
            loop {
                if !session.is_valid() || self.inner.lock().await.auth.account_gen != account_gen {
                    break;
                }
                let observer = match session.observer().await {
                    Ok(obs) => {
                        backoff_secs = 1;
                        obs
                    }
                    Err(err) => {
                        log::warn!(
                            "Connect observer start failed (retrying in {backoff_secs}s): {err}"
                        );
                        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                        backoff_secs = (backoff_secs * 2).min(15);
                        continue;
                    }
                };
                // Subscribe BEFORE reading initial cluster so no push update is lost (H9).
                let (initial, mut rx, mut closed_rx) = observer.subscribe_with_initial();
                let initial_obs = session.cluster_to_observation(&initial).await;
                let initial_sleep = {
                    let mut st = self.inner.lock().await;
                    if st.auth.account_gen != account_gen {
                        return;
                    }
                    st.coordinator.apply_connect_cluster(initial_obs);
                    self.publish_devices(&st);
                    self.publish_playback(&st);
                    self.evaluate_sleep_locked(&mut st, false)
                };
                if let Some((sleep_gen, target_dev)) = initial_sleep {
                    let _ = self
                        .dispatch_pause_device(
                            Some(sleep_gen),
                            (!target_dev.is_empty()).then_some(target_dev.as_str()),
                        )
                        .await;
                }

                let mut ap_closed_rx = session.ap_closed_receiver();
                loop {
                    let cluster = tokio::select! {
                        recv = rx.recv() => match recv {
                            Ok(cluster) => cluster,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => observer.cluster(),
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        },
                        res = closed_rx.changed() => {
                            if res.is_err() || *closed_rx.borrow() {
                                break;
                            }
                            continue;
                        }
                        res = ap_closed_rx.changed() => {
                            if res.is_err() || *ap_closed_rx.borrow() {
                                break;
                            }
                            continue;
                        }
                    };
                    let obs = session.cluster_to_observation(&cluster).await;
                    let sleep_fired = {
                        let mut st = self.inner.lock().await;
                        if st.auth.account_gen != account_gen {
                            return;
                        }
                        st.coordinator.apply_connect_cluster(obs);
                        self.publish_devices(&st);
                        self.publish_playback(&st);
                        self.evaluate_sleep_locked(&mut st, false)
                    };
                    if let Some((sleep_gen, target_dev)) = sleep_fired {
                        let _ = self
                            .dispatch_pause_device(
                                Some(sleep_gen),
                                (!target_dev.is_empty()).then_some(target_dev.as_str()),
                            )
                            .await;
                    }
                }

                if !session.is_valid() || self.inner.lock().await.auth.account_gen != account_gen {
                    break;
                }
                log::warn!(
                    "Connect dealer observer closed for account_gen={account_gen}; reconnecting in {backoff_secs}s"
                );
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(15);
            }

            if !session.is_valid() {
                let still_same_account = {
                    let st = self.inner.lock().await;
                    st.auth.account_gen == account_gen
                        && st.auth.status == AuthStatus::Connected
                        && st.stored_credentials.is_some()
                };
                if still_same_account {
                    // Proactively self-heal the closed AP session in the background
                    // (e.g. after laptop wake or router NAT expiry).
                    let ctrl = Arc::clone(&self);
                    tokio::spawn(async move {
                        let mut delay_secs = 2u64;
                        for _ in 0..4 {
                            if ctrl.reconnect_dead_session(account_gen).await.is_ok() {
                                return;
                            }
                            tokio::time::sleep(Duration::from_secs(delay_secs)).await;
                            delay_secs = (delay_secs * 2).min(15);
                        }
                    });
                }
            }
        })
    }

    fn evaluate_sleep_locked(
        &self,
        st: &mut InnerState,
        track_ended: bool,
    ) -> Option<(u64, String)> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let snap = st.coordinator.snapshot();
        let fired = st.sleep_timer.evaluate(
            now_ms,
            &snap.active_device_id,
            snap.status,
            &snap.occurrence_id,
            &snap.context_uri,
            track_ended,
        );
        if fired.is_some() {
            let s = st.sleep_timer.state(now_ms);
            self.bus
                .emit("sleep.changed", serde_json::to_value(&s).unwrap());
        }
        fired
    }

    async fn ensure_local_worker_started(
        &self,
        expected_gen: Option<u64>,
    ) -> Result<u64, ApiError> {
        // Ensure the underlying Spotify AP session is live (transparently
        // reconnecting if Spotify reset an idle AP socket) before spawning
        // or reusing the local audio receiver.
        let (session, session_gen) = self.require_session(expected_gen).await?;
        let (cfg, auth_epoch, account_gen) = {
            let mut st = self.inner.lock().await;
            if st.auth.account_gen != session_gen {
                return Err(ApiError::new(
                    ErrorCode::StaleAccount,
                    "Account changed; discarding stale request.",
                ));
            }
            if self.worker.is_ready() && st.active_worker_gen == self.worker.current_gen() {
                return Ok(st.active_worker_gen);
            }
            st.coordinator.receiver.explicitly_stopped = false;
            (
                WorkerStartConfig {
                    account_gen: st.auth.account_gen,
                    session: Arc::clone(session.native()),
                    device_name: st.coordinator.receiver.device_name.clone(),
                    bitrate_kbps: st.coordinator.receiver.bitrate_kbps,
                    cache_dir: self.vault.audio_cache_dir().to_string_lossy().into_owned(),
                    initial_volume: percent_to_connect_volume(st.coordinator.local.volume_percent),
                },
                st.auth_epoch,
                st.auth.account_gen,
            )
        };

        let worker_gen = self
            .worker
            .start(cfg, false)
            .await
            .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;

        // Revalidate auth epoch / account_gen after awaiting worker startup (C3/C4).
        let stale = {
            let mut st = self.inner.lock().await;
            if st.auth_epoch != auth_epoch || st.auth.account_gen != account_gen {
                true
            } else {
                st.active_worker_gen = worker_gen;
                false
            }
        };
        if stale {
            self.worker.stop().await;
            return Err(ApiError::new(
                ErrorCode::StaleAccount,
                "Account changed while starting local playback.",
            ));
        }
        Ok(worker_gen)
    }

    async fn run_worker_event_loop(self: Arc<Self>) {
        let mut rx = self.worker.subscribe();
        loop {
            let evt = match rx.recv().await {
                Ok(evt) => evt,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    log::warn!("worker event loop lagged by {n} events; continuing");
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };

            let evt_gen = evt.worker_gen();
            match evt {
                WorkerEvent::CommandResult { .. } => {
                    // Consumed synchronously by WorkerSupervisor.
                }
                WorkerEvent::Lifecycle {
                    lifecycle,
                    error_code,
                    error_message,
                    ..
                } => {
                    let mut st = self.inner.lock().await;
                    let live_gen = self.worker.current_gen();
                    if st.active_worker_gen != 0
                        && evt_gen != st.active_worker_gen
                        && evt_gen != live_gen
                    {
                        continue;
                    }
                    if matches!(
                        lifecycle,
                        ReceiverLifecycle::Starting | ReceiverLifecycle::Ready
                    ) {
                        st.active_worker_gen = evt_gen;
                    }
                    if lifecycle == ReceiverLifecycle::Ready {
                        st.worker_ready_since = Some(Instant::now());
                    } else if matches!(
                        lifecycle,
                        ReceiverLifecycle::Stopped | ReceiverLifecycle::Error
                    ) {
                        st.worker_ready_since = None;
                        if evt_gen == st.active_worker_gen {
                            st.active_worker_gen = 0;
                        }
                    }
                    // If SessionDisconnected already transitioned the receiver
                    // into Recovering or Stopped (e.g. while a remote device is
                    // playing), or a remote device is active, don't clobber it
                    // with a transient worker_disconnected error banner.
                    let remote_active = st
                        .coordinator
                        .devices()
                        .iter()
                        .any(|d| d.is_active && !d.is_local);
                    if lifecycle == ReceiverLifecycle::Error
                        && error_code == "worker_disconnected"
                        && (matches!(
                            st.coordinator.receiver.lifecycle,
                            ReceiverLifecycle::Recovering | ReceiverLifecycle::Stopped
                        ) || remote_active)
                    {
                        if remote_active
                            && st.coordinator.receiver.lifecycle != ReceiverLifecycle::Stopped
                        {
                            st.coordinator.apply_receiver_lifecycle(
                                ReceiverLifecycle::Stopped,
                                String::new(),
                                String::new(),
                            );
                            self.bus.emit(
                                "receiver.changed",
                                serde_json::to_value(&st.coordinator.receiver).unwrap(),
                            );
                        }
                        self.publish_devices(&st);
                        self.publish_playback(&st);
                        continue;
                    }
                    st.coordinator
                        .apply_receiver_lifecycle(lifecycle, error_code, error_message);
                    self.bus.emit(
                        "receiver.changed",
                        serde_json::to_value(&st.coordinator.receiver).unwrap(),
                    );
                    self.publish_devices(&st);
                    self.publish_playback(&st);
                }
                WorkerEvent::Playback {
                    status,
                    item,
                    occurrence_id,
                    position_ms,
                    duration_ms,
                    observed_at_ms,
                    volume,
                    shuffle,
                    repeat,
                    has_loaded_media,
                    ..
                } => {
                    let item = item.map(|boxed| *boxed);
                    let mut record_history: Option<CollectionEntry> = None;
                    let mut save_resume: Option<ResumePreview> = None;
                    let sleep_fired;
                    {
                        let mut st = self.inner.lock().await;
                        if evt_gen != st.active_worker_gen && evt_gen != self.worker.current_gen() {
                            continue;
                        }
                        st.coordinator
                            .apply_local_observation(LocalPlaybackObservation {
                                status,
                                item: item.clone(),
                                occurrence_id: occurrence_id.clone(),
                                position_ms,
                                duration_ms,
                                observed_at_ms,
                                volume_percent: connect_volume_to_percent(volume),
                                shuffle,
                                repeat,
                                has_loaded_media,
                            });
                        if status == PlaybackStatus::Playing
                            && !occurrence_id.is_empty()
                            && occurrence_id != st.last_recorded_playing_occurrence
                            && let Some(ref media) = item
                        {
                            st.last_recorded_playing_occurrence = occurrence_id.clone();
                            record_history = Some(CollectionEntry {
                                occurrence_id: occurrence_id.clone(),
                                source_index: 0,
                                added_at: chrono::Utc::now().to_rfc3339(),
                                available: true,
                                item: media.clone(),
                            });
                        }
                        if has_loaded_media {
                            save_resume = st.coordinator.resume_preview.clone();
                        }
                        sleep_fired = self.evaluate_sleep_locked(&mut st, false);
                        self.publish_playback(&st);
                    }
                    if let Some(entry) = record_history {
                        let _ = self.vault.append_local_history(entry);
                    }
                    if let Some(resume) = save_resume {
                        let _ = self.vault.save_resume(&resume);
                    }
                    if let Some((sleep_gen, target_dev)) = sleep_fired {
                        let _ = self
                            .dispatch_pause_device(
                                Some(sleep_gen),
                                (!target_dev.is_empty()).then_some(target_dev.as_str()),
                            )
                            .await;
                    }
                }
                WorkerEvent::EndOfTrack { .. } => {
                    let sleep_fired = {
                        let mut st = self.inner.lock().await;
                        if evt_gen != st.active_worker_gen {
                            continue;
                        }
                        self.evaluate_sleep_locked(&mut st, true)
                    };
                    if let Some((sleep_gen, target_dev)) = sleep_fired {
                        let _ = self
                            .dispatch_pause_device(
                                Some(sleep_gen),
                                (!target_dev.is_empty()).then_some(target_dev.as_str()),
                            )
                            .await;
                    }
                }
                WorkerEvent::AudioKeyUnavailable { message, .. } => {
                    let mut st = self.inner.lock().await;
                    if evt_gen != st.active_worker_gen {
                        continue;
                    }
                    st.coordinator.record_audio_key_unavailable(message.clone());
                    self.bus.emit(
                        "system.notice",
                        serde_json::to_value(SystemNotice {
                            level: NoticeLevel::Warning,
                            code: ErrorCode::AudioKeyUnavailable.as_str().into(),
                            message,
                        })
                        .unwrap(),
                    );
                    self.publish_playback(&st);
                }
                WorkerEvent::SessionDisconnected { reason, .. } => {
                    let recovery_plan = {
                        let mut st = self.inner.lock().await;
                        if evt_gen != st.active_worker_gen {
                            continue;
                        }
                        st.worker_ready_since = None;
                        let now_ms = chrono::Utc::now().timestamp_millis();
                        let remote_active = st
                            .coordinator
                            .devices()
                            .iter()
                            .any(|d| d.is_active && !d.is_local);
                        if st.coordinator.receiver.explicitly_stopped
                            || remote_active
                            || st.auth.status != AuthStatus::Connected
                        {
                            // Local receiver is idle while a remote device is active or
                            // local playback was stopped; retire quietly to Stopped so a
                            // trailing Lifecycle::Error never stamps a stale banner.
                            st.coordinator.apply_receiver_lifecycle(
                                ReceiverLifecycle::Stopped,
                                String::new(),
                                String::new(),
                            );
                            self.bus.emit(
                                "receiver.changed",
                                serde_json::to_value(&st.coordinator.receiver).unwrap(),
                            );
                            self.publish_devices(&st);
                            self.publish_playback(&st);
                            None
                        } else if st.reconnect_budget.try_consume(now_ms) {
                            st.coordinator.apply_receiver_lifecycle(
                                ReceiverLifecycle::Recovering,
                                String::new(),
                                reason,
                            );
                            self.bus.emit(
                                "receiver.changed",
                                serde_json::to_value(&st.coordinator.receiver).unwrap(),
                            );
                            self.publish_devices(&st);
                            self.publish_playback(&st);
                            Some((st.auth_epoch, st.auth.account_gen))
                        } else {
                            st.coordinator.apply_receiver_lifecycle(
                                ReceiverLifecycle::Error,
                                ErrorCode::ReceiverError.as_str().into(),
                                "Local playback reconnected too many times. Click Play to retry."
                                    .into(),
                            );
                            self.bus.emit(
                                "receiver.changed",
                                serde_json::to_value(&st.coordinator.receiver).unwrap(),
                            );
                            self.publish_devices(&st);
                            self.publish_playback(&st);
                            None
                        }
                    };
                    if let Some((epoch, account_gen)) = recovery_plan {
                        // Spawn non-blocking recovery so the event pump keeps draining (H7).
                        let ctrl = Arc::clone(&self);
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            let still_valid = {
                                let st = ctrl.inner.lock().await;
                                let remote_active = st
                                    .coordinator
                                    .devices()
                                    .iter()
                                    .any(|d| d.is_active && !d.is_local);
                                st.auth_epoch == epoch
                                    && st.auth.account_gen == account_gen
                                    && !st.coordinator.receiver.explicitly_stopped
                                    && !remote_active
                                    && st.auth.status == AuthStatus::Connected
                            };
                            if still_valid {
                                let _ = ctrl.ensure_local_worker_started(Some(account_gen)).await;
                            }
                        });
                    }
                }
            }
        }
    }

    async fn run_housekeeping_loop(self: Arc<Self>) {
        let mut interval = tokio::time::interval(Duration::from_millis(120));
        loop {
            interval.tick().await;
            let now_ms = chrono::Utc::now().timestamp_millis();

            // 1. Reset reconnect budget only after 30s of stable Ready health (H7).
            // 2. Flush any coalesced volume drag target (bound to account/intent gen + transport) (H10).
            let flush_target = {
                let mut st = self.inner.lock().await;
                if st
                    .worker_ready_since
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(WORKER_STABLE_RESET_SECS))
                {
                    st.reconnect_budget.reset();
                    st.worker_ready_since = None;
                }
                let acct_gen = st.auth.account_gen;
                let intent_gen = st.coordinator.intent_generation;
                st.coordinator
                    .volume
                    .poll_flush(acct_gen, intent_gen, now_ms)
            };
            if let Some(pv) = flush_target {
                let _ = self
                    .send_volume_now(
                        &pv.device_id,
                        pv.percent,
                        pv.transport,
                        Some(pv.account_gen),
                    )
                    .await;
            }

            // 3. Evaluate minute-based sleep timer & expire stale pending transfers (H5).
            let sleep_fired = {
                let mut st = self.inner.lock().await;
                if st.coordinator.expire_stale_pending(now_ms, 10_000) {
                    self.publish_playback(&st);
                }
                self.evaluate_sleep_locked(&mut st, false)
            };
            if let Some((sleep_gen, target_dev)) = sleep_fired {
                let _ = self
                    .dispatch_pause_device(
                        Some(sleep_gen),
                        (!target_dev.is_empty()).then_some(target_dev.as_str()),
                    )
                    .await;
            }

            // 4. Evaluate local receiver idle timeout & daemon suspension grace (M1, M2).
            let (stop_local, suspend_daemon) = {
                let mut st = self.inner.lock().await;
                let visible_surfaces = st
                    .client_demands
                    .values()
                    .filter(|d| d.surfaces_visible)
                    .count();
                let devices_view_open = st.client_demands.values().any(|d| d.devices_visible);
                let snap = st.coordinator.snapshot();
                let is_active_status = matches!(
                    snap.status,
                    PlaybackStatus::Playing
                        | PlaybackStatus::Loading
                        | PlaybackStatus::Buffering
                        | PlaybackStatus::Transferring
                );
                let demands = DaemonDemands {
                    visible_surfaces,
                    devices_view_open,
                    local_playing: snap.active_is_local && is_active_status,
                    remote_playing: !snap.active_is_local && is_active_status,
                    local_receiver_running: st.coordinator.receiver.lifecycle
                        != ReceiverLifecycle::Stopped,
                    local_has_loaded_media: st.coordinator.receiver.has_loaded_media,
                    pending_mutations: self.pending_mutations.load(Ordering::Acquire),
                    sleep_timer_active: st.sleep_timer.is_active(),
                    observation_mode: st.system.observation_mode,
                    idle_shutdown_minutes: st.system.idle_shutdown_minutes,
                };

                let stop_local = if demands.local_receiver_running
                    && !demands.local_receiver_has_active_demand()
                {
                    let since = st.receiver_idle_since.get_or_insert_with(Instant::now);
                    demands
                        .local_receiver_idle_secs()
                        .is_some_and(|secs| since.elapsed() >= Duration::from_secs(secs))
                } else {
                    st.receiver_idle_since = None;
                    false
                };

                let suspend_daemon = if !demands.daemon_has_active_demand() {
                    let since = st.idle_since.get_or_insert_with(Instant::now);
                    since.elapsed() >= Duration::from_secs(demands.daemon_suspend_grace_secs())
                } else {
                    st.idle_since = None;
                    false
                };
                (stop_local, suspend_daemon)
            };

            if stop_local {
                self.worker.stop().await;
                let mut st = self.inner.lock().await;
                st.receiver_idle_since = None;
                st.worker_ready_since = None;
                st.active_worker_gen = 0;
                st.coordinator.apply_receiver_lifecycle(
                    ReceiverLifecycle::Stopped,
                    String::new(),
                    String::new(),
                );
                self.bus.emit(
                    "receiver.changed",
                    serde_json::to_value(&st.coordinator.receiver).unwrap(),
                );
                self.publish_devices(&st);
                self.publish_playback(&st);
            }

            if suspend_daemon {
                log::info!("All daemon demands cleared; suspending cleanly to 0 MiB");
                self.bus.emit_suspending(SuspendingReason::Idle);
                let _ = self.shutdown_tx.send(true);
                break;
            }
        }
    }

    async fn handle_mpris_action(&self, action: MprisAction) {
        let _ = match action {
            MprisAction::Play => self.dispatch_play(None).await.map(|_| ()),
            MprisAction::Pause => self.dispatch_pause(None).await.map(|_| ()),
            MprisAction::Toggle => self.dispatch_toggle(None).await.map(|_| ()),
            MprisAction::Stop => self.stop_local(None).await.map(|_| ()),
            MprisAction::Next => self
                .dispatch_simple(PlaybackAction::Next, None)
                .await
                .map(|_| ()),
            MprisAction::Previous => self
                .dispatch_simple(PlaybackAction::Previous, None)
                .await
                .map(|_| ()),
            MprisAction::Seek(pos) => self.dispatch_seek(pos, None).await.map(|_| ()),
            MprisAction::SetVolume(pct) => self.dispatch_volume(pct, false, None).await.map(|_| ()),
            MprisAction::SetShuffle(en) => self.dispatch_shuffle(en, None).await.map(|_| ()),
            MprisAction::SetRepeat(mode) => self.dispatch_repeat(mode, None).await.map(|_| ()),
            MprisAction::OpenUri(uri) => {
                if validate_spotify_uri(&uri) {
                    let is_ctx = uri.starts_with("spotify:album:")
                        || uri.starts_with("spotify:playlist:")
                        || uri.starts_with("spotify:artist:")
                        || uri.starts_with("spotify:show:");
                    let params = LoadPlaybackParams {
                        context_uri: is_ctx.then_some(uri.clone()),
                        uris: if is_ctx { Vec::new() } else { vec![uri] },
                        play: true,
                        ..Default::default()
                    };
                    self.dispatch_load(params, None).await.map(|_| ())
                } else {
                    Ok(())
                }
            }
        };
    }

    async fn send_volume_now(
        &self,
        device_id: &str,
        percent: u8,
        transport: CapabilityTransport,
        account_gen: Option<u64>,
    ) -> Result<(), ApiError> {
        let pct = percent.min(100);
        match transport {
            CapabilityTransport::Local => {
                self.ensure_local_worker_started(account_gen).await?;
                self.worker
                    .send(WorkerPayload::SetVolume {
                        volume: percent_to_connect_volume(pct),
                    })
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
            }
            CapabilityTransport::Lan => {
                let (_, session_gen) = self.require_session(account_gen).await?;
                self.lan
                    .enqueue_control(device_id, LanControlCommand::Volume { percent: pct })
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
                let mut st = self.inner.lock().await;
                if st.auth.account_gen == session_gen {
                    st.coordinator.update_lan_volume(
                        device_id,
                        pct,
                        chrono::Utc::now().timestamp_millis(),
                    );
                    self.publish_playback(&st);
                }
            }
            CapabilityTransport::Connect => {
                let _vol_lock = self.connect_volume_lock.lock().await;
                let (session, _) = self.require_session(account_gen).await?;
                catalog::connect_set_volume(&session, device_id, pct).await?;
            }
            CapabilityTransport::Unavailable => {
                return Err(ApiError::new(
                    ErrorCode::DeviceRestricted,
                    "Volume control is unavailable for this device.",
                ));
            }
        }
        Ok(())
    }

    async fn dispatch_volume(
        &self,
        percent: u8,
        live: bool,
        account_gen: Option<u64>,
    ) -> Result<u8, ApiError> {
        let (_, session_gen) = self.require_session(account_gen).await?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let (target, immediate) = {
            let mut st = self.inner.lock().await;
            if st.auth.account_gen != session_gen {
                return Err(ApiError::new(
                    ErrorCode::StaleAccount,
                    "Account changed; discarding stale request.",
                ));
            }
            let target = st
                .coordinator
                .resolve_target(PlaybackAction::Volume, None)?;
            let intent_gen = st.coordinator.intent_generation;
            let immediate = st.coordinator.volume.submit(
                session_gen,
                intent_gen,
                &target.device_id,
                percent,
                target.transport,
                live,
                now_ms,
            );
            if target.is_local {
                st.coordinator.local.volume_percent = percent.min(100);
                st.coordinator.muted = percent == 0;
            }
            (target, immediate)
        };
        if let Some(pct) = immediate {
            self.send_volume_now(&target.device_id, pct, target.transport, Some(session_gen))
                .await?;
        }
        Ok(percent.min(100))
    }

    async fn dispatch_play(&self, account_gen: Option<u64>) -> Result<PlaybackState, ApiError> {
        let (session, session_gen) = self.require_session(account_gen).await?;
        let target = {
            let st = self.inner.lock().await;
            st.coordinator.resolve_target(PlaybackAction::Play, None)?
        };
        match target.transport {
            CapabilityTransport::Local => {
                self.ensure_local_worker_started(Some(session_gen)).await?;
                // Extract media/resume state in an explicit block so the mutex is
                // NEVER held across `dispatch_load` (fixes C2 deadlock!).
                let (has_media, resume_opt) = {
                    let st = self.inner.lock().await;
                    if st.auth.account_gen != session_gen {
                        return Err(ApiError::new(
                            ErrorCode::StaleAccount,
                            "Account changed; discarding stale request.",
                        ));
                    }
                    (
                        st.coordinator.receiver.has_loaded_media,
                        st.coordinator.resume_preview.clone(),
                    )
                };
                if has_media {
                    self.worker
                        .send(WorkerPayload::Play)
                        .await
                        .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
                } else if let Some(resume) = resume_opt {
                    let params = LoadPlaybackParams {
                        context_uri: (!resume.context_uri.is_empty()).then_some(resume.context_uri),
                        uris: vec![resume.uri.clone()],
                        offset_uri: Some(resume.uri),
                        position_ms: resume.position_ms,
                        play: true,
                        ..Default::default()
                    };
                    return self
                        .dispatch_load(params, Some(session_gen))
                        .await
                        .map(|(s, _)| s);
                } else {
                    self.worker
                        .send(WorkerPayload::Play)
                        .await
                        .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
                }
            }
            CapabilityTransport::Lan => {
                self.lan
                    .enqueue_control(&target.device_id, LanControlCommand::Play)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
            }
            CapabilityTransport::Connect => {
                catalog::connect_send_command(
                    &session,
                    &target.device_id,
                    json!({ "endpoint": "resume" }),
                )
                .await?;
            }
            CapabilityTransport::Unavailable => {
                return Err(ApiError::new(
                    ErrorCode::DeviceRestricted,
                    "Play is unavailable for this device.",
                ));
            }
        }
        Ok(self.inner.lock().await.coordinator.snapshot())
    }

    async fn dispatch_pause(&self, account_gen: Option<u64>) -> Result<PlaybackState, ApiError> {
        self.dispatch_pause_device(account_gen, None).await
    }

    async fn dispatch_pause_device(
        &self,
        account_gen: Option<u64>,
        explicit_device_id: Option<&str>,
    ) -> Result<PlaybackState, ApiError> {
        let (session, _) = self.require_session(account_gen).await?;
        let target = {
            let st = self.inner.lock().await;
            st.coordinator
                .resolve_target(PlaybackAction::Pause, explicit_device_id)?
        };
        match target.transport {
            CapabilityTransport::Local => {
                if self.worker.is_ready() {
                    self.worker
                        .send(WorkerPayload::Pause)
                        .await
                        .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
                }
            }
            CapabilityTransport::Lan => {
                self.lan
                    .enqueue_control(&target.device_id, LanControlCommand::Pause)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
            }
            CapabilityTransport::Connect => {
                catalog::connect_send_command(
                    &session,
                    &target.device_id,
                    json!({ "endpoint": "pause" }),
                )
                .await?;
            }
            CapabilityTransport::Unavailable => {
                return Err(ApiError::new(
                    ErrorCode::DeviceRestricted,
                    "Pause is unavailable for this device.",
                ));
            }
        }
        Ok(self.inner.lock().await.coordinator.snapshot())
    }

    async fn dispatch_toggle(&self, account_gen: Option<u64>) -> Result<PlaybackState, ApiError> {
        let (_, session_gen) = self.require_session(account_gen).await?;
        let is_playing =
            self.inner.lock().await.coordinator.snapshot().status == PlaybackStatus::Playing;
        if is_playing {
            self.dispatch_pause(Some(session_gen)).await
        } else {
            self.dispatch_play(Some(session_gen)).await
        }
    }

    async fn stop_local(
        &self,
        account_gen: Option<u64>,
    ) -> Result<(ReceiverState, PlaybackState), ApiError> {
        let expected_gen = self.check_account_gen(account_gen).await?;
        self.worker.stop().await;
        let mut st = self.inner.lock().await;
        if st.auth.account_gen != expected_gen {
            return Err(ApiError::new(
                ErrorCode::StaleAccount,
                "Account changed; discarding stale request.",
            ));
        }
        st.active_worker_gen = 0;
        st.worker_ready_since = None;
        st.coordinator.mark_explicit_local_stop();
        let rec = st.coordinator.receiver.clone();
        let snap = st.coordinator.snapshot();
        self.bus
            .emit("receiver.changed", serde_json::to_value(&rec).unwrap());
        self.publish_devices(&st);
        self.publish_playback(&st);
        Ok((rec, snap))
    }

    async fn dispatch_simple(
        &self,
        action: PlaybackAction,
        account_gen: Option<u64>,
    ) -> Result<PlaybackState, ApiError> {
        let (session, session_gen) = self.require_session(account_gen).await?;
        let target = self
            .inner
            .lock()
            .await
            .coordinator
            .resolve_target(action, None)?;
        match (action, target.transport) {
            (PlaybackAction::Next, CapabilityTransport::Local) => {
                self.ensure_local_worker_started(Some(session_gen)).await?;
                self.worker
                    .send(WorkerPayload::Next)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
            }
            (PlaybackAction::Previous, CapabilityTransport::Local) => {
                self.ensure_local_worker_started(Some(session_gen)).await?;
                self.worker
                    .send(WorkerPayload::Previous)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
            }
            (PlaybackAction::Next, CapabilityTransport::Lan) => {
                self.lan
                    .enqueue_control(&target.device_id, LanControlCommand::Next)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
            }
            (PlaybackAction::Previous, CapabilityTransport::Lan) => {
                self.lan
                    .enqueue_control(&target.device_id, LanControlCommand::Previous)
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
            }
            (PlaybackAction::Next, CapabilityTransport::Connect) => {
                catalog::connect_send_command(
                    &session,
                    &target.device_id,
                    json!({ "endpoint": "skip_next" }),
                )
                .await?;
            }
            (PlaybackAction::Previous, CapabilityTransport::Connect) => {
                catalog::connect_send_command(
                    &session,
                    &target.device_id,
                    json!({ "endpoint": "skip_prev" }),
                )
                .await?;
            }
            _ => {
                return Err(ApiError::new(
                    ErrorCode::DeviceRestricted,
                    "Control is unavailable for this device.",
                ));
            }
        }
        Ok(self.inner.lock().await.coordinator.snapshot())
    }

    async fn dispatch_seek(
        &self,
        position_ms: u32,
        account_gen: Option<u64>,
    ) -> Result<PlaybackState, ApiError> {
        let (session, session_gen) = self.require_session(account_gen).await?;
        let target = self
            .inner
            .lock()
            .await
            .coordinator
            .resolve_target(PlaybackAction::Seek, None)?;
        match target.transport {
            CapabilityTransport::Local => {
                self.ensure_local_worker_started(Some(session_gen)).await?;
                self.worker
                    .send(WorkerPayload::Seek { position_ms })
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
            }
            CapabilityTransport::Lan => {
                self.lan
                    .enqueue_control(&target.device_id, LanControlCommand::Seek { position_ms })
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
            }
            CapabilityTransport::Connect => {
                catalog::connect_send_command(
                    &session,
                    &target.device_id,
                    json!({ "endpoint": "seek_to", "value": position_ms, "position": position_ms }),
                )
                .await?;
            }
            CapabilityTransport::Unavailable => {
                return Err(ApiError::new(
                    ErrorCode::DeviceRestricted,
                    "Seek is unavailable for this device.",
                ));
            }
        }
        Ok(self.inner.lock().await.coordinator.snapshot())
    }

    async fn dispatch_shuffle(
        &self,
        enabled: bool,
        account_gen: Option<u64>,
    ) -> Result<bool, ApiError> {
        let (session, session_gen) = self.require_session(account_gen).await?;
        let (target, current_repeat) = {
            let st = self.inner.lock().await;
            (
                st.coordinator
                    .resolve_target(PlaybackAction::Shuffle, None)?,
                st.coordinator.snapshot().repeat,
            )
        };
        match target.transport {
            CapabilityTransport::Local => {
                self.ensure_local_worker_started(Some(session_gen)).await?;
                self.worker
                    .send(WorkerPayload::SetShuffle { enabled })
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
            }
            CapabilityTransport::Lan => {
                let mode = SonosPlayMode::from_flags(enabled, current_repeat);
                self.lan
                    .enqueue_control(&target.device_id, LanControlCommand::Mode { mode })
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
            }
            CapabilityTransport::Connect => {
                catalog::connect_send_command(
                    &session,
                    &target.device_id,
                    json!({ "endpoint": "set_shuffling_context", "value": enabled }),
                )
                .await?;
            }
            CapabilityTransport::Unavailable => {
                return Err(ApiError::new(
                    ErrorCode::DeviceRestricted,
                    "Shuffle is unavailable for this device.",
                ));
            }
        }
        Ok(enabled)
    }

    async fn dispatch_repeat(
        &self,
        mode: RepeatMode,
        account_gen: Option<u64>,
    ) -> Result<RepeatMode, ApiError> {
        let (session, session_gen) = self.require_session(account_gen).await?;
        let (target, current_shuffle) = {
            let st = self.inner.lock().await;
            (
                st.coordinator
                    .resolve_target(PlaybackAction::Repeat, None)?,
                st.coordinator.snapshot().shuffle,
            )
        };
        match target.transport {
            CapabilityTransport::Local => {
                self.ensure_local_worker_started(Some(session_gen)).await?;
                self.worker
                    .send(WorkerPayload::SetRepeat { mode })
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
            }
            CapabilityTransport::Lan => {
                let sonos_mode = SonosPlayMode::from_flags(current_shuffle, mode);
                self.lan
                    .enqueue_control(
                        &target.device_id,
                        LanControlCommand::Mode { mode: sonos_mode },
                    )
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
            }
            CapabilityTransport::Connect => {
                catalog::connect_set_repeat(&session, &target.device_id, mode).await?;
            }
            CapabilityTransport::Unavailable => {
                return Err(ApiError::new(
                    ErrorCode::DeviceRestricted,
                    "Repeat is unavailable for this device.",
                ));
            }
        }
        Ok(mode)
    }

    async fn activate_lan_device(
        &self,
        session: &SpotifySession,
        session_gen: u64,
        device_id: &str,
    ) -> Result<(), ApiError> {
        let creds = self.stored_creds_for_gen(session_gen).await?;
        let token = session
            .streaming_token()
            .await
            .map_err(|e| ApiError::new(ErrorCode::Offline, e.to_string()))?;
        self.lan
            .activate(
                device_id,
                &token,
                &creds.username,
                creds.auth_type,
                &creds.auth_data,
            )
            .await
            .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
        let mut st = self.inner.lock().await;
        if st.auth.account_gen == session_gen {
            st.coordinator.mark_lan_activated(device_id);
            self.publish_devices(&st);
        }
        Ok(())
    }

    async fn dispatch_load(
        &self,
        params: LoadPlaybackParams,
        account_gen: Option<u64>,
    ) -> Result<(PlaybackState, Option<u32>), ApiError> {
        self.dispatch_load_with_intent(params, account_gen, None)
            .await
    }

    async fn dispatch_load_with_intent(
        &self,
        mut params: LoadPlaybackParams,
        account_gen: Option<u64>,
        preclaimed_intent: Option<u64>,
    ) -> Result<(PlaybackState, Option<u32>), ApiError> {
        let (session, session_gen) = self.require_session(account_gen).await?;
        if let Some(ref ctx) = params.context_uri
            && !validate_spotify_uri(ctx)
        {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "Invalid context URI",
            ));
        }
        let mut truncated = None;
        if params.uris.len() > MAX_CUSTOM_PLAYBACK_URIS {
            params.uris.truncate(MAX_CUSTOM_PLAYBACK_URIS);
            truncated = Some(MAX_CUSTOM_PLAYBACK_URIS as u32);
        }
        for u in &params.uris {
            if !validate_spotify_uri(u) {
                return Err(ApiError::new(ErrorCode::InvalidRequest, "Invalid item URI"));
            }
        }

        let (target, intent_gen) = {
            let mut st = self.inner.lock().await;
            if st.auth.account_gen != session_gen {
                return Err(ApiError::new(
                    ErrorCode::StaleAccount,
                    "Account changed; discarding stale request.",
                ));
            }
            if let Some(claimed) = preclaimed_intent
                && st.coordinator.intent_generation != claimed
            {
                return Err(ApiError::new(
                    ErrorCode::Cancelled,
                    "Superseded by a newer playback command.",
                ));
            }
            let target = st
                .coordinator
                .resolve_target(PlaybackAction::LoadContext, params.device_id.as_deref())?;
            let gen_id = match preclaimed_intent {
                Some(claimed) => claimed,
                None => {
                    st.coordinator.intent_generation =
                        st.coordinator.intent_generation.saturating_add(1);
                    st.coordinator.intent_generation
                }
            };
            (target, gen_id)
        };

        if target.needs_lan_activation {
            self.activate_lan_device(&session, session_gen, &target.device_id)
                .await?;
        }

        match target.transport {
            CapabilityTransport::Local => {
                self.ensure_local_worker_started(Some(session_gen)).await?;
                // Revalidate intent & account generation before sending Load (H5).
                {
                    let st = self.inner.lock().await;
                    if st.auth.account_gen != session_gen {
                        return Err(ApiError::new(
                            ErrorCode::StaleAccount,
                            "Account changed; discarding stale load.",
                        ));
                    }
                    if st.coordinator.intent_generation != intent_gen {
                        return Err(ApiError::new(
                            ErrorCode::Cancelled,
                            "Superseded by a newer playback command.",
                        ));
                    }
                }
                self.worker
                    .send(WorkerPayload::Load {
                        context_uri: params.context_uri,
                        uris: params.uris,
                        offset_uri: params.offset_uri,
                        offset_index: params.offset_index,
                        position_ms: params.position_ms,
                        play: params.play,
                    })
                    .await
                    .map_err(|e| ApiError::new(ErrorCode::ReceiverError, e.to_string()))?;
            }
            CapabilityTransport::Connect => {
                {
                    let st = self.inner.lock().await;
                    if st.auth.account_gen != session_gen {
                        return Err(ApiError::new(
                            ErrorCode::StaleAccount,
                            "Account changed; discarding stale load.",
                        ));
                    }
                    if st.coordinator.intent_generation != intent_gen {
                        return Err(ApiError::new(
                            ErrorCode::Cancelled,
                            "Superseded by a newer playback command.",
                        ));
                    }
                }
                catalog::connect_load(
                    &session,
                    &target.device_id,
                    params.context_uri.as_deref(),
                    &params.uris,
                    params.offset_uri.as_deref(),
                    params.offset_index,
                )
                .await?;
            }
            _ => {
                return Err(ApiError::new(
                    ErrorCode::DeviceRestricted,
                    "This device cannot start a new Spotify context directly.",
                ));
            }
        }

        Ok((self.inner.lock().await.coordinator.snapshot(), truncated))
    }

    async fn begin_login(self: &Arc<Self>) -> Result<AuthState, ApiError> {
        let _guard = MutationGuard::acquire(&self.pending_mutations);
        let _auth_lock = self.auth_op_lock.lock().await;
        let epoch = {
            let mut st = self.inner.lock().await;
            if let Some(prev) = st.login_task.take() {
                prev.abort();
            }
            st.auth_epoch = st.auth_epoch.saturating_add(1);
            st.auth.status = AuthStatus::Pairing;
            st.auth.pairing_url.clear();
            st.auth.pairing_code.clear();
            st.auth.error_code.clear();
            st.auth.error_message.clear();
            self.bus
                .emit("auth.changed", serde_json::to_value(&st.auth).unwrap());
            st.auth_epoch
        };

        let pending = match PendingLogin::start().await {
            Ok(p) => p,
            Err(err) => {
                let api_err = ApiError::new(ErrorCode::Offline, err.to_string());
                let mut st = self.inner.lock().await;
                if st.auth_epoch == epoch {
                    st.auth.status = AuthStatus::Offline;
                    st.auth.pairing_url.clear();
                    st.auth.pairing_code.clear();
                    st.auth.error_code = api_err.code.as_str().into();
                    st.auth.error_message = api_err.message.clone();
                    self.bus
                        .emit("auth.changed", serde_json::to_value(&st.auth).unwrap());
                }
                return Err(api_err);
            }
        };
        let url = pending.url().to_string();
        let code = pending.code().to_string();

        let pairing_state = {
            let mut st = self.inner.lock().await;
            if st.auth_epoch != epoch {
                return Err(ApiError::new(ErrorCode::Cancelled, "Login was cancelled."));
            }
            st.auth.status = AuthStatus::Pairing;
            st.auth.pairing_url = url;
            st.auth.pairing_code = code;
            st.auth.clone()
        };
        self.bus.emit(
            "auth.changed",
            serde_json::to_value(&pairing_state).unwrap(),
        );

        let ctrl = Arc::clone(self);
        let handle = tokio::spawn(async move {
            match pending.finish().await {
                Ok(creds) => {
                    let device_id = {
                        let st = ctrl.inner.lock().await;
                        if st.auth_epoch != epoch {
                            return;
                        }
                        st.coordinator.receiver.device_id.clone()
                    };
                    match SpotifySession::connect_fresh(creds, device_id).await {
                        Ok((session, stored)) => {
                            let _auth_lock = ctrl.auth_op_lock.lock().await;
                            // Verify auth_epoch BEFORE persisting credentials to vault (C3)!
                            if ctrl.inner.lock().await.auth_epoch != epoch {
                                session.shutdown();
                                return;
                            }
                            if let Err(err) = ctrl.vault.save_credentials(&stored) {
                                session.shutdown();
                                let _ = ctrl
                                    .handle_connect_error(
                                        SessionConnectError::Offline(format!(
                                            "Failed to save credentials: {err}"
                                        )),
                                        false,
                                        epoch,
                                    )
                                    .await;
                                return;
                            }
                            let _ = ctrl.install_connected_session(session, stored, epoch).await;
                        }
                        Err(err) => {
                            let _ = ctrl.handle_connect_error(err, true, epoch).await;
                        }
                    }
                }
                Err(err) => {
                    let mut st = ctrl.inner.lock().await;
                    if st.auth_epoch == epoch && st.auth.status == AuthStatus::Pairing {
                        st.auth.status = AuthStatus::SignedOut;
                        st.auth.pairing_url.clear();
                        st.auth.pairing_code.clear();
                        st.auth.error_code = ErrorCode::Unauthenticated.as_str().into();
                        st.auth.error_message = err.to_string();
                        ctrl.bus
                            .emit("auth.changed", serde_json::to_value(&st.auth).unwrap());
                    }
                }
            }
        })
        .abort_handle();
        {
            let mut st = self.inner.lock().await;
            if st.auth_epoch == epoch {
                st.login_task = Some(handle);
            } else {
                handle.abort();
            }
        }
        Ok(pairing_state)
    }

    async fn logout(&self, expected_gen: Option<u64>) -> Result<AuthState, ApiError> {
        let _guard = MutationGuard::acquire(&self.pending_mutations);
        let _auth_lock = self.auth_op_lock.lock().await;
        self.check_account_gen(expected_gen).await?;
        // Bump auth_epoch immediately so any in-flight restore/login aborts cleanly (C3).
        let old_session = {
            let mut st = self.inner.lock().await;
            st.auth_epoch = st.auth_epoch.saturating_add(1);
            if let Some(h) = st.login_task.take() {
                h.abort();
            }
            if let Some(h) = st.observer_task.take() {
                h.abort();
            }
            st.account_session.take()
        };
        // Clear disk credentials BEFORE awaiting teardown while holding auth_op_lock
        // so no concurrent restore can read stale credentials (C3).
        let cleanup_err = self.vault.clear_credentials().err();
        if let Some(sess) = old_session {
            sess.shutdown_async().await;
        }
        self.worker.stop().await;
        self.lan.discard_all_queues().await;

        let (auth_out, receiver_out, queue_out, sleep_out) = {
            let mut st = self.inner.lock().await;
            let now_ms = chrono::Utc::now().timestamp_millis();
            st.stored_credentials = None;
            st.active_worker_gen = 0;
            st.worker_ready_since = None;
            st.last_recorded_playing_occurrence.clear();
            st.sidebar_playlists.clear();
            st.queue = QueueState::default();
            st.sleep_timer.clear();
            st.reconnect_budget.reset();
            st.coordinator.reset_for_account_change();
            st.auth.account_gen = st.auth.account_gen.saturating_add(1);
            st.auth = AuthState::signed_out(st.auth.account_gen);
            self.publish_devices(&st);
            self.publish_playback(&st);
            (
                st.auth.clone(),
                st.coordinator.receiver.clone(),
                st.queue.clone(),
                st.sleep_timer.state(now_ms),
            )
        };
        let cfg = self.vault.load_config();
        let _ = self.write_bootstrap_sync(false, &cfg, "", None);
        self.bus
            .emit("auth.changed", serde_json::to_value(&auth_out).unwrap());
        self.bus.emit(
            "receiver.changed",
            serde_json::to_value(&receiver_out).unwrap(),
        );
        self.bus
            .emit("queue.changed", serde_json::to_value(&queue_out).unwrap());
        self.bus
            .emit("sleep.changed", serde_json::to_value(&sleep_out).unwrap());
        self.bus
            .emit("playlists.changed", json!({ "sidebar_playlists": [] }));
        if let Some(err) = cleanup_err {
            return Err(ApiError::new(
                ErrorCode::InternalError,
                format!("Signed out, but local credential cleanup failed: {err}"),
            ));
        }
        Ok(auth_out)
    }

    async fn emit_playlist_refresh(
        &self,
        session: &SpotifySession,
        session_gen: u64,
        changed_playlist_id: &str,
    ) {
        if let Ok(list) = playlists::user_playlists(session, true).await {
            let mut st = self.inner.lock().await;
            if st.auth.account_gen == session_gen {
                st.sidebar_playlists = list.clone();
                self.bus.emit(
                    "playlists.changed",
                    json!({
                        "sidebar_playlists": list,
                        "changed_playlist_id": changed_playlist_id,
                    }),
                );
            }
        } else {
            let st = self.inner.lock().await;
            if st.auth.account_gen == session_gen {
                self.bus.emit(
                    "playlists.changed",
                    json!({
                        "sidebar_playlists": st.sidebar_playlists,
                        "changed_playlist_id": changed_playlist_id,
                    }),
                );
            }
        }
    }
}

fn parse_observation_mode_strict(raw: &str) -> Result<ObservationMode, ApiError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "automatic" => Ok(ObservationMode::Automatic),
        "always_connected" | "always connected" => Ok(ObservationMode::AlwaysConnected),
        "on_demand" | "on demand" => Ok(ObservationMode::OnDemand),
        _ => Err(ApiError::new(
            ErrorCode::InvalidRequest,
            "Invalid observation_mode (expected automatic, always_connected, or on_demand).",
        )),
    }
}

impl Handler for Arc<AppController> {
    fn handle(&self, client_id: u64, req: Request) -> RpcFuture<'_> {
        Box::pin(async move {
            // Require explicit `account_gen` on every account-scoped IPC method (H1).
            let requires_gen = !req.method.starts_with("system.")
                && !matches!(
                    req.method.as_str(),
                    "auth.restore" | "auth.begin_login" | "auth.cancel_login"
                );
            if requires_gen && req.account_gen.is_none() {
                return Err(ApiError::new(
                    ErrorCode::InvalidRequest,
                    "Missing required account_gen for account-scoped request.",
                ));
            }
            match req.method.as_str() {
                "system.hello" => {
                    let params: HelloParams =
                        serde_json::from_value(req.params).unwrap_or_default();
                    {
                        let mut st = self.inner.lock().await;
                        st.client_demands.insert(
                            client_id,
                            SetDemandParams {
                                surfaces_visible: params.surfaces_visible,
                                devices_visible: false,
                            },
                        );
                        st.idle_since = None;
                    }
                    let snap = self.snapshot().await;
                    Ok(json!({
                        "revision": self.bus.current_revision(),
                        "snapshot": snap,
                    }))
                }
                "system.get_snapshot" => {
                    let snap = self.snapshot().await;
                    Ok(json!({
                        "revision": self.bus.current_revision(),
                        "snapshot": snap,
                    }))
                }
                "system.set_demand" => {
                    let params: SetDemandParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let mut st = self.inner.lock().await;
                    st.client_demands.insert(client_id, params);
                    st.idle_since = None;
                    Ok(json!({}))
                }
                "system.update_config" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let params: UpdateConfigParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;

                    // Validate ALL fields before mutating or persisting (M9).
                    let validated_name = match params.device_name {
                        Some(name) => {
                            let trimmed = name.trim();
                            if trimmed.is_empty()
                                || trimmed.len() > 64
                                || trimmed.chars().any(char::is_control)
                            {
                                return Err(ApiError::new(
                                    ErrorCode::InvalidRequest,
                                    "Device name must be 1 to 64 printable characters.",
                                ));
                            }
                            Some(trimmed.to_string())
                        }
                        None => None,
                    };
                    if let Some(br) = params.bitrate_kbps
                        && !matches!(br, 96 | 160 | 320)
                    {
                        return Err(ApiError::new(
                            ErrorCode::InvalidRequest,
                            "Bitrate must be 96, 160, or 320 kbps.",
                        ));
                    }
                    let validated_mode = match params.observation_mode {
                        Some(mode) => Some(parse_observation_mode_strict(&mode)?),
                        None => None,
                    };

                    // Build candidate config, persist FIRST, then commit in-memory (M9).
                    let candidate_cfg = {
                        let st = self.inner.lock().await;
                        PersistedConfig {
                            schema_version: 1,
                            device_name: validated_name
                                .clone()
                                .unwrap_or_else(|| st.system.device_name.clone()),
                            bitrate_kbps: params.bitrate_kbps.unwrap_or(st.system.bitrate_kbps),
                            idle_shutdown_minutes: params
                                .idle_shutdown_minutes
                                .map(|m| m.min(1440))
                                .unwrap_or(st.system.idle_shutdown_minutes),
                            observation_mode: validated_mode.unwrap_or(st.system.observation_mode),
                        }
                    };
                    self.vault.save_config(&candidate_cfg).map_err(|e| {
                        ApiError::new(
                            ErrorCode::InternalError,
                            format!("Failed to persist settings: {e}"),
                        )
                    })?;

                    let (system_out, display_name, resume) = {
                        let mut st = self.inner.lock().await;
                        st.system.device_name = candidate_cfg.device_name.clone();
                        st.system.bitrate_kbps = candidate_cfg.bitrate_kbps;
                        st.system.idle_shutdown_minutes = candidate_cfg.idle_shutdown_minutes;
                        st.system.observation_mode = candidate_cfg.observation_mode;
                        st.coordinator.update_receiver_config(
                            candidate_cfg.device_name.clone(),
                            candidate_cfg.bitrate_kbps,
                        );
                        self.bus
                            .emit("system.changed", serde_json::to_value(&st.system).unwrap());
                        self.publish_devices(&st);
                        (
                            st.system.clone(),
                            st.auth.display_name.clone(),
                            st.coordinator.resume_preview.clone(),
                        )
                    };
                    let _ = self.write_bootstrap_sync(
                        self.vault.inspect_has_credentials(),
                        &candidate_cfg,
                        &display_name,
                        resume,
                    );
                    Ok(json!({ "system": system_out }))
                }
                "system.diagnostics" => {
                    let st = self.inner.lock().await;
                    let report = format!(
                        "Omarchy Spotify v{}\nProtocol: v{}\nAuth: {:?}\nObservation: {:?}\nReceiver: {:?} (explicit_stop={})\nReconnect attempts in window: {}\nLAN helper available: {}",
                        st.system.backend_version,
                        st.system.protocol_version,
                        st.auth.status,
                        st.system.observation_mode,
                        st.coordinator.receiver.lifecycle,
                        st.coordinator.receiver.explicitly_stopped,
                        st.reconnect_budget.count(),
                        self.lan.is_available(),
                    );
                    Ok(json!({
                        "report": report,
                        "structured": {
                            "backend_version": st.system.backend_version,
                            "protocol_version": st.system.protocol_version,
                            "auth_status": st.auth.status,
                            "observation_mode": st.system.observation_mode,
                            "receiver_lifecycle": st.coordinator.receiver.lifecycle,
                            "reconnect_count": st.reconnect_budget.count(),
                            "lan_available": self.lan.is_available(),
                        }
                    }))
                }
                "auth.restore" => {
                    let auth = self.restore_session().await?;
                    Ok(json!({ "auth": auth }))
                }
                "auth.begin_login" => {
                    let auth = self.begin_login().await?;
                    Ok(json!({ "auth": auth }))
                }
                "auth.cancel_login" => {
                    let _auth_lock = self.auth_op_lock.lock().await;
                    let mut st = self.inner.lock().await;
                    st.auth_epoch = st.auth_epoch.saturating_add(1);
                    if let Some(h) = st.login_task.take() {
                        h.abort();
                    }
                    if st.auth.status == AuthStatus::Pairing {
                        st.auth = AuthState::signed_out(st.auth.account_gen);
                        self.bus
                            .emit("auth.changed", serde_json::to_value(&st.auth).unwrap());
                    }
                    Ok(json!({ "auth": st.auth }))
                }
                "auth.logout" => {
                    let auth = self.logout(req.account_gen).await?;
                    Ok(json!({ "auth": auth }))
                }
                "playback.play" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let pb = self.dispatch_play(req.account_gen).await?;
                    Ok(json!({ "playback": pb }))
                }
                "playback.pause" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let pb = self.dispatch_pause(req.account_gen).await?;
                    Ok(json!({ "playback": pb }))
                }
                "playback.toggle" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let pb = self.dispatch_toggle(req.account_gen).await?;
                    Ok(json!({ "playback": pb }))
                }
                "playback.stop_local" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let (rec, pb) = self.stop_local(req.account_gen).await?;
                    Ok(json!({ "receiver": rec, "playback": pb }))
                }
                "playback.next" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let pb = self
                        .dispatch_simple(PlaybackAction::Next, req.account_gen)
                        .await?;
                    Ok(json!({ "playback": pb }))
                }
                "playback.previous" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let pb = self
                        .dispatch_simple(PlaybackAction::Previous, req.account_gen)
                        .await?;
                    Ok(json!({ "playback": pb }))
                }
                "playback.seek" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: SeekParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let pb = self.dispatch_seek(p.position_ms, req.account_gen).await?;
                    Ok(json!({ "playback": pb }))
                }
                "playback.set_volume" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: SetVolumeParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let pct = self
                        .dispatch_volume(p.percent, p.live, req.account_gen)
                        .await?;
                    Ok(json!({ "volume_percent": pct }))
                }
                "playback.adjust_volume" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: AdjustVolumeParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (_, session_gen) = self.require_session(req.account_gen).await?;
                    let cur = {
                        let st = self.inner.lock().await;
                        let snap = st.coordinator.snapshot();
                        st.coordinator
                            .volume
                            .pending_percent_for(&snap.active_device_id)
                            .or(snap.volume_percent)
                            .unwrap_or(50)
                    };
                    let next = (i16::from(cur) + i16::from(p.delta)).clamp(0, 100) as u8;
                    let pct = self.dispatch_volume(next, false, Some(session_gen)).await?;
                    Ok(json!({ "volume_percent": pct }))
                }
                "playback.toggle_mute" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let (_, session_gen) = self.require_session(req.account_gen).await?;
                    let (target, muted, pct) = {
                        let mut st = self.inner.lock().await;
                        let target = st
                            .coordinator
                            .resolve_target(PlaybackAction::Volume, None)?;
                        let cur = st.coordinator.snapshot().volume_percent.unwrap_or(50);
                        let (muted, pct) =
                            st.coordinator.volume.toggle_mute(&target.device_id, cur);
                        st.coordinator.muted = muted;
                        if target.is_local {
                            st.coordinator.local.volume_percent = pct;
                        }
                        self.publish_playback(&st);
                        (target, muted, pct)
                    };
                    self.send_volume_now(
                        &target.device_id,
                        pct,
                        target.transport,
                        Some(session_gen),
                    )
                    .await?;
                    Ok(json!({ "muted": muted, "volume_percent": pct }))
                }
                "playback.set_shuffle" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: SetShuffleParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let enabled = self.dispatch_shuffle(p.enabled, req.account_gen).await?;
                    Ok(json!({ "shuffle": enabled }))
                }
                "playback.set_repeat" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: SetRepeatParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let mode = self.dispatch_repeat(p.mode, req.account_gen).await?;
                    Ok(json!({ "repeat": mode }))
                }
                "playback.load" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: LoadPlaybackParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (pb, truncated) = self.dispatch_load(p, req.account_gen).await?;
                    let mut out = json!({ "playback": pb });
                    if let Some(lim) = truncated {
                        out["truncated_limit"] = json!(lim);
                    }
                    Ok(out)
                }
                "playback.resume_last" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let (_, session_gen) = self.require_session(req.account_gen).await?;
                    let resume = self
                        .inner
                        .lock()
                        .await
                        .coordinator
                        .resume_preview
                        .clone()
                        .ok_or_else(|| {
                            ApiError::new(
                                ErrorCode::NotFound,
                                "No recent local playback session to resume.",
                            )
                        })?;
                    let params = LoadPlaybackParams {
                        context_uri: (!resume.context_uri.is_empty()).then_some(resume.context_uri),
                        uris: vec![resume.uri.clone()],
                        offset_uri: Some(resume.uri),
                        position_ms: resume.position_ms,
                        play: true,
                        ..Default::default()
                    };
                    let (pb, _) = self.dispatch_load(params, Some(session_gen)).await?;
                    Ok(json!({ "playback": pb }))
                }
                "playback.start_radio" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: StartRadioParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    if !validate_spotify_uri(&p.seed_uri) {
                        return Err(ApiError::new(
                            ErrorCode::InvalidRequest,
                            "Invalid radio seed URI",
                        ));
                    }
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    // Claim intent_generation BEFORE fetching radio recommendations so
                    // newer playback commands supersede delayed radio fetches (H5).
                    let radio_intent = {
                        let mut st = self.inner.lock().await;
                        st.coordinator.intent_generation =
                            st.coordinator.intent_generation.saturating_add(1);
                        st.coordinator.intent_generation
                    };
                    let uris = catalog::radio_uris(&session, &p.seed_uri).await?;
                    if uris.is_empty() {
                        return Err(ApiError::new(
                            ErrorCode::NotFound,
                            "Could not generate radio tracks for this item.",
                        ));
                    }
                    let (pb, _) = self
                        .dispatch_load_with_intent(
                            LoadPlaybackParams {
                                uris,
                                play: true,
                                ..Default::default()
                            },
                            Some(session_gen),
                            Some(radio_intent),
                        )
                        .await?;
                    let title = if p.seed_name.is_empty() {
                        "Track Radio".into()
                    } else {
                        format!("{} Radio", p.seed_name)
                    };
                    Ok(json!({
                        "source": "recommendations",
                        "title": title,
                        "playback": pb,
                    }))
                }
                "queue.get" => {
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let queue = catalog::get_connect_queue(&session).await?;
                    {
                        let mut st = self.inner.lock().await;
                        if st.auth.account_gen != session_gen {
                            return Err(ApiError::new(
                                ErrorCode::StaleAccount,
                                "Account changed; discarding stale queue response.",
                            ));
                        }
                        st.queue = queue.clone();
                        self.bus
                            .emit("queue.changed", serde_json::to_value(&queue).unwrap());
                    }
                    Ok(json!({ "queue": queue }))
                }
                "queue.move" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: QueueMoveParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    if p.expected.len() > 10
                        || p.from >= p.expected.len()
                        || p.to >= p.expected.len()
                        || p.from == p.to
                        || p.expected.iter().any(|uid| uid.is_empty())
                        || p.expected
                            .iter()
                            .collect::<std::collections::HashSet<_>>()
                            .len()
                            != p.expected.len()
                    {
                        return Err(ApiError::new(
                            ErrorCode::InvalidRequest,
                            "Invalid queue move",
                        ));
                    }
                    let session_gen = self.check_account_gen(req.account_gen).await?;
                    let worker_gen = {
                        let st = self.inner.lock().await;
                        let playback = st.coordinator.snapshot();
                        if st.auth.account_gen != session_gen
                            || !playback.active_is_local
                            || p.owner_id.is_empty()
                            || playback.active_device_id != p.owner_id
                            || !self.worker.is_ready()
                            || st.active_worker_gen == 0
                        {
                            return Err(ApiError::new(
                                ErrorCode::Conflict,
                                "Local queue ownership changed",
                            ));
                        }
                        st.active_worker_gen
                    };
                    let moved = self
                        .worker
                        .move_queue_entry(worker_gen, p.expected.clone(), p.from, p.to)
                        .await
                        .map_err(|err| {
                            ApiError::new(ErrorCode::MutationUncertain, err.to_string())
                        })?;
                    if !moved {
                        return Err(ApiError::new(
                            ErrorCode::Conflict,
                            "Queue changed before the move",
                        ));
                    }
                    let mut st = self.inner.lock().await;
                    if st.auth.account_gen != session_gen
                        || st.active_worker_gen != worker_gen
                        || st.queue.owner_id != p.owner_id
                        || st.queue.manual_order != p.expected
                    {
                        return Ok(json!({}));
                    }
                    let uid = st.queue.manual_order.remove(p.from);
                    st.queue.manual_order.insert(p.to, uid);
                    let positions: std::collections::HashMap<_, _> = st
                        .queue
                        .manual_order
                        .iter()
                        .enumerate()
                        .map(|(index, uid)| (format!("queue:manual:{uid}"), index as u32))
                        .collect();
                    for entry in &mut st.queue.upcoming {
                        if let Some(position) = positions.get(&entry.occurrence_id) {
                            entry.source_index = *position;
                        }
                    }
                    st.queue.upcoming.sort_by_key(|entry| entry.source_index);
                    self.bus
                        .emit("queue.changed", serde_json::to_value(&st.queue).unwrap());
                    Ok(json!({ "queue": st.queue }))
                }
                "queue.add" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: QueueAddParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    if !validate_spotify_uri(&p.uri) {
                        return Err(ApiError::new(ErrorCode::InvalidRequest, "Invalid URI"));
                    }
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let target = self
                        .inner
                        .lock()
                        .await
                        .coordinator
                        .resolve_target(PlaybackAction::AddToQueue, None)?;
                    match target.transport {
                        CapabilityTransport::Local => {
                            self.ensure_local_worker_started(Some(session_gen)).await?;
                            self.worker
                                .send(WorkerPayload::AddToQueue { uri: p.uri })
                                .await
                                .map_err(|e| {
                                    ApiError::new(ErrorCode::ReceiverError, e.to_string())
                                })?;
                        }
                        CapabilityTransport::Connect => {
                            catalog::connect_send_command(
                                &session,
                                &target.device_id,
                                json!({
                                    "endpoint": "add_to_queue",
                                    "track": { "uri": p.uri, "metadata": { "is_queued": "true" }, "provider": "queue" }
                                }),
                            )
                            .await?;
                        }
                        _ => {
                            return Err(ApiError::new(
                                ErrorCode::DeviceRestricted,
                                "Cannot add to queue on this device.",
                            ));
                        }
                    }
                    if let Ok(queue) = catalog::get_connect_queue(&session).await {
                        let mut st = self.inner.lock().await;
                        if st.auth.account_gen == session_gen {
                            st.queue = queue.clone();
                            self.bus
                                .emit("queue.changed", serde_json::to_value(&queue).unwrap());
                        }
                    }
                    Ok(json!({}))
                }
                "devices.list" => {
                    self.check_account_gen(req.account_gen).await?;
                    let devices = self.inner.lock().await.coordinator.devices();
                    Ok(json!({ "devices": devices }))
                }
                "devices.discover_lan" => {
                    let expected_gen = self.check_account_gen(req.account_gen).await?;
                    let (observed, partial) = self
                        .lan
                        .discover()
                        .await
                        .map_err(|e| ApiError::new(ErrorCode::LanError, e.to_string()))?;
                    let devices = {
                        let mut st = self.inner.lock().await;
                        if st.auth.account_gen != expected_gen {
                            return Err(ApiError::new(
                                ErrorCode::StaleAccount,
                                "Account changed; discarding stale LAN discovery.",
                            ));
                        }
                        st.coordinator.apply_lan_discovery(observed);
                        self.publish_devices(&st);
                        st.coordinator.devices()
                    };
                    Ok(json!({ "devices": devices, "partial": partial }))
                }
                "devices.select" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: DeviceIdParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let expected_gen = self.check_account_gen(req.account_gen).await?;
                    let (prev_dev, devices, playback, is_local) = {
                        let mut st = self.inner.lock().await;
                        let prev_dev = st.coordinator.snapshot().active_device_id;
                        let is_local = p.device_id == st.coordinator.receiver.device_id;
                        st.coordinator.select_device(p.device_id.clone());
                        self.publish_devices(&st);
                        self.publish_playback(&st);
                        (
                            prev_dev,
                            st.coordinator.devices(),
                            st.coordinator.snapshot(),
                            is_local,
                        )
                    };
                    if !prev_dev.is_empty() && prev_dev != p.device_id {
                        self.lan.discard_device_queue(&prev_dev).await;
                    }
                    if is_local {
                        let _ = self.ensure_local_worker_started(Some(expected_gen)).await;
                    }
                    Ok(json!({ "devices": devices, "playback": playback }))
                }
                "devices.transfer" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: TransferParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let (prev_dev, is_local, dev_name, needs_lan, gen_id) = {
                        let mut st = self.inner.lock().await;
                        if st.auth.account_gen != session_gen {
                            return Err(ApiError::new(
                                ErrorCode::StaleAccount,
                                "Account changed; discarding stale transfer.",
                            ));
                        }
                        let prev_dev = st.coordinator.snapshot().active_device_id;
                        let dev = st
                            .coordinator
                            .devices()
                            .into_iter()
                            .find(|d| d.id == p.device_id);
                        let is_local = p.device_id == st.coordinator.receiver.device_id;
                        let dev_name = dev
                            .as_ref()
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| "Spotify device".into());
                        let needs_lan = dev.as_ref().is_some_and(|d| d.activation_required);
                        st.coordinator.select_device(p.device_id.clone());
                        let gen_id = st.coordinator.begin_pending_operation(
                            "transfer",
                            p.device_id.clone(),
                            dev_name.clone(),
                            if needs_lan {
                                "activating"
                            } else {
                                "transferring"
                            },
                            now_ms,
                        );
                        self.publish_playback(&st);
                        (prev_dev, is_local, dev_name, needs_lan, gen_id)
                    };
                    if !prev_dev.is_empty() && prev_dev != p.device_id {
                        self.lan.discard_device_queue(&prev_dev).await;
                    }

                    let transfer_res: Result<(), ApiError> = async {
                        if is_local {
                            self.ensure_local_worker_started(Some(session_gen)).await?;
                        } else if needs_lan {
                            self.activate_lan_device(&session, session_gen, &p.device_id)
                                .await
                                .map_err(|e| {
                                    ApiError::new(
                                        e.code,
                                        format!("Could not wake {dev_name}: {}", e.message),
                                    )
                                })?;
                        }

                        // Revalidate intent & account_gen before dispatching transfer (H5).
                        {
                            let mut st = self.inner.lock().await;
                            if st.auth.account_gen != session_gen {
                                return Err(ApiError::new(
                                    ErrorCode::StaleAccount,
                                    "Account changed during transfer.",
                                ));
                            }
                            if st.coordinator.intent_generation != gen_id {
                                return Err(ApiError::new(
                                    ErrorCode::Cancelled,
                                    "Transfer superseded by a newer playback command.",
                                ));
                            }
                            if needs_lan {
                                st.coordinator.pending_operation.stage = "transferring".into();
                                self.publish_playback(&st);
                            }
                        }

                        let play = p.play.unwrap_or(true);
                        match catalog::connect_transfer(&session, &p.device_id, play).await {
                            Ok(()) => Ok(()),
                            Err(err)
                                if !is_local
                                    && !needs_lan
                                    && self.lan.is_available()
                                    && matches!(
                                        err.code,
                                        ErrorCode::DeviceUnavailable | ErrorCode::DeviceRestricted
                                    ) =>
                            {
                                // Device appeared in Connect but may be asleep on LAN
                                // (e.g. Chromecast / Google TV / Sonos). Try Zeroconf
                                // activation and retry transfer once.
                                if self
                                    .activate_lan_device(&session, session_gen, &p.device_id)
                                    .await
                                    .is_ok()
                                {
                                    catalog::connect_transfer(&session, &p.device_id, play).await
                                } else {
                                    Err(err)
                                }
                            }
                            Err(err) => Err(err),
                        }
                    }
                    .await;

                    if let Err(err) = transfer_res {
                        let mut st = self.inner.lock().await;
                        st.coordinator.clear_pending_if_current(gen_id);
                        self.publish_playback(&st);
                        return Err(err);
                    }

                    // Keep pending_operation active until Connect confirms ownership
                    // (or housekeeping expires it after 10s safety timeout) (H5).
                    let st = self.inner.lock().await;
                    let pb = st.coordinator.snapshot();
                    Ok(json!({ "playback": pb }))
                }
                "devices.activate_lan" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: DeviceIdParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    self.activate_lan_device(&session, session_gen, &p.device_id)
                        .await?;
                    let devices = self.inner.lock().await.coordinator.devices();
                    Ok(json!({ "devices": devices }))
                }
                "home.get" => {
                    let p: HomeGetParams = serde_json::from_value(req.params).unwrap_or_default();
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let local_recent = self.vault.load_local_history();
                    let recent_playlists = playlists::user_playlists(&session, p.refresh)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .take(8)
                        .collect();
                    let saved_albums = library::get_library_page(
                        &session,
                        "saved_albums",
                        0,
                        8,
                        "default",
                        "",
                        p.refresh,
                    )
                    .await
                    .map(|page| page.items.into_iter().map(|e| e.item).collect())
                    .unwrap_or_default();
                    let followed_artists = library::get_library_page(
                        &session,
                        "followed_artists",
                        0,
                        8,
                        "default",
                        "",
                        p.refresh,
                    )
                    .await
                    .map(|page| page.items.into_iter().map(|e| e.item).collect())
                    .unwrap_or_default();
                    let discover_playlists = catalog::discover_playlists(&session)
                        .await
                        .unwrap_or_default();
                    let continue_listening = {
                        let st = self.inner.lock().await;
                        if st.auth.account_gen != session_gen {
                            return Err(ApiError::new(
                                ErrorCode::StaleAccount,
                                "Account changed; discarding stale home page.",
                            ));
                        }
                        st.coordinator.snapshot().item
                    };

                    Ok(serde_json::to_value(HomePage {
                        continue_listening,
                        local_recent,
                        recent_playlists,
                        saved_albums,
                        discover_playlists,
                        followed_artists,
                        local_history_note:
                            "Recently played through Omarchy Spotify on this device.".into(),
                    })
                    .unwrap())
                }
                "home.clear_local_history" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    self.check_account_gen(req.account_gen).await?;
                    self.vault.clear_local_history().map_err(|e| {
                        ApiError::new(
                            ErrorCode::InternalError,
                            format!("Failed to clear local history: {e}"),
                        )
                    })?;
                    Ok(serde_json::to_value(HomePage {
                        local_history_note:
                            "Recently played through Omarchy Spotify on this device.".into(),
                        ..Default::default()
                    })
                    .unwrap())
                }
                "collections.get" => {
                    let p: CollectionGetParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, _) = self.require_session(req.account_gen).await?;
                    let offset: usize = p.cursor.parse().unwrap_or(0);
                    let limit = p.limit.unwrap_or(50) as usize;
                    let page = match p.kind.as_str() {
                        "liked_tracks" | "saved_albums" | "followed_artists" | "saved_shows"
                        | "saved_episodes" => {
                            library::get_library_page(
                                &session, &p.kind, offset, limit, &p.sort, &p.filter, p.refresh,
                            )
                            .await?
                        }
                        "user_playlists" => {
                            let list = playlists::user_playlists(&session, p.refresh).await?;
                            let items: Vec<CollectionEntry> = list
                                .iter()
                                .enumerate()
                                .map(|(i, item)| CollectionEntry {
                                    occurrence_id: format!("userpl:{i}:{}", item.uri),
                                    source_index: i as u32,
                                    added_at: String::new(),
                                    available: true,
                                    item: item.clone(),
                                })
                                .collect();
                            let total = items.len() as u32;
                            CollectionPage {
                                collection_key: "library:user_playlists".into(),
                                kind: "user_playlists".into(),
                                title: "Playlists".into(),
                                subtitle: format!("{total} playlists"),
                                items,
                                total,
                                complete: true,
                                ..Default::default()
                            }
                        }
                        "playlist" => {
                            if !validate_spotify_id(&p.id) {
                                return Err(ApiError::new(
                                    ErrorCode::InvalidRequest,
                                    "Invalid playlist ID",
                                ));
                            }
                            playlists::get_playlist_page(
                                &session, &p.id, offset, limit, &p.sort, &p.filter,
                            )
                            .await?
                        }
                        "discover" => {
                            let list = catalog::discover_playlists(&session).await?;
                            let items: Vec<CollectionEntry> = list
                                .into_iter()
                                .enumerate()
                                .map(|(i, item)| CollectionEntry {
                                    occurrence_id: format!("discover:{i}:{}", item.uri),
                                    source_index: i as u32,
                                    added_at: String::new(),
                                    available: true,
                                    item,
                                })
                                .collect();
                            let total = items.len() as u32;
                            CollectionPage {
                                collection_key: "discover".into(),
                                kind: "discover".into(),
                                title: "Discover".into(),
                                subtitle: format!("{total} mixes"),
                                items,
                                total,
                                complete: true,
                                ..Default::default()
                            }
                        }
                        _ => {
                            return Err(ApiError::new(
                                ErrorCode::UnsupportedFeature,
                                format!("Unsupported collection kind: {}", p.kind),
                            ));
                        }
                    };
                    Ok(serde_json::to_value(page).unwrap())
                }
                "detail.get" => {
                    let p: DetailGetParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    if !validate_spotify_id(&p.id) {
                        return Err(ApiError::new(
                            ErrorCode::InvalidRequest,
                            "Invalid entity ID",
                        ));
                    }
                    let (session, _) = self.require_session(req.account_gen).await?;
                    let detail = match p.kind.as_str() {
                        "artist" => catalog::get_artist_detail(&session, &p.id).await?,
                        "album" => catalog::get_album_detail(&session, &p.id).await?,
                        "show" => catalog::get_show_detail(&session, &p.id).await?,
                        _ => {
                            return Err(ApiError::new(
                                ErrorCode::UnsupportedFeature,
                                format!("Unsupported detail kind: {}", p.kind),
                            ));
                        }
                    };
                    Ok(serde_json::to_value(detail).unwrap())
                }
                "search.query" => {
                    let p: SearchQueryParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, _) = self.require_session(req.account_gen).await?;
                    let offset: usize = p.cursor.parse().unwrap_or(0);
                    let limit = p.limit.unwrap_or(20) as usize;
                    let results =
                        search::query_search(&session, &p.query, &p.types, offset, limit).await?;
                    Ok(serde_json::to_value(results).unwrap())
                }
                "library.check" => {
                    let p: LibraryCheckParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, _) = self.require_session(req.account_gen).await?;
                    let saved = library::check_saved(&session, &p.uris).await?;
                    Ok(json!({ "saved": saved }))
                }
                "library.set_saved" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: LibrarySetSavedParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let saved = library::set_saved(&session, &p.uris, p.saved).await?;
                    if self.inner.lock().await.auth.account_gen == session_gen {
                        self.bus
                            .emit("library.saved_changed", json!({ "saved": saved }));
                    }
                    Ok(json!({ "saved": saved }))
                }
                "playlists.create" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: PlaylistCreateParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let pl = playlists::create_playlist(
                        &session,
                        &p.name,
                        &p.description,
                        p.public.unwrap_or(false),
                    )
                    .await?;
                    self.emit_playlist_refresh(&session, session_gen, &pl.id)
                        .await;
                    Ok(json!({ "playlist": pl }))
                }
                "playlists.add_items" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: PlaylistAddItemsParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let snap =
                        playlists::add_items(&session, &p.playlist_id, &p.uris, p.position).await?;
                    self.emit_playlist_refresh(&session, session_gen, &p.playlist_id)
                        .await;
                    Ok(json!({ "snapshot_id": snap }))
                }
                "playlists.remove_items" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: PlaylistRemoveItemsParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let snap = playlists::remove_items(
                        &session,
                        &p.playlist_id,
                        &p.snapshot_id,
                        &p.occurrences,
                    )
                    .await?;
                    self.emit_playlist_refresh(&session, session_gen, &p.playlist_id)
                        .await;
                    Ok(json!({ "snapshot_id": snap }))
                }
                "playlists.reorder" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: PlaylistReorderParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let snap = playlists::reorder_items(
                        &session,
                        &p.playlist_id,
                        &p.snapshot_id,
                        p.range_start,
                        p.insert_before,
                        p.range_length.unwrap_or(1),
                    )
                    .await?;
                    self.emit_playlist_refresh(&session, session_gen, &p.playlist_id)
                        .await;
                    Ok(json!({ "snapshot_id": snap }))
                }
                "playlists.make_editable_copy" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: PlaylistCopyParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (session, session_gen) = self.require_session(req.account_gen).await?;
                    let (pl, copied, omitted, removed) =
                        playlists::make_editable_copy(&session, &p.playlist_id, p.name.as_deref())
                            .await?;
                    self.emit_playlist_refresh(&session, session_gen, &pl.id)
                        .await;
                    Ok(json!({
                        "playlist": pl,
                        "copied_count": copied,
                        "omitted_count": omitted,
                        "original_removed": removed,
                    }))
                }
                "sleep.set" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    let p: SleepSetParams = serde_json::from_value(req.params)
                        .map_err(|e| ApiError::new(ErrorCode::InvalidRequest, e.to_string()))?;
                    let (_, session_gen) = self.require_session(req.account_gen).await?;
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let sleep_state = {
                        let mut st = self.inner.lock().await;
                        let snap = st.coordinator.snapshot();
                        match p.mode {
                            SleepMode::Off => st.sleep_timer.clear(),
                            SleepMode::Minutes => {
                                st.sleep_timer.set_minutes(
                                    p.minutes.unwrap_or(15),
                                    now_ms,
                                    session_gen,
                                    snap.active_device_id,
                                );
                            }
                            SleepMode::Track => {
                                st.sleep_timer
                                    .set_end_of_track(
                                        snap.occurrence_id,
                                        session_gen,
                                        snap.active_device_id,
                                    )
                                    .map_err(|msg| ApiError::new(ErrorCode::InvalidRequest, msg))?;
                            }
                            SleepMode::Context => {
                                st.sleep_timer
                                    .set_end_of_context(
                                        snap.context_uri,
                                        snap.occurrence_id,
                                        session_gen,
                                        snap.active_device_id,
                                    )
                                    .map_err(|msg| ApiError::new(ErrorCode::InvalidRequest, msg))?;
                            }
                        }
                        st.sleep_timer.state(now_ms)
                    };
                    self.bus
                        .emit("sleep.changed", serde_json::to_value(&sleep_state).unwrap());
                    Ok(json!({ "sleep": sleep_state }))
                }
                "sleep.clear" => {
                    let _guard = MutationGuard::acquire(&self.pending_mutations);
                    self.check_account_gen(req.account_gen).await?;
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    let sleep_state = {
                        let mut st = self.inner.lock().await;
                        st.sleep_timer.clear();
                        st.sleep_timer.state(now_ms)
                    };
                    self.bus
                        .emit("sleep.changed", serde_json::to_value(&sleep_state).unwrap());
                    Ok(json!({ "sleep": sleep_state }))
                }
                _ => Err(ApiError::new(
                    ErrorCode::UnknownMethod,
                    format!("Unknown RPC method: {}", req.method),
                )),
            }
        })
    }

    fn on_client_disconnected(&self, client_id: u64) -> DisconnectFuture<'_> {
        Box::pin(async move {
            let mut st = self.inner.lock().await;
            st.client_demands.remove(&client_id);
        })
    }
}
