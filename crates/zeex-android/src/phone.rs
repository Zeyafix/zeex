use std::net::IpAddr;
use std::path::Path;

use serde_json::{Value, json};
use zeex_core::{
    ClientKind, CoreCommand, CoreEvent, CoreRuntime, MAX_DIRECTORY_ROWS, SessionId,
    SessionSnapshot, TransportSecurityMode, ZeexError,
};
use zeex_server::server::{PcAccessCoordinator, PcAccessServer, server_error_to_zeex_error};
use zeex_server::transport::NetworkIdentity;
use zeex_ui::{
    AcceptOutcome, DEFAULT_FONT_SCALE_PCT, FocusKey, FolderToolbar, LayoutConfig, PendingRequest,
    RecoveryAction, RowFocusPart, TrashEntryView, VirtualFolder, stable_node_id, virtual_node_id,
};

pub(crate) struct FolderQuery {
    pub(crate) first: u32,
    pub(crate) visible: u32,
    pub(crate) revision: Option<String>,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) font_scale_pct: Option<u16>,
    pub(crate) reduced_motion: Option<bool>,
    pub(crate) force_reload: bool,
}

impl FolderQuery {
    #[cfg(test)]
    pub(crate) fn simple(first: u32, visible: u32) -> Self {
        Self {
            first,
            visible,
            revision: None,
            width: None,
            height: None,
            font_scale_pct: None,
            reduced_motion: None,
            force_reload: false,
        }
    }
}

pub(crate) struct Phone {
    pub(crate) server: PcAccessServer,
    pub(crate) session: SessionId,
    network: Option<NetworkIdentity>,
    folder: VirtualFolder,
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
            folder: VirtualFolder::new(),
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

    async fn drive_folder(
        &mut self,
        snapshot: &SessionSnapshot,
        initial: PendingRequest,
    ) -> Result<Option<u32>, ZeexError> {
        let mut pending = Some(initial);
        let mut final_scroll = None;
        while let Some(request) = pending.take() {
            match self.execute(request.command.clone()).await {
                Ok(response) => match self.folder.accept_page(
                    request.generation,
                    &request.command,
                    snapshot,
                    &response,
                ) {
                    AcceptOutcome::Accepted {
                        scroll_to,
                        follow_up,
                        ..
                    } => {
                        if scroll_to.is_some() {
                            final_scroll = scroll_to;
                        }
                        pending = follow_up;
                    }
                    AcceptOutcome::IgnoredStale => {
                        return Err(internal("ignored stale folder page"));
                    }
                },
                Err(error) => match self
                    .folder
                    .handle_error(request.generation, snapshot, &error)
                {
                    Some(RecoveryAction::Retry(next)) => pending = Some(next),
                    Some(RecoveryAction::Failed) | None => return Err(error),
                },
            }
        }
        Ok(final_scroll)
    }

    pub(crate) async fn navigate(
        &mut self,
        action: zeex_ui::NavigationAction,
        first: u32,
    ) -> Result<Value, ZeexError> {
        self.folder.remember_position(first);
        self.execute(action.command(&self.session)).await?;
        Ok(json!({}))
    }

