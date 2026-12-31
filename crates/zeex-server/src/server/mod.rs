mod archive;
mod budget;
mod discovery;
mod download;
mod guard;
mod listener;
mod offload;
mod persist;
mod router;
mod transfer;
mod upload;
mod ws;

use std::fmt;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustls_pki_types::CertificateDer;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, RwLock, Semaphore};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use zeex_core::{
    ActiveTransferRegistry, ClientKind, CoreCommand, CoreEvent, CoreRuntime, MountedVolumeSpec,
    PcAccessTransportSettings, SessionId, TransportSecurityMode, VolumeSyncDiff, ZeexError,
};
use zeex_protocol::discovery::{DiscoveryAdvertisement, sanitize_discovery_name};
use zeex_protocol::{PairingChallengeCreated, PairingChallengeKind, PairingChallengeRevealed};

use crate::auth::{AuthConfig, AuthError, BoundWsSession, PcAuthManager, PcSessionSummary};
use crate::server::budget::ResponseMemoryBudget;
use crate::server::discovery::RunningDiscovery;
use crate::server::guard::current_unix_secs;
use crate::server::listener::{ConnectionGroup, LiveTransportConfig, RunningListener};
use crate::server::persist::DeferredPersist;
use crate::server::router::{AppState, build_router, sweep_and_cleanup_expired};
use crate::server::ws::{WsCloseReason, WsSessionHub};
use crate::transport::{
    LocalBindHost, NetworkIdentity, PerimeterPolicy, TransportController, TransportError,
    TransportTransition, validate_bind_host,
};

pub use budget::{HTTP1_MAX_BUF_BYTES, MAX_CONCURRENT_CONNECTIONS};
pub use discovery::DiscoveryConfig;
pub use zeex_protocol::{
    ApiErrorResponse, CancelPairingChallengeRequest, ClaimPairingChallengeRequest,
    CreatePairingChallengeRequest, IssueDownloadTokenRequest, MAX_COMMANDS_BODY_BYTES,
    MAX_INFLIGHT_RESPONSE_BYTES, RevealPairingChallengeRequest, WS_BINDING_HEADER_NAME,
    WsServerMessage,
};

