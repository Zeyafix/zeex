mod budget;
mod guard;
mod listener;
mod router;

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls_pki_types::CertificateDer;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, RwLock, Semaphore};
use tokio_rustls::TlsAcceptor;
use zeex_core::{
    ClientKind, CoreRuntime, PcAccessTransportSettings, SessionId, TransportSecurityMode, ZeexError,
};

use crate::auth::{AuthError, PcAuthManager, PcSessionSummary};
use crate::server::budget::ResponseMemoryBudget;
use crate::server::guard::current_unix_secs;
use crate::server::listener::{ConnectionGroup, LiveTransportConfig, RunningListener};
use crate::server::router::{AppState, build_router};
use crate::transport::{
    LocalBindHost, NetworkIdentity, PerimeterPolicy, TransportController, TransportError,
    TransportTransition, validate_bind_host,
};

pub use budget::{MAX_CONCURRENT_CONNECTIONS, MAX_INFLIGHT_RESPONSE_BYTES};
pub use guard::ApiErrorResponse;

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

    pub fn authenticate_bearer(
        &self,
        bearer_token: &str,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        self.auth.authenticate_bearer(bearer_token, now_unix_secs)
    }

    pub fn authenticate_for_transport(
        &self,
        bearer_token: &str,
        transport_mode: TransportSecurityMode,
        now_unix_secs: u64,
    ) -> Result<PcSessionSummary, AuthError> {
        let summary = self.auth.authenticate_bearer(bearer_token, now_unix_secs)?;
        if summary.transport_mode != transport_mode {
            return Err(AuthError::UnauthorizedSession);
        }
        Ok(summary)
    }

    pub(crate) fn set_ephemeral_port(&mut self, port: u16) -> Result<(), TransportError> {
        self.controller.set_ephemeral_port(port)
    }
}

pub struct PcAccessServer {
    coordinator: Arc<RwLock<PcAccessCoordinator>>,
    runtime: Arc<RwLock<CoreRuntime>>,
    listener: Mutex<Option<RunningListener>>,
    response_budget: ResponseMemoryBudget,
    connection_slots: Arc<Semaphore>,
}

impl fmt::Debug for PcAccessServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PcAccessServer")
            .finish_non_exhaustive()
    }
}