    fn serialize_folder_response(
        &self,
        snapshot: &SessionSnapshot,
        navigation: &zeex_ui::Navigation,
        metrics: zeex_ui::RowMetrics,
        geometry: zeex_ui::RowGeometry,
        scroll_to: Option<u32>,
    ) -> Result<Value, ZeexError> {
        let window = self
            .folder
            .window()
            .ok_or_else(|| internal("missing folder window"))?;
        let toolbar = FolderToolbar::from_session(snapshot, window.total)
            .ok_or_else(|| internal("missing active tab"))?;
        let focus = self.folder.focus();
        let rows = window
            .rows
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                let row_index = window
                    .offset
                    .saturating_add(u32::try_from(idx).unwrap_or(0));
                let row_order = row_index.saturating_mul(2);
                json!({
                    "entry": row,
                    "actions": row.semantics(),
                    "rowId": {
                        "stableId": stable_node_id(&row.path, RowFocusPart::Row),
                        "virtualId": virtual_node_id(&row.path, RowFocusPart::Row),
                        "focusOrder": row_order,
                    },
                    "toggleId": {
                        "stableId": stable_node_id(&row.path, RowFocusPart::Toggle),
                        "virtualId": virtual_node_id(&row.path, RowFocusPart::Toggle),
                        "focusOrder": row_order.saturating_add(1),
                    },
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "navigation": navigation,
            "toolbar": toolbar,
            "first": self.folder.first_visible(),
            "path": window.path,
            "revision": window.revision,
            "total": window.total,
            "offset": window.offset,
            "selected": window.selected,
            "actions": window.actions,
            "metrics": metrics,
            "geometry": geometry,
            "focus": focus,
            "scrollTo": scroll_to,
            "rows": rows,
        }))
    }

    pub(crate) async fn trash(&self) -> Result<Value, ZeexError> {
        let event = self
            .execute(CoreCommand::ListTrash {
                session_id: self.session.clone(),
            })
            .await?;
        let CoreEvent::TrashListed { items, .. } = event else {
            return Err(internal("unexpected trash listing response"));
        };
        let views: Vec<TrashEntryView> = items.iter().map(TrashEntryView::from_metadata).collect();
        Ok(json!({ "items": views }))
    }

    pub(crate) async fn folder(&mut self, query: FolderQuery) -> Result<Value, ZeexError> {
        let snapshot = self
            .server
            .with_runtime(|core| core.sessions().session_snapshot(&self.session))
            .await?;
        let navigation = zeex_ui::Navigation::from_session(&snapshot)
            .ok_or_else(|| internal("missing active tab"))?;
        let config = LayoutConfig::new(
            query.width.unwrap_or(360),
            query.height.unwrap_or(640),
            query.font_scale_pct.unwrap_or(DEFAULT_FONT_SCALE_PCT),
            query.reduced_motion.unwrap_or(false),
        );
        let metrics = config.metrics();
        let geometry = config.row_geometry(0);
        let effective_visible = if query.height.is_some() {
            metrics.visible_rows
        } else {
            query.visible.clamp(1, MAX_DIRECTORY_ROWS)
        };
        let pending = self.plan_folder_request(&snapshot, &query, effective_visible);
        let scroll_to = if let Some(request) = pending {
            match self.drive_folder(&snapshot, request).await {
                Ok(scroll_to) => scroll_to,
                Err(error) => {
                    let Some(tab) = snapshot.active_tab() else {
                        return Err(error);
                    };
                    return Ok(json!({
                        "error": error,
                        "navigation": navigation,
                        "toolbar": FolderToolbar::from_session(&snapshot, 0),
                        "path": tab.current_path,
                        "selected": tab.selection.len(),
                    }));
                }
            }
        } else {
            None
        };
        self.serialize_folder_response(&snapshot, &navigation, metrics, geometry, scroll_to)
    }

    fn plan_folder_request(
        &mut self,
        snapshot: &SessionSnapshot,
        query: &FolderQuery,
        effective_visible: u32,
    ) -> Option<PendingRequest> {
        let same_location = self.folder.active_tab() == Some(&snapshot.active_tab_id)
            && self.folder.window().is_some_and(|window| {
                snapshot
                    .active_tab()
                    .is_some_and(|tab| tab.current_path == window.path)
            });
        let revision_matches = query
            .revision
            .as_deref()
            .zip(self.folder.window())
            .is_some_and(|(rev, window)| rev == window.revision);

        if !same_location || query.force_reload {
            if same_location {
                let _ = self
                    .folder
                    .scroll_to(snapshot, query.first, effective_visible);
            }
            self.folder
                .sync_session(snapshot, effective_visible, query.force_reload)
        } else if revision_matches {
            if self.folder.window().is_some_and(|window| {
                query.first != self.folder.first_visible()
                    && !window.covers(query.first, effective_visible)
            }) {
                self.folder
                    .scroll_to(snapshot, query.first, effective_visible)
            } else {
                let _ = self
                    .folder
                    .scroll_to(snapshot, query.first, effective_visible);
                self.folder.sync_session(snapshot, effective_visible, false)
            }
        } else if query.revision.is_some() {
            self.folder
                .scroll_to(snapshot, query.first, effective_visible)
                .or_else(|| self.folder.sync_session(snapshot, effective_visible, true))
        } else {
            let _ = self
                .folder
                .scroll_to(snapshot, query.first, effective_visible);
            self.folder.sync_session(snapshot, effective_visible, true)
        }
    }

    pub(crate) fn focus(
        &mut self,
        key: Option<FocusKey>,
        path: Option<&str>,
        part: Option<RowFocusPart>,
    ) -> Value {
        let scroll_to = if let Some(direction) = key {
            self.folder.move_focus(direction)
        } else if let Some(target_path) = path {
            let _ = self
                .folder
                .set_focus_by_path(target_path, part.unwrap_or(RowFocusPart::Row));
            None
        } else {
            None
        };
        json!({
            "focus": self.folder.focus(),
            "scrollTo": scroll_to,
            "activateAction": self.folder.focused_activate_action(),
            "toggleAction": self.folder.focused_toggle_action(),
        })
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