const EXPIRED_SESSION_REAPER_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Error)]
pub enum ServerError {
    #[error(transparent)]
    Transport(#[from] TransportError),

    #[error(transparent)]
    Auth(#[from] AuthError),

    #[error(transparent)]
    Core(#[from] ZeexError),

    #[error("failed to initialize storage directory at {path}: {source}")]
    StorageDirInit {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to bind PC access listener on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: io::Error,
    },

    #[error("PC access server is missing active TLS configuration")]
    MissingTlsConfig,
}

#[derive(Debug)]
pub struct PcAccessCoordinator {
    controller: TransportController,
    auth: PcAuthManager,
}

impl PcAccessCoordinator {
    #[must_use]
    pub const fn new(controller: TransportController, auth: PcAuthManager) -> Self {
        Self { controller, auth }
    }

    pub fn with_state_dir(state_dir: impl Into<PathBuf>) -> Result<Self, TransportError> {
        let controller = TransportController::with_state_dir(state_dir)?;
        Ok(Self::new(controller, PcAuthManager::new()))
    }

    pub fn with_state_dir_and_auth_config(
        state_dir: impl Into<PathBuf>,
        auth_config: AuthConfig,
    ) -> Result<Self, ServerError> {
        let controller = TransportController::with_state_dir(state_dir)?;
        let auth = PcAuthManager::with_config(auth_config)?;
        Ok(Self::new(controller, auth))
    }

    #[must_use]
    pub const fn controller(&self) -> &TransportController {
        &self.controller
    }

    #[must_use]
    pub const fn auth(&self) -> &PcAuthManager {
        &self.auth
    }

    #[must_use]
    pub const fn auth_mut(&mut self) -> &mut PcAuthManager {
        &mut self.auth
    }

    pub fn enable(
        &mut self,
        network: NetworkIdentity,
    ) -> Result<TransportTransition, TransportError> {
        self.controller.enable(network, &mut self.auth)
    }

    pub fn disable(&mut self) -> TransportTransition {
        self.controller.disable(&mut self.auth)
    }

    pub fn update_settings(
        &mut self,
        new_settings: PcAccessTransportSettings,
    ) -> Result<TransportTransition, TransportError> {
        self.controller
            .update_settings(new_settings, &mut self.auth)
    }

    pub fn reset_to_secure_default(&mut self) -> Result<TransportTransition, TransportError> {
        self.controller.reset_to_secure_default(&mut self.auth)
    }

    pub fn on_network_changed(
        &mut self,
        new_network: NetworkIdentity,
    ) -> Result<TransportTransition, TransportError> {
        self.controller
            .on_network_changed(new_network, &mut self.auth)
    }

    pub fn create_pairing_challenge(
        &mut self,
        client_key: &str,
        kind: PairingChallengeKind,
        client_label: impl AsRef<str>,
        transport_mode: TransportSecurityMode,
        client_commit: Option<&str>,
        now_unix_secs: u64,
    ) -> Result<PairingChallengeCreated, AuthError> {
        let active_leaf = self.controller.tls_manager().leaf_sha256_bytes();
        self.auth.create_pairing_challenge(
            client_key,
            kind,
            client_label,
            transport_mode,
            client_commit,
            active_leaf,
            now_unix_secs,
        )
    }

    pub fn reveal_manual_pairing(
        &mut self,
        client_key: &str,
        challenge_id: &str,
        claim_secret: &str,
        client_nonce: &str,
        now_unix_secs: u64,
    ) -> Result<PairingChallengeRevealed, AuthError> {
        let active_leaf = self.controller.tls_manager().leaf_sha256_bytes();
        self.auth.reveal_manual_pairing(
            client_key,
            challenge_id,
            claim_secret,
            client_nonce,
            active_leaf,
            now_unix_secs,
        )
    }

    pub fn authenticate_bearer(
        &self,
        bearer_token: &str,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        self.auth.authenticate_bearer(bearer_token, now_unix_secs)
    }

    pub fn authenticate_bound_session_for_transport(
        &self,
        bearer_token: &str,
        ws_binding_token: Option<&str>,
        transport_mode: TransportSecurityMode,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        self.auth.authenticate_bound_session_for_transport(
            bearer_token,
            ws_binding_token,
            transport_mode,
            now_unix_secs,
        )
    }

    pub fn bind_ws_connection_for_transport(
        &mut self,
        bearer_token: &str,
        transport_mode: TransportSecurityMode,
        now_unix_secs: u64,
    ) -> Result<BoundWsSession, AuthError> {
        self.auth
            .bind_ws_connection_for_transport(bearer_token, transport_mode, now_unix_secs)
    }

    pub fn execute_phone_auth_command(
        &mut self,
        command: CoreCommand,
        now_unix_secs: u64,
    ) -> Result<(CoreEvent, Vec<SessionId>), ZeexError> {
        if let Some(caller_session_id) = command.session_id() {
            let _ = SessionId::new(caller_session_id.as_str())?;
            if self.auth.has_session_id(caller_session_id) {
                return Err(ZeexError::PermissionDenied {
                    path: caller_session_id.as_str().to_owned(),
                });
            }
        }

        match command {
            CoreCommand::ListPendingPcPairings { session_id } => {
                let expired = self.auth.sweep_expired(now_unix_secs);
                let requests = self.auth.list_pending_manual_pairings(now_unix_secs);
                Ok((
                    CoreEvent::PendingPcPairingsListed {
                        session_id,
                        requests,
                    },
                    expired,
                ))
            }
            CoreCommand::ApprovePcPairing {
                session_id,
                challenge_id,
                verification_nonce,
                observed_cert_sha256,
                client_label,
            } => self.handle_approve_pairing(
                session_id,
                &challenge_id,
                verification_nonce.as_deref(),
                observed_cert_sha256.as_deref(),
                client_label.as_deref(),
                now_unix_secs,
            ),
            CoreCommand::RejectPcPairing {
                session_id,
                challenge_id,
            } => self.handle_reject_pairing(session_id, challenge_id),
            CoreCommand::ListPcSessions { session_id } => {
                let expired = self.auth.sweep_expired(now_unix_secs);
                let sessions = self.auth.list_active_sessions(now_unix_secs);
                Ok((
                    CoreEvent::PcSessionsListed {
                        session_id,
                        sessions,
                    },
                    expired,
                ))
            }
            CoreCommand::RevokePcSession {
                session_id,
                target_session_id,
            } => self.handle_revoke_pc_session(session_id, target_session_id, now_unix_secs),
            CoreCommand::RevokeAllPcSessions { session_id } => {
                let mut terminated = self.auth.sweep_expired(now_unix_secs);
                let revoked_session_ids = self.auth.revoke_all_sessions();
                terminated.extend(revoked_session_ids.iter().cloned());
                Ok((
                    CoreEvent::AllPcSessionsRevoked {
                        session_id,
                        revoked_session_ids,
                    },
                    terminated,
                ))
            }
            _ => Err(ZeexError::Internal {
                detail: String::from("command is not a phone PC pairing or session command"),
            }),
        }
    }

    fn handle_approve_pairing(
        &mut self,
        session_id: SessionId,
        challenge_id: &str,
        verification_nonce: Option<&str>,
        observed_cert_sha256: Option<&str>,
        client_label: Option<&str>,
        now_unix_secs: u64,
    ) -> Result<(CoreEvent, Vec<SessionId>), ZeexError> {
        let active_leaf = self.controller.tls_manager().leaf_sha256_bytes();
        let details = self
            .auth
            .approve_pairing_challenge(
                challenge_id,
                verification_nonce,
                observed_cert_sha256,
                client_label,
                active_leaf,
                now_unix_secs,
            )
            .map_err(|error| auth_error_to_zeex_error(&error, challenge_id))?;
        Ok((
            CoreEvent::PcPairingApproved {
                session_id,
                challenge_id: details.challenge_id,
                client_label: details.client_label,
                transport_mode: details.transport_mode,
            },
            Vec::new(),
        ))
    }

    fn handle_reject_pairing(
        &mut self,
        session_id: SessionId,
        challenge_id: String,
    ) -> Result<(CoreEvent, Vec<SessionId>), ZeexError> {
        self.auth
            .reject_pairing_challenge(&challenge_id)
            .map_err(|error| auth_error_to_zeex_error(&error, &challenge_id))?;
        Ok((
            CoreEvent::PcPairingRejected {
                session_id,
                challenge_id,
            },
            Vec::new(),
        ))
    }

    fn handle_revoke_pc_session(
        &mut self,
        session_id: SessionId,
        target_session_id: SessionId,
        now_unix_secs: u64,
    ) -> Result<(CoreEvent, Vec<SessionId>), ZeexError> {
        let _ = SessionId::new(target_session_id.as_str())?;
        let mut terminated = self.auth.sweep_expired(now_unix_secs);
        let revoked = self.auth.revoke_session(&target_session_id);
        if revoked {
            terminated.push(target_session_id.clone());
        }
        Ok((
            CoreEvent::PcSessionRevoked {
                session_id,
                target_session_id,
                revoked,
            },
            terminated,
        ))
    }

    pub(crate) fn set_ephemeral_port(&mut self, port: u16) -> Result<(), TransportError> {
        self.controller.set_ephemeral_port(port)
    }
}

pub struct PcAccessServer {
    coordinator: Arc<RwLock<PcAccessCoordinator>>,
    runtime: Arc<RwLock<CoreRuntime>>,
    active_transfers: Arc<ActiveTransferRegistry>,
    ws_hub: Arc<WsSessionHub>,
    listener: Mutex<Option<RunningListener>>,
    discovery_config: Mutex<DiscoveryConfig>,
    discovery: Mutex<Option<RunningDiscovery>>,
    device_name: Mutex<String>,
    instance_id: String,
    response_budget: ResponseMemoryBudget,
    connection_slots: Arc<Semaphore>,
    listing_slot: Arc<Semaphore>,
    thumbnail_slots: Arc<Semaphore>,
    preview_slots: Arc<Semaphore>,
    deferred_persist: Arc<DeferredPersist>,
}

impl fmt::Debug for PcAccessServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PcAccessServer")
            .finish_non_exhaustive()
    }
}

fn generate_instance_id() -> String {
    let mut bytes = [0_u8; 6];
    if getrandom::fill(&mut bytes).is_ok() {
        format!("zeex-{}", crate::auth::encode_hex(&bytes))
    } else {
        format!("zeex-{}", current_unix_secs())
    }
}

impl PcAccessServer {
    #[must_use]
    pub fn new(coordinator: PcAccessCoordinator, mut runtime: CoreRuntime) -> Self {
        for session_id in coordinator.auth().session_ids() {
            let _ = runtime
                .sessions_mut()
                .ensure_session(&session_id, ClientKind::PcNative);
        }
        let active_transfers = runtime.active_transfers();
        let runtime = Arc::new(RwLock::new(runtime));
        let deferred_persist = Arc::new(DeferredPersist::new(Arc::clone(&runtime)));
        Self {
            coordinator: Arc::new(RwLock::new(coordinator)),
            runtime,
            active_transfers,
            ws_hub: Arc::new(WsSessionHub::default()),
            listener: Mutex::new(None),
            discovery_config: Mutex::new(DiscoveryConfig::Disabled),
            discovery: Mutex::new(None),
            device_name: Mutex::new(String::from("ZeEx Phone")),
            instance_id: generate_instance_id(),
            response_budget: ResponseMemoryBudget::default_budget(),
            connection_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS)),
            listing_slot: Arc::new(Semaphore::new(1)),
            thumbnail_slots: Arc::new(Semaphore::new(2)),
            preview_slots: Arc::new(Semaphore::new(2)),
            deferred_persist,
        }
    }

    #[must_use]
    pub fn active_transfers(&self) -> Arc<ActiveTransferRegistry> {
        Arc::clone(&self.active_transfers)
    }

    pub async fn set_discovery_config(&self, config: DiscoveryConfig) {
        *self.discovery_config.lock().await = config;
        if self.is_enabled().await {
            self.restart_discovery().await;
        } else {
            self.stop_discovery().await;
        }
    }

    pub async fn set_device_name(&self, name: impl Into<String>) {
        let sanitized = sanitize_discovery_name(&name.into(), "ZeEx Phone");
        *self.device_name.lock().await = sanitized;
        if self.is_enabled().await {
            self.sync_discovery().await;
        }
    }

    #[must_use]
    pub fn discovery_instance_id(&self) -> &str {
        &self.instance_id
    }

    pub async fn discovery_addr(&self) -> Option<SocketAddr> {
        let slot = self.discovery.lock().await;
        slot.as_ref().map(RunningDiscovery::local_addr)
    }

    #[must_use]
    pub fn max_inflight_response_bytes(&self) -> usize {
        self.response_budget.capacity_bytes()
    }

    #[must_use]
    pub fn inflight_response_bytes_used(&self) -> usize {
        self.response_budget.in_use_bytes()
    }

    pub fn with_state_dir(state_dir: impl Into<PathBuf>) -> Result<Self, ServerError> {
        let state_dir_path = state_dir.into();
        let storage_root = state_dir_path.join("storage");
        fs::create_dir_all(&storage_root).map_err(|source| ServerError::StorageDirInit {
            path: storage_root.clone(),
            source,
        })?;
        Self::with_state_and_storage_dir(state_dir_path, storage_root)
    }

    pub fn with_state_and_storage_dir(
        state_dir: impl Into<PathBuf>,
        storage_root: impl AsRef<Path>,
    ) -> Result<Self, ServerError> {
        let coordinator = PcAccessCoordinator::with_state_dir(state_dir)?;
        let runtime = CoreRuntime::open(storage_root)?;
        Ok(Self::new(coordinator, runtime))
    }

    pub fn with_state_storage_and_auth_config(
        state_dir: impl Into<PathBuf>,
        storage_root: impl AsRef<Path>,
        auth_config: AuthConfig,
    ) -> Result<Self, ServerError> {
        let coordinator =
            PcAccessCoordinator::with_state_dir_and_auth_config(state_dir, auth_config)?;
        let runtime = CoreRuntime::open(storage_root)?;
        Ok(Self::new(coordinator, runtime))
    }

    #[must_use]
    pub fn now_unix_secs() -> u64 {
        current_unix_secs()
    }

    pub async fn settings(&self) -> PcAccessTransportSettings {
        let coordinator = self.coordinator.read().await;
        coordinator.controller().settings().clone()
    }

    pub async fn is_enabled(&self) -> bool {
        let coordinator = self.coordinator.read().await;
        coordinator.controller().is_enabled()
    }

    pub async fn effective_mode(&self) -> TransportSecurityMode {
        let coordinator = self.coordinator.read().await;
        coordinator.controller().effective_mode()
    }

    pub async fn local_addr(&self) -> Option<SocketAddr> {
        let listener = self.listener.lock().await;
        listener.as_ref().map(RunningListener::bind_addr)
    }

    pub async fn ca_cert_der(&self) -> CertificateDer<'static> {
        let coordinator = self.coordinator.read().await;
        coordinator.controller().tls_manager().ca_cert_der().clone()
    }

    pub async fn ca_sha256_fingerprint(&self) -> String {
        let coordinator = self.coordinator.read().await;
        coordinator
            .controller()
            .tls_manager()
            .ca_sha256_fingerprint()
            .to_owned()
    }

    pub async fn leaf_sha256_fingerprint(&self) -> Option<String> {
        let coordinator = self.coordinator.read().await;
        coordinator
            .controller()
            .tls_manager()
            .leaf_sha256_fingerprint()
            .map(ToOwned::to_owned)
    }

    pub async fn leaf_sha256_bytes(&self) -> Option<[u8; 32]> {
        let coordinator = self.coordinator.read().await;
        coordinator.controller().tls_manager().leaf_sha256_bytes()
    }

    pub async fn perimeter_policy(&self) -> Result<PerimeterPolicy, ServerError> {
        let coordinator = self.coordinator.read().await;
        coordinator
            .controller()
            .perimeter_policy()
            .map_err(ServerError::from)
    }

    pub async fn authenticate_bearer(
        &self,
        bearer_token: &str,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        let coordinator = self.coordinator.read().await;
        coordinator.authenticate_bearer(bearer_token, now_unix_secs)
    }

    pub async fn with_auth<R>(&self, f: impl FnOnce(&PcAuthManager) -> R) -> R {
        let coordinator = self.coordinator.read().await;
        f(coordinator.auth())
    }

    pub async fn with_auth_mut<R>(&self, f: impl FnOnce(&mut PcAuthManager) -> R) -> R {
        let (result, removed) = {
            let mut coordinator = self.coordinator.write().await;
            let before = coordinator.auth().session_ids();
            let result = f(coordinator.auth_mut());
            let after = coordinator.auth().session_ids();
            let added: Vec<SessionId> = after
                .iter()
                .filter(|id| !before.contains(id))
                .cloned()
                .collect();
            let removed: Vec<SessionId> = before
                .into_iter()
                .filter(|id| !after.contains(id))
                .collect();
            if !added.is_empty() {
                let mut runtime = self.runtime.write().await;
                for session_id in &added {
                    let _ = runtime
                        .sessions_mut()
                        .ensure_session(session_id, ClientKind::PcNative);
                }
            }
            (result, removed)
        };
        self.cleanup_terminated_sessions(&removed, WsCloseReason::Revoked)
            .await;
        result
    }

    pub async fn revoke_session(&self, session_id: &SessionId) -> bool {
        let revoked = {
            let mut coordinator = self.coordinator.write().await;
            coordinator.auth_mut().revoke_session(session_id)
        };
        self.cleanup_terminated_sessions(std::slice::from_ref(session_id), WsCloseReason::Revoked)
            .await;
        revoked
    }

    pub async fn revoke_all_sessions(&self) -> Vec<SessionId> {
        let revoked = {
            let mut coordinator = self.coordinator.write().await;
            coordinator.auth_mut().revoke_all_sessions()
        };
        self.cleanup_terminated_sessions(&revoked, WsCloseReason::Revoked)
            .await;
        let mut runtime = self.runtime.write().await;
        let _ = runtime.close_sessions_by_kind(ClientKind::PcNative);
        revoked
    }

    pub async fn with_runtime<R>(&self, f: impl FnOnce(&CoreRuntime) -> R) -> R {
        let runtime = self.runtime.read().await;
        f(&runtime)
    }

    pub async fn with_runtime_mut<R>(&self, f: impl FnOnce(&mut CoreRuntime) -> R) -> R {
        let mut runtime = self.runtime.write().await;
        let result = f(&mut runtime);
        self.ws_hub.runtime_changed();
        result
    }

    pub async fn sync_volumes(
        &self,
        specs: Vec<MountedVolumeSpec>,
    ) -> Result<VolumeSyncDiff, ZeexError> {
        self.with_runtime_mut(|runtime| runtime.sync_volumes(specs))
            .await
    }

    pub async fn prune_orphaned_thumbnails_batch(
        &self,
        max_paths: usize,
    ) -> Result<zeex_core::OrphanPruneReport, ZeexError> {
        let (engine, volumes) = {
            let runtime = self.runtime.read().await;
            (runtime.image_engine_arc(), runtime.volumes().clone())
        };
        tokio::task::spawn_blocking(move || {
            engine.prune_orphaned_thumbnails_batch(&volumes, max_paths)
        })
        .await
        .map_err(|_| ZeexError::Internal {
            detail: String::from("thumbnail orphan prune worker stopped"),
        })?
    }

    #[must_use]
    pub fn spawn_thumbnail_orphan_sweeper(
        &self,
        handle: &tokio::runtime::Handle,
        notify: Arc<tokio::sync::Notify>,
    ) -> tokio::task::AbortHandle {
        let runtime = Arc::clone(&self.runtime);
        let task = handle.spawn(async move {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            loop {
                loop {
                    let (engine, volumes) = {
                        let guard = runtime.read().await;
                        (guard.image_engine_arc(), guard.volumes().clone())
                    };
                    let report = tokio::task::spawn_blocking(move || {
                        engine.prune_orphaned_thumbnails_batch(
                            &volumes,
                            zeex_core::DEFAULT_ORPHAN_CHECK_BATCH_SIZE,
                        )
                    })
                    .await;
                    let has_more = report
                        .ok()
                        .and_then(Result::ok)
                        .is_some_and(|item| item.has_more);
                    if !has_more {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                tokio::select! {
                    () = notify.notified() => {}
                    () = tokio::time::sleep(Duration::from_secs(300)) => {}
                }
            }
        });
        task.abort_handle()
    }

    pub fn schedule_deferred_persist(&self) {
        self.deferred_persist.schedule();
    }

    pub async fn persist_runtime_state(&self) -> Result<(), ZeexError> {
        self.deferred_persist.flush_now().await
    }

    pub async fn sweep_expired_sessions(&self) -> Vec<SessionId> {
        let state = self.app_state();
        sweep_and_cleanup_expired(&state, current_unix_secs()).await
    }

    pub async fn execute_phone_command(
        &self,
        command: CoreCommand,
    ) -> Result<CoreEvent, ZeexError> {
        if let Some(id) = command.session_id() {
            let mut runtime = self.runtime.write().await;
            let sessions = runtime.sessions_mut();
            sessions.ensure_session(id, ClientKind::Android)?;
            if sessions.client_kind(id)? != ClientKind::Android {
                return Err(ZeexError::PermissionDenied {
                    path: id.as_str().to_owned(),
                });
            }
        }

        if command.is_phone_pc_management() {
            let now = current_unix_secs();
            let (event, terminated_sessions) = {
                let mut coordinator = self.coordinator.write().await;
                coordinator.execute_phone_auth_command(command, now)?
            };
            self.cleanup_terminated_sessions(&terminated_sessions, WsCloseReason::Revoked)
                .await;
            return Ok(event);
        }

        let command = match self
            .app_state()
            .try_dispatch_phone_transfer(command)
            .await?
        {
            Ok(event) => return Ok(event),
            Err(remaining) => remaining,
        };
        self.dispatch_phone_runtime_command(command).await
    }

    async fn dispatch_phone_runtime_command(
        &self,
        command: CoreCommand,
    ) -> Result<CoreEvent, ZeexError> {
        match command {
            CoreCommand::UpdatePcAccessTransport {
                session_id,
                settings,
            } => {
                let _ = self
                    .update_settings(settings.clone())
                    .await
                    .map_err(server_error_to_zeex_error)?;
                let mut runtime = self.runtime.write().await;
                runtime.execute(CoreCommand::UpdatePcAccessTransport {
                    session_id,
                    settings,
                })
            }
            CoreCommand::ResetPcAccessTransport { session_id } => {
                let _ = self
                    .reset_to_secure_default()
                    .await
                    .map_err(server_error_to_zeex_error)?;
                let mut runtime = self.runtime.write().await;
                runtime.execute(CoreCommand::ResetPcAccessTransport { session_id })
            }
            CoreCommand::ListDirectoryRange {
                session_id,
                tab_id,
                path,
                range,
            } => {
                let (result, _permit) = self
                    .app_state()
                    .run_listing(session_id, tab_id, path, range)
                    .await?;
                self.runtime
                    .write()
                    .await
                    .sessions_mut()
                    .finish_directory_read(result)
            }
            CoreCommand::InspectDirectoryEntries {
                session_id,
                tab_id,
                paths,
            } => {
                let (result, _permit) = self
                    .app_state()
                    .run_entry_inspection(session_id, tab_id, paths)
                    .await?;
                self.runtime.write().await.finish_entry_inspection(result)
            }
            CoreCommand::LoadEntryThumbnail {
                session_id,
                tab_id,
                path,
                max_size,
            } => {
                let (event, _permit) = self
                    .app_state()
                    .run_entry_thumbnail(session_id, tab_id, path, max_size)
                    .await?;
                Ok(event)
            }
            CoreCommand::GetThumbnailDiskCacheStatus { session_id } => {
                self.app_state()
                    .run_thumbnail_disk_cache_status(session_id)
                    .await
            }
            CoreCommand::UpdateThumbnailDiskCacheSettings {
                session_id,
                settings,
            } => {
                self.app_state()
                    .run_thumbnail_disk_cache_update(session_id, settings)
                    .await
            }
            CoreCommand::ClearThumbnailDiskCache { session_id } => {
                self.app_state()
                    .run_thumbnail_disk_cache_clear(session_id)
                    .await
            }
            CoreCommand::EmptyTrash { session_id } => {
                let completion = self.app_state().run_empty_trash(session_id).await?;
                let (event, should_persist) = self
                    .with_runtime_mut(|runtime| {
                        let event = runtime.finish_empty_trash(completion)?;
                        Ok::<_, ZeexError>((event, runtime.has_state_dir()))
                    })
                    .await?;
                if should_persist {
                    self.schedule_deferred_persist();
                }
                Ok(event)
            }
            other => self.dispatch_phone_image_or_other_command(other).await,
        }
    }

    async fn dispatch_phone_image_or_other_command(
        &self,
        command: CoreCommand,
    ) -> Result<CoreEvent, ZeexError> {
        let command = match self
            .app_state()
            .try_dispatch_phone_transfer(command)
            .await?
        {
            Ok(event) => return Ok(event),
            Err(remaining) => remaining,
        };
        match command {
            CoreCommand::LoadImagePreview {
                session_id,
                path,
                request,
            } => {
                let (event, _permit) = self
                    .app_state()
                    .run_image_preview(session_id, path, request)
                    .await?;
                Ok(event)
            }
            CoreCommand::LoadImageAnimation {
                session_id,
                path,
                request,
                reduced_motion,
            } => {
                let (event, _permit) = self
                    .app_state()
                    .run_image_animation(session_id, path, request, reduced_motion)
                    .await?;
                Ok(event)
            }
            CoreCommand::StepImageSibling {
                session_id,
                current_path,
                direction,
            } => {
                let (target_path, siblings, needs_persist) = self
                    .with_runtime_mut(|runtime| {
                        runtime.step_image_sibling_deferred_persist(
                            &session_id,
                            &current_path,
                            direction,
                            1,
                        )
                    })
                    .await?;
                if needs_persist {
                    self.schedule_deferred_persist();
                }
                Ok(CoreEvent::ImageSiblingStepped {
                    session_id,
                    target_path,
                    siblings,
                })
            }
            other => {
                self.with_runtime_mut(|runtime| runtime.execute(other))
                    .await
            }
        }
    }

    pub async fn enable(
        &self,
        network: NetworkIdentity,
    ) -> Result<TransportTransition, ServerError> {
        let mut listener_slot = self.listener.lock().await;
        network.validate()?;

        let (target_addr, previous_mode, previous_policy) = {
            let coordinator = self.coordinator.read().await;
            let settings = coordinator.controller().settings();
            settings.validate().map_err(TransportError::from)?;
            let _ = PerimeterPolicy::from_settings_with_local_ips(settings, &network.local_ips)
                .map_err(TransportError::from)?;
            let target_addr = resolve_bind_addr(settings)?;
            let previous_mode = coordinator.controller().effective_mode();
            let previous_policy = coordinator.controller().perimeter_policy().ok();
            (target_addr, previous_mode, previous_policy)
        };

        let existing_matches = listener_slot
            .as_ref()
            .is_some_and(|running| running.bind_addr() == target_addr);
        let prebound_listener = if existing_matches {
            None
        } else {
            Some(bind_tcp_listener(target_addr).await?)
        };

        let (transition, tls_acceptor, perimeter) = {
            let mut coordinator = self.coordinator.write().await;
            let transition = coordinator.enable(network)?;
            let tls_acceptor = extract_tls_acceptor(coordinator.controller())?;
            let perimeter = coordinator.controller().perimeter_policy()?;
            (transition, tls_acceptor, perimeter)
        };

        self.cleanup_terminated_sessions(
            &transition.revoked_http_session_ids,
            WsCloseReason::Revoked,
        )
        .await;

        if existing_matches {
            if let Some(running) = listener_slot.as_mut() {
                let drain_previous = transition.revoked_http_sessions
                    || transition.certificate_reissued
                    || previous_mode != transition.effective_mode
                    || previous_policy.as_ref() != Some(&perimeter);
                running
                    .reconfigure(
                        transition.effective_mode,
                        tls_acceptor,
                        perimeter,
                        drain_previous,
                    )
                    .await;
            }
        } else {
            if let Some(old_listener) = listener_slot.take() {
                old_listener.stop().await;
            }
            if let Some(tcp_listener) = prebound_listener {
                let running = self.spawn_listener(
                    tcp_listener,
                    transition.effective_mode,
                    tls_acceptor,
                    perimeter,
                )?;
                *listener_slot = Some(running);
            }
        }
        drop(listener_slot);
        self.sync_discovery().await;

        Ok(transition)
    }

    pub async fn enable_with_ephemeral_port(
        &self,
        network: NetworkIdentity,
    ) -> Result<TransportTransition, ServerError> {
        let mut listener_slot = self.listener.lock().await;
        network.validate()?;

        let bind_ip = {
            let coordinator = self.coordinator.read().await;
            resolve_bind_ip(&coordinator.controller().settings().bind_host)?
        };

        if let Some(old_listener) = listener_slot.take() {
            old_listener.stop().await;
        }

        let probe_addr = SocketAddr::new(bind_ip, 0);
        let tcp_listener = bind_tcp_listener(probe_addr).await?;
        let bound_port = tcp_listener
            .local_addr()
            .map_err(|source| ServerError::Bind {
                addr: probe_addr,
                source,
            })?
            .port();

        let (transition, tls_acceptor, perimeter) = {
            let mut coordinator = self.coordinator.write().await;
            let previous_port = coordinator.controller().settings().port;
            coordinator.set_ephemeral_port(bound_port)?;
            let transition = match coordinator.enable(network) {
                Ok(transition) => transition,
                Err(error) => {
                    let _ = coordinator.set_ephemeral_port(previous_port);
                    return Err(ServerError::from(error));
                }
            };
            let tls_acceptor = extract_tls_acceptor(coordinator.controller())?;
            let perimeter = coordinator.controller().perimeter_policy()?;
            (transition, tls_acceptor, perimeter)
        };

        self.cleanup_terminated_sessions(
            &transition.revoked_http_session_ids,
            WsCloseReason::Revoked,
        )
        .await;

        let running = self.spawn_listener(
            tcp_listener,
            transition.effective_mode,
            tls_acceptor,
            perimeter,
        )?;
        *listener_slot = Some(running);
        drop(listener_slot);
        self.sync_discovery().await;

        Ok(transition)
    }

    pub async fn disable(&self) -> TransportTransition {
        self.stop_discovery().await;
        let mut listener_slot = self.listener.lock().await;
        let (transition, remaining_revoked) = {
            let mut coordinator = self.coordinator.write().await;
            let transition = coordinator.disable();
            coordinator.auth_mut().cancel_pairing();
            let remaining_revoked = coordinator.auth_mut().revoke_all_sessions();
            (transition, remaining_revoked)
        };
        self.cleanup_terminated_sessions(
            &transition.revoked_http_session_ids,
            WsCloseReason::Revoked,
        )
        .await;
        self.cleanup_terminated_sessions(&remaining_revoked, WsCloseReason::ServerStopped)
            .await;
        self.ws_hub.close_all(WsCloseReason::ServerStopped).await;
        self.deferred_persist.cancel();
        {
            let mut runtime = self.runtime.write().await;
            let _ = runtime.close_sessions_by_kind(ClientKind::PcNative);
            let _ = runtime.persist_if_configured();
        }
        if let Some(running) = listener_slot.take() {
            running.stop().await;
        }
        transition
    }

    pub async fn update_settings(
        &self,
        new_settings: PcAccessTransportSettings,
    ) -> Result<TransportTransition, ServerError> {
        let mut listener_slot = self.listener.lock().await;

        let (is_enabled, previous_mode, previous_policy, target_addr) = {
            let coordinator = self.coordinator.read().await;
            new_settings.validate().map_err(TransportError::from)?;
            let local_ips = coordinator
                .controller()
                .active_network()
                .map_or(&[][..], |network| network.local_ips.as_slice());
            let _ = PerimeterPolicy::from_settings_with_local_ips(&new_settings, local_ips)
                .map_err(TransportError::from)?;
            let target_addr = resolve_bind_addr(&new_settings)?;
            (
                coordinator.controller().is_enabled(),
                coordinator.controller().effective_mode(),
                coordinator.controller().perimeter_policy().ok(),
                target_addr,
            )
        };

        let needs_rebind = is_enabled
            && listener_slot
                .as_ref()
                .is_none_or(|running| running.bind_addr() != target_addr);
        let prebound_listener = if needs_rebind {
            Some(bind_tcp_listener(target_addr).await?)
        } else {
            None
        };

        let (transition, tls_acceptor, perimeter) = {
            let mut coordinator = self.coordinator.write().await;
            let transition = coordinator.update_settings(new_settings)?;
            let tls_acceptor = if transition.enabled {
                extract_tls_acceptor(coordinator.controller())?
            } else {
                None
            };
            let perimeter = coordinator.controller().perimeter_policy()?;
            (transition, tls_acceptor, perimeter)
        };

        self.cleanup_terminated_sessions(
            &transition.revoked_http_session_ids,
            WsCloseReason::Revoked,
        )
        .await;

        if transition.enabled {
            if needs_rebind {
                if let Some(old_listener) = listener_slot.take() {
                    old_listener.stop().await;
                }
                if let Some(tcp_listener) = prebound_listener {
                    let running = self.spawn_listener(
                        tcp_listener,
                        transition.effective_mode,
                        tls_acceptor,
                        perimeter,
                    )?;
                    *listener_slot = Some(running);
                }
            } else if let Some(running) = listener_slot.as_mut() {
                let drain_previous = transition.revoked_http_sessions
                    || transition.certificate_reissued
                    || previous_mode != transition.effective_mode
                    || previous_policy.as_ref() != Some(&perimeter);
                running
                    .reconfigure(
                        transition.effective_mode,
                        tls_acceptor,
                        perimeter,
                        drain_previous,
                    )
                    .await;
            }
        }
        drop(listener_slot);
        if transition.enabled {
            self.sync_discovery().await;
        }

        Ok(transition)
    }

    pub async fn reset_to_secure_default(&self) -> Result<TransportTransition, ServerError> {
        self.update_settings(PcAccessTransportSettings::secure_default())
            .await
    }

    pub async fn on_network_changed(
        &self,
        new_network: NetworkIdentity,
    ) -> Result<TransportTransition, ServerError> {
        let mut listener_slot = self.listener.lock().await;

        let (previous_mode, previous_policy) = {
            let coordinator = self.coordinator.read().await;
            (
                coordinator.controller().effective_mode(),
                coordinator.controller().perimeter_policy().ok(),
            )
        };

        let (transition, tls_acceptor, perimeter) = {
            let mut coordinator = self.coordinator.write().await;
            let transition = coordinator.on_network_changed(new_network)?;
            let tls_acceptor = if transition.enabled {
                extract_tls_acceptor(coordinator.controller())?
            } else {
                None
            };
            let perimeter = coordinator.controller().perimeter_policy()?;
            (transition, tls_acceptor, perimeter)
        };

        self.cleanup_terminated_sessions(
            &transition.revoked_http_session_ids,
            WsCloseReason::Revoked,
        )
        .await;

        if transition.enabled
            && let Some(running) = listener_slot.as_mut()
        {
            let drain_previous = transition.revoked_http_sessions
                || transition.certificate_reissued
                || previous_mode != transition.effective_mode
                || previous_policy.as_ref() != Some(&perimeter);
            running
                .reconfigure(
                    transition.effective_mode,
                    tls_acceptor,
                    perimeter,
                    drain_previous,
                )
                .await;
        }
        drop(listener_slot);
        if transition.enabled {
            self.sync_discovery().await;
        }

        Ok(transition)
    }

    async fn build_advertisement(&self) -> Option<DiscoveryAdvertisement> {
        let bound = self.local_addr().await?;
        let mode = {
            let coordinator = self.coordinator.read().await;
            if !coordinator.controller().is_enabled() {
                return None;
            }
            coordinator.controller().effective_mode()
        };
        let device_name = self.device_name.lock().await.clone();
        Some(DiscoveryAdvertisement {
            instance_id: self.instance_id.clone(),
            device_name,
            transport_mode: mode,
            port: bound.port(),
            addresses: vec![bound.ip()],
        })
    }

    async fn sync_discovery(&self) {
        let config = *self.discovery_config.lock().await;
        if config == DiscoveryConfig::Disabled {
            self.stop_discovery().await;
            return;
        }
        let Some(ad) = self.build_advertisement().await else {
            self.stop_discovery().await;
            return;
        };
        let mut slot = self.discovery.lock().await;
        if let Some(running) = slot.as_ref() {
            running.update(ad).await;
        } else {
            *slot = RunningDiscovery::start(config, ad).await;
        }
    }

    async fn restart_discovery(&self) {
        self.stop_discovery().await;
        self.sync_discovery().await;
    }

    async fn stop_discovery(&self) {
        let existing = self.discovery.lock().await.take();
        if let Some(running) = existing {
            running.stop().await;
        }
    }

    async fn cleanup_terminated_sessions(&self, session_ids: &[SessionId], reason: WsCloseReason) {
        if session_ids.is_empty() {
            return;
        }
        self.ws_hub.close_sessions(session_ids, reason).await;
        let mut runtime = self.runtime.write().await;
        let _ = runtime.destroy_sessions(session_ids);
    }

    fn app_state(&self) -> AppState {
        AppState {
            coordinator: Arc::clone(&self.coordinator),
            runtime: Arc::clone(&self.runtime),
            active_transfers: Arc::clone(&self.active_transfers),
            ws_hub: Arc::clone(&self.ws_hub),
            response_budget: self.response_budget.clone(),
            listing_slot: self.listing_slot.clone(),
            thumbnail_slots: self.thumbnail_slots.clone(),
            preview_slots: self.preview_slots.clone(),
            deferred_persist: Arc::clone(&self.deferred_persist),
        }
    }

    fn spawn_reaper_task(&self) -> JoinHandle<()> {
        let state = self.app_state();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(EXPIRED_SESSION_REAPER_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let _ = sweep_and_cleanup_expired(&state, current_unix_secs()).await;
            }
        })
    }

    fn spawn_listener(
        &self,
        tcp_listener: TcpListener,
        mode: TransportSecurityMode,
        tls_acceptor: Option<TlsAcceptor>,
        perimeter: PerimeterPolicy,
    ) -> Result<RunningListener, ServerError> {
        let addr = tcp_listener
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0));
        let router = build_router(self.app_state());
        let reaper_task = self.spawn_reaper_task();
        let config = LiveTransportConfig {
            generation: 1,
            mode,
            tls_acceptor,
            perimeter,
            connections: Arc::new(ConnectionGroup::new()),
        };
        RunningListener::spawn(
            tcp_listener,
            config,
            router,
            Arc::clone(&self.connection_slots),
            reaper_task,
        )
        .map_err(|source| ServerError::Bind { addr, source })
    }
}