impl PcAccessServer {
    #[must_use]
    pub fn new(coordinator: PcAccessCoordinator, mut runtime: CoreRuntime) -> Self {
        for session_id in coordinator.auth().tracked_session_ids() {
            let _ = runtime
                .sessions_mut()
                .ensure_session(&session_id, ClientKind::PcWeb);
        }
        Self {
            coordinator: Arc::new(RwLock::new(coordinator)),
            runtime: Arc::new(RwLock::new(runtime)),
            listener: Mutex::new(None),
            response_budget: ResponseMemoryBudget::default_budget(),
            connection_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_CONNECTIONS)),
        }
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
        let mut coordinator = self.coordinator.write().await;
        let before_ids: BTreeSet<String> = coordinator
            .auth()
            .tracked_session_ids()
            .into_iter()
            .map(SessionId::into_inner)
            .collect();
        let result = f(coordinator.auth_mut());
        let after_sessions = coordinator.auth().tracked_session_ids();
        let after_ids: BTreeSet<String> = after_sessions
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();

        let added: Vec<SessionId> = after_sessions
            .into_iter()
            .filter(|id| !before_ids.contains(id.as_str()))
            .collect();
        let removed: Vec<SessionId> = before_ids
            .into_iter()
            .filter(|id| !after_ids.contains(id))
            .filter_map(|id| SessionId::new(id).ok())
            .collect();

        if !added.is_empty() || !removed.is_empty() {
            let mut runtime = self.runtime.write().await;
            for session_id in &added {
                let _ = runtime
                    .sessions_mut()
                    .ensure_session(session_id, ClientKind::PcWeb);
            }
            for session_id in &removed {
                let _ = runtime.close_session(session_id);
            }
        }
        result
    }

    pub async fn revoke_session(&self, session_id: &SessionId) -> bool {
        let mut coordinator = self.coordinator.write().await;
        let revoked = coordinator.auth_mut().revoke_session(session_id);
        let mut runtime = self.runtime.write().await;
        let _ = runtime.close_session(session_id);
        revoked
    }

    pub async fn revoke_all_sessions(&self) -> Vec<SessionId> {
        let mut coordinator = self.coordinator.write().await;
        let revoked = coordinator.auth_mut().revoke_all_sessions();
        let mut runtime = self.runtime.write().await;
        for session_id in &revoked {
            let _ = runtime.close_session(session_id);
        }
        let _ = runtime.close_sessions_by_kind(ClientKind::PcWeb);
        revoked
    }

    pub async fn sweep_expired_sessions(&self, now_unix_secs: u64) -> Vec<SessionId> {
        let mut coordinator = self.coordinator.write().await;
        let expired = coordinator.auth_mut().sweep_expired(now_unix_secs);
        if !expired.is_empty() {
            let mut runtime = self.runtime.write().await;
            for session_id in &expired {
                let _ = runtime.close_session(session_id);
            }
        }
        expired
    }

    pub async fn with_runtime<R>(&self, f: impl FnOnce(&CoreRuntime) -> R) -> R {
        let runtime = self.runtime.read().await;
        f(&runtime)
    }

    pub async fn with_runtime_mut<R>(&self, f: impl FnOnce(&mut CoreRuntime) -> R) -> R {
        let mut runtime = self.runtime.write().await;
        f(&mut runtime)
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
            if !transition.revoked_http_session_ids.is_empty() {
                let mut runtime = self.runtime.write().await;
                for session_id in &transition.revoked_http_session_ids {
                    let _ = runtime.close_session(session_id);
                }
            }
            (transition, tls_acceptor, perimeter)
        };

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
            if !transition.revoked_http_session_ids.is_empty() {
                let mut runtime = self.runtime.write().await;
                for session_id in &transition.revoked_http_session_ids {
                    let _ = runtime.close_session(session_id);
                }
            }
            (transition, tls_acceptor, perimeter)
        };

        let running = self.spawn_listener(
            tcp_listener,
            transition.effective_mode,
            tls_acceptor,
            perimeter,
        )?;
        *listener_slot = Some(running);

        Ok(transition)
    }

    pub async fn disable(&self) -> TransportTransition {
        let mut listener_slot = self.listener.lock().await;
        let transition = {
            let mut coordinator = self.coordinator.write().await;
            let transition = coordinator.disable();
            let remaining_revoked = coordinator.auth_mut().revoke_all_sessions();
            let mut runtime = self.runtime.write().await;
            for session_id in &transition.revoked_http_session_ids {
                let _ = runtime.close_session(session_id);
            }
            for session_id in &remaining_revoked {
                let _ = runtime.close_session(session_id);
            }
            let _ = runtime.close_sessions_by_kind(ClientKind::PcWeb);
            transition
        };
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
            if !transition.revoked_http_session_ids.is_empty() {
                let mut runtime = self.runtime.write().await;
                for session_id in &transition.revoked_http_session_ids {
                    let _ = runtime.close_session(session_id);
                }
            }
            (transition, tls_acceptor, perimeter)
        };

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
            if !transition.revoked_http_session_ids.is_empty() {
                let mut runtime = self.runtime.write().await;
                for session_id in &transition.revoked_http_session_ids {
                    let _ = runtime.close_session(session_id);
                }
            }
            (transition, tls_acceptor, perimeter)
        };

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

        Ok(transition)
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
        let router = build_router(AppState {
            coordinator: Arc::clone(&self.coordinator),
            runtime: Arc::clone(&self.runtime),
            response_budget: self.response_budget.clone(),
        });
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
        )
        .map_err(|source| ServerError::Bind { addr, source })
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
