use std::net::IpAddr;
use std::path::Path;

use serde_json::{Value, json};
use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, CoreRuntime, SessionId, TransportSecurityMode, ZeexError,
};
use zeex_server::server::{PcAccessCoordinator, PcAccessServer, server_error_to_zeex_error};
use zeex_server::transport::NetworkIdentity;
use zeex_ui::FolderView;

pub(crate) struct Phone {
    pub(crate) server: PcAccessServer,
    pub(crate) session: SessionId,
    network: Option<NetworkIdentity>,
}

pub(crate) fn internal(error: &str) -> ZeexError {
    ZeexError::Internal {
        detail: error.to_owned(),
    }
}

impl Phone {
    pub(crate) fn open(state: &Path, storage: &Path) -> Result<Self, ZeexError> {
        let mut runtime = CoreRuntime::open(storage)?;
        let session = SessionId::new("android-main")?;
        runtime
            .sessions_mut()
            .create_session(session.clone(), ClientKind::Android)?;
        let coordinator = PcAccessCoordinator::with_state_dir(state)
            .map_err(|e| server_error_to_zeex_error(e.into()))?;
        Ok(Self {
            server: PcAccessServer::new(coordinator, runtime),
            session,
            network: None,
        })
    }

    pub(crate) async fn execute(&self, command: CoreCommand) -> Result<CoreEvent, ZeexError> {
        if command.session_id().is_some_and(|id| id != &self.session) {
            return Err(ZeexError::PermissionDenied {
                path: "session".into(),
            });
        }
        if matches!(
            command,
            CoreCommand::IssuePcPairingCode { .. } | CoreCommand::ApprovePcQrPairing { .. }
        ) && !self.server.is_enabled().await
        {
            return Err(ZeexError::PermissionDenied {
                path: "pc_access".into(),
            });
        }
        self.server.execute_phone_command(command).await
    }

    pub(crate) async fn folder(
        &self,
        first: u32,
        visible: u32,
        revision: Option<String>,
    ) -> Result<Value, ZeexError> {
        let snapshot = self
            .server
            .with_runtime(|core| core.sessions().session_snapshot(&self.session))
            .await?;
        let view = FolderView::new(&snapshot).ok_or_else(|| internal("missing tab"))?;
        let request = view.viewport(first, visible, revision);
        let response = self.execute(request.clone()).await?;
        let window = view
            .page(&request, &response)
            .ok_or_else(|| internal("invalid folder page"))?
            .present();
        let rows = window
            .rows
            .iter()
            .map(|row| json!({"entry":row,"actions":row.semantics()}))
            .collect::<Vec<_>>();
        Ok(json!({
            "path": window.path,
            "revision": window.revision,
            "total": window.total,
            "offset": window.offset,
            "selected": window.selected,
            "actions": window.actions,
            "rows": rows,
        }))
    }

    pub(crate) async fn changed(&self) -> Result<bool, ZeexError> {
        self.server
            .with_runtime_mut(|core| {
                Ok(!core.sessions_mut().drain_events(&self.session)?.is_empty())
            })
            .await
    }

    pub(crate) async fn status(&self) -> Value {
        let settings = self.server.settings().await;
        let tls = settings.security_mode == TransportSecurityMode::Tls;
        let scheme = if tls { "https" } else { "http" };
        let url = self
            .server
            .local_addr()
            .await
            .map(|addr| format!("{scheme}://{addr}"));
        let (count, pairing_code_active) = self
            .server
            .with_auth(|auth| {
                let now = PcAccessServer::now_unix_secs();
                (
                    auth.list_active_sessions(now).len(),
                    auth.has_active_pairing_code(now),
                )
            })
            .await;
        json!({
            "url": url,
            "sessions": count,
            "pairingCodeActive": pairing_code_active,
            "settings": settings,
            "fingerprint": if tls { self.server.leaf_sha256_fingerprint().await } else { None },
        })
    }

    pub(crate) async fn disable(&mut self) {
        self.network = None;
        self.server.disable().await;
    }

    pub(crate) async fn network(
        &mut self,
        key: String,
        mut ips: Vec<IpAddr>,
    ) -> Result<(), ZeexError> {
        ips.sort_unstable();
        ips.dedup();
        let result = self.apply_network(key, ips).await;
        if result.is_err() {
            self.disable().await;
        }
        result
    }

    async fn apply_network(&mut self, key: String, ips: Vec<IpAddr>) -> Result<(), ZeexError> {
        let network =
            NetworkIdentity::new(key, ips).map_err(|e| server_error_to_zeex_error(e.into()))?;
        if self.network.as_ref() == Some(&network) {
            return Ok(());
        }
        let ip = network
            .local_ips
            .first()
            .ok_or_else(|| internal("missing LAN address"))?;
        let bind_host = ip.to_string();
        if self.network.is_some() {
            self.server
                .on_network_changed(network.clone())
                .await
                .map_err(server_error_to_zeex_error)?;
        }
        let mut settings = self.server.settings().await;
        if settings.bind_host != bind_host {
            settings.bind_host = bind_host;
            self.server
                .update_settings(settings)
                .await
                .map_err(server_error_to_zeex_error)?;
        }
        if self.network.is_none() {
            self.server
                .enable(network.clone())
                .await
                .map_err(server_error_to_zeex_error)?;
        }
        self.network = Some(network);
        Ok(())
    }
}