#[must_use]
pub fn auth_error_to_zeex_error(error: &AuthError, resource: &str) -> ZeexError {
    match error {
        AuthError::InvalidConfig { field, reason } | AuthError::InvalidInput { field, reason } => {
            ZeexError::InvalidIdentifier {
                field: field.clone(),
                reason: reason.clone(),
            }
        }
        AuthError::ChallengeNotFound => ZeexError::NotFound {
            path: resource.to_owned(),
        },
        AuthError::ChallengeExpired | AuthError::ChallengeAlreadyFinalized => {
            ZeexError::InvalidIdentifier {
                field: String::from("challengeId"),
                reason: error.to_string(),
            }
        }
        AuthError::ChallengeVerificationFailed
        | AuthError::InvalidClaimSecret
        | AuthError::CertificateMismatch
        | AuthError::CertificateCommitmentMismatch
        | AuthError::UnauthorizedSession
        | AuthError::SessionAlreadyBound
        | AuthError::SessionWsNotBound
        | AuthError::InvalidWsBinding
        | AuthError::WsConnectionMismatch
        | AuthError::InvalidDownloadToken
        | AuthError::DownloadTargetMismatch => ZeexError::PermissionDenied {
            path: resource.to_owned(),
        },
        AuthError::RateLimited { .. }
        | AuthError::TooManyPendingChallenges { .. }
        | AuthError::TooManyActiveSessions { .. }
        | AuthError::TooManyDownloadTokens { .. }
        | AuthError::EntropyUnavailable { .. } => ZeexError::Internal {
            detail: error.to_string(),
        },
    }
}

#[must_use]
pub fn server_error_to_zeex_error(error: ServerError) -> ZeexError {
    match error {
        ServerError::Core(core_error)
        | ServerError::Transport(TransportError::Core(core_error)) => core_error,
        ServerError::Transport(other) => ZeexError::TransportSecurityViolation {
            mode: TransportSecurityMode::Tls,
            reason: other.to_string(),
        },
        ServerError::Auth(auth_error) => auth_error_to_zeex_error(&auth_error, "pc_access"),
        ServerError::StorageDirInit { .. }
        | ServerError::Bind { .. }
        | ServerError::MissingTlsConfig => ZeexError::Internal {
            detail: error.to_string(),
        },
    }
}

fn resolve_bind_ip(bind_host: &str) -> Result<IpAddr, TransportError> {
    match validate_bind_host(bind_host)? {
        LocalBindHost::Localhost => Ok(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        LocalBindHost::Ip(ip) => Ok(ip),
    }
}

fn resolve_bind_addr(settings: &PcAccessTransportSettings) -> Result<SocketAddr, TransportError> {
    let ip = resolve_bind_ip(&settings.bind_host)?;
    Ok(SocketAddr::new(ip, settings.port))
}

async fn bind_tcp_listener(addr: SocketAddr) -> Result<TcpListener, ServerError> {
    TcpListener::bind(addr)
        .await
        .map_err(|source| ServerError::Bind { addr, source })
}

fn extract_tls_acceptor(
    controller: &TransportController,
) -> Result<Option<TlsAcceptor>, ServerError> {
    if controller.effective_mode() == TransportSecurityMode::Tls {
        let server_config = controller
            .server_config()
            .ok_or(ServerError::MissingTlsConfig)?;
        Ok(Some(TlsAcceptor::from(server_config)))
    } else {
        Ok(None)
    }
}
