//! Tauri commands for the p2p-net GUI (tickets 057/058).
//!
//! Every command that touches the filesystem or HKCU goes through
//! `spawn_blocking`; the async runtime is never blocked on synchronous I/O.
//! Engine start/stop are async and never hold the runtime lock across `.await`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use net_core::config::VirtualIp;
use net_core::embedded::CommandResult;
use net_core::error::UiError;
use p2p_net_gui_core::app::{AppSnapshot, DataDirCheck, Diagnostics, JoinOutcome};
use p2p_net_gui_core::diagnostics::ExportReport;
use p2p_net_gui_core::engine::{EnginePhase, EngineView};
use p2p_net_gui_core::pairing::{
    is_retryable_reply_error, parse_reserve_mode, validate_receipt_for_reservation, PairingService,
};
use p2p_net_gui_core::runtime::GuiRuntime;
use serde::Serialize;
use tauri::{AppHandle, State};

/// Managed application state shared by commands and the close handler.
pub struct AppState {
    engine: Arc<dyn GuiRuntime>,
    wizard_dirty: AtomicBool,
}

impl AppState {
    /// Wrap the engine runtime (which owns the configuration service).
    pub fn new(engine: Arc<dyn GuiRuntime>) -> Self {
        Self {
            engine,
            wizard_dirty: AtomicBool::new(false),
        }
    }

    /// Whether the configuration wizard holds unsubmitted input.
    pub fn is_wizard_dirty(&self) -> bool {
        self.wizard_dirty.load(Ordering::SeqCst)
    }

    /// Record whether the wizard holds unsubmitted input.
    pub fn set_wizard_dirty(&self, dirty: bool) {
        self.wizard_dirty.store(dirty, Ordering::SeqCst);
    }

    /// Shared engine runtime.
    pub fn engine(&self) -> &Arc<dyn GuiRuntime> {
        &self.engine
    }
}

fn task_error(error: impl std::fmt::Display) -> UiError {
    UiError::new(
        "gui.task_failed",
        "gui",
        "GUI 内部任务失败",
        Some(error.to_string()),
    )
}

/// Result of one add-member/pairing command: the fresh engine view plus a
/// business error (if any). One-time texts never enter snapshots or disk; an
/// engine event carries them online, and an offline reserve returns its
/// credential directly in this response.
#[derive(Debug, Clone, Serialize)]
pub struct PairingCommandResponse {
    /// Fresh engine view (peer rows, reservations, phase).
    pub view: EngineView,
    /// Business error, if the command failed; the view is still fresh.
    pub error: Option<UiError>,
    /// Whether pasting the REPLY again may succeed (text errors only).
    pub retryable: bool,
    /// `true` when the command ran against `config.toml`/`reservations.toml`
    /// with the engine stopped (SPEC §18.6.5).
    pub offline: bool,
    /// One-time `p2pjoin1:` credential from an offline reserve.
    pub credential: Option<String>,
    /// Address allocated by an offline reserve.
    pub assigned: Option<String>,
    /// Updated application snapshot (offline path; the engine path uses events).
    pub snapshot: Option<AppSnapshot>,
}

fn parse_peer(peer: &str) -> Result<VirtualIp, UiError> {
    peer.trim().parse().map_err(|_| {
        UiError::new(
            "pairing.invalid_peer",
            "pairing",
            "成员地址无效",
            Some(peer.to_string()),
        )
    })
}

fn pairing(state: &AppState) -> PairingService {
    let backend = Arc::clone(state.engine()).pairing_backend();
    PairingService::new(backend)
}

async fn local_virtual_ip(state: &AppState) -> Result<VirtualIp, UiError> {
    let service = state.engine().service();
    run_blocking(move || service.local_virtual_ip()).await?
}

async fn finish_pairing(
    state: &AppState,
    result: Result<CommandResult, UiError>,
) -> Result<PairingCommandResponse, UiError> {
    let result = result?;
    let retryable = result.error.as_ref().is_some_and(is_retryable_reply_error);
    let view = match state.engine().refresh_view().await {
        Ok(view) => view,
        Err(_) if result.error.is_some() => state.engine().view(),
        Err(error) => return Err(error),
    };
    Ok(PairingCommandResponse {
        view,
        error: result.error,
        retryable,
        offline: false,
        credential: None,
        assigned: None,
        snapshot: None,
    })
}

fn offline_response(view: EngineView, error: Option<UiError>) -> PairingCommandResponse {
    PairingCommandResponse {
        view,
        error,
        retryable: false,
        offline: true,
        credential: None,
        assigned: None,
        snapshot: None,
    }
}

/// The engine must be idle before the GUI writes configuration files.
fn require_stopped(state: &AppState) -> Result<(), UiError> {
    match state.engine().phase() {
        EnginePhase::Stopped => Ok(()),
        phase => Err(UiError::new(
            "engine.stop_required",
            "engine",
            "请先停止网络，再执行此配置操作",
            Some(format!("当前引擎阶段：{}", phase.as_str())),
        )),
    }
}

fn engine_busy() -> UiError {
    UiError::new(
        "engine.busy",
        "engine",
        "引擎正在启动或停止，暂不能执行此操作",
        None,
    )
}

async fn run_blocking<T, F>(task: F) -> Result<T, UiError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(task_error)
}

/// Current phase, data directory, configuration summary, paths and engine view.
#[tauri::command(rename_all = "snake_case")]
pub async fn get_app_state(state: State<'_, AppState>) -> Result<AppSnapshot, UiError> {
    let engine = Arc::clone(state.engine());
    run_blocking(move || engine.app_snapshot()).await
}

/// Validate a candidate data directory without persisting it.
#[tauri::command(rename_all = "snake_case")]
pub async fn validate_data_dir(
    state: State<'_, AppState>,
    path: String,
) -> Result<DataDirCheck, UiError> {
    let service = state.engine().service();
    run_blocking(move || service.validate_candidate(&path)).await
}

/// Confirm (validate + persist) the data directory.
#[tauri::command(rename_all = "snake_case")]
pub async fn confirm_data_dir(
    state: State<'_, AppState>,
    path: String,
) -> Result<AppSnapshot, UiError> {
    let service = state.engine().service();
    run_blocking(move || service.confirm_data_dir(&path)).await?
}

/// Create the initial `.1` configuration.
#[tauri::command(rename_all = "snake_case")]
pub async fn create_network(
    state: State<'_, AppState>,
    network_name: String,
    display_name: String,
) -> Result<AppSnapshot, UiError> {
    let service = state.engine().service();
    run_blocking(move || service.create_network(&network_name, &display_name)).await?
}

/// Join with a `p2pjoin1:` credential; the receipt is returned once.
#[tauri::command(rename_all = "snake_case")]
pub async fn join_network(
    state: State<'_, AppState>,
    credential: String,
    display_name: String,
) -> Result<JoinOutcome, UiError> {
    let service = state.engine().service();
    run_blocking(move || service.join_network(&credential, &display_name)).await?
}

/// Set or clear the GUI-local display name.
#[tauri::command(rename_all = "snake_case")]
pub async fn set_local_display_name(
    state: State<'_, AppState>,
    name: String,
) -> Result<AppSnapshot, UiError> {
    let service = state.engine().service();
    run_blocking(move || service.set_local_display_name(&name)).await?
}

/// Delete `config.toml` (caller has already confirmed).
#[tauri::command(rename_all = "snake_case")]
pub async fn delete_config(state: State<'_, AppState>) -> Result<AppSnapshot, UiError> {
    let service = state.engine().service();
    run_blocking(move || service.delete_config()).await?
}

/// Read-only diagnostics overlay data, including the engine view.
#[tauri::command(rename_all = "snake_case")]
pub async fn get_diagnostics(state: State<'_, AppState>) -> Result<Diagnostics, UiError> {
    let engine = Arc::clone(state.engine());
    run_blocking(move || engine.diagnostics()).await
}

/// Reconcile a rebuilt WebView with the live engine (`snapshot + event_seq`).
#[tauri::command(rename_all = "snake_case")]
pub async fn recover_session(state: State<'_, AppState>) -> Result<EngineView, UiError> {
    state.engine().recover_session().await
}

/// Export the redacted diagnostics ZIP to an absolute user-selected path.
#[tauri::command(rename_all = "snake_case")]
pub async fn export_diagnostics(
    state: State<'_, AppState>,
    destination: String,
) -> Result<ExportReport, UiError> {
    let path = std::path::PathBuf::from(&destination);
    if !path.is_absolute() {
        return Err(UiError::new(
            "diagnostics.invalid_path",
            "data_dir",
            "请选择绝对路径保存诊断包",
            Some(destination),
        ));
    }
    let engine = state.engine().view();
    let service = state.engine().service();
    run_blocking(move || service.export_diagnostics(&path, &engine)).await?
}

/// Whether same-LAN direct connections are available (Android 17 permission).
#[tauri::command(rename_all = "snake_case")]
pub fn get_local_network_status(state: State<'_, AppState>) -> bool {
    state.engine().local_network_available()
}

/// Host platform for UI branching (`android`, `windows`, ...).
#[tauri::command(rename_all = "snake_case")]
pub fn get_platform() -> &'static str {
    std::env::consts::OS
}

/// Android: export the redacted diagnostics ZIP to app-private cache and open
/// the system share sheet (SPEC §19.6). Desktop keeps the save dialog.
#[tauri::command(rename_all = "snake_case")]
pub async fn share_diagnostics(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ExportReport, UiError> {
    #[cfg(target_os = "android")]
    {
        use tauri::Manager;

        let engine = state.engine().view();
        let service = state.engine().service();
        let cache = app.path().app_cache_dir().map_err(|error| {
            UiError::new(
                "diagnostics.cache_dir",
                "data_dir",
                "无法定位诊断缓存目录",
                Some(error.to_string()),
            )
        })?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let path = cache.join(format!("p2p-net-diagnostics-{stamp}.zip"));
        let report = run_blocking(move || service.export_diagnostics(&path, &engine)).await??;
        let shared = report.path.clone();
        run_blocking(move || crate::android::share_file(&shared)).await??;
        Ok(report)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, state);
        Err(UiError::new(
            "diagnostics.unsupported",
            "data_dir",
            "当前平台请使用“导出诊断包”选择保存位置",
            None,
        ))
    }
}

/// Remove a leftover `reservations.toml`; only while the engine is stopped and
/// after the UI's second confirmation.
#[tauri::command(rename_all = "snake_case")]
pub async fn clear_reservations(state: State<'_, AppState>) -> Result<AppSnapshot, UiError> {
    require_stopped(state.inner())?;
    let service = state.engine().service();
    run_blocking(move || service.clear_reservations()).await?
}

/// Start the engine: pre-UAC preflight → UAC → hello → running.
#[tauri::command(rename_all = "snake_case")]
pub async fn start_network(state: State<'_, AppState>) -> Result<EngineView, UiError> {
    state.engine().start().await
}

/// Stop the engine: `stop` frame, then wait up to 15 s for process exit.
#[tauri::command(rename_all = "snake_case")]
pub async fn stop_network(state: State<'_, AppState>) -> Result<EngineView, UiError> {
    state.engine().stop().await
}

/// Drop a UAC-cancelled or engine-error notice and return to "已配置".
#[tauri::command(rename_all = "snake_case")]
pub async fn dismiss_engine_notice(state: State<'_, AppState>) -> Result<EngineView, UiError> {
    Ok(state.engine().dismiss_notice())
}

/// Track unsubmitted wizard input for the close handler.
#[tauri::command(rename_all = "snake_case")]
pub fn set_wizard_dirty(state: State<'_, AppState>, dirty: bool) {
    state.set_wizard_dirty(dirty);
}

/// Re-query engine status after an event that changed peers or reservations.
#[tauri::command(rename_all = "snake_case")]
pub async fn refresh_engine_status(state: State<'_, AppState>) -> Result<EngineView, UiError> {
    state.engine().refresh_view().await
}

/// Config-stage reservation for the inviter (`bare` or explicit `new`).
///
/// A running engine owns allocation. With the engine stopped, only the initial
/// `.1` with no peers may write `reservations.toml` offline (no UAC); every
/// other node is refused with an actionable reason.
#[tauri::command(rename_all = "snake_case")]
pub async fn reserve_member(
    state: State<'_, AppState>,
    mode: String,
) -> Result<PairingCommandResponse, UiError> {
    let mode = parse_reserve_mode(&mode)?;
    match state.engine().phase() {
        EnginePhase::Running => {
            let result = pairing(state.inner()).reserve(mode).await;
            finish_pairing(state.inner(), result).await
        }
        EnginePhase::Stopped => {
            let service = state.engine().service();
            match run_blocking(move || service.offline_reserve(mode)).await {
                Ok(Ok(outcome)) => Ok(PairingCommandResponse {
                    view: state.engine().view(),
                    error: None,
                    retryable: false,
                    offline: true,
                    credential: Some(outcome.credential),
                    assigned: Some(outcome.assigned),
                    snapshot: Some(outcome.snapshot),
                }),
                Ok(Err(error)) => Ok(offline_response(state.engine().view(), Some(error))),
                Err(error) => Err(error),
            }
        }
        _ => Err(engine_busy()),
    }
}

/// Acknowledge a `p2pack1:` receipt for the explicitly selected reservation.
#[tauri::command(rename_all = "snake_case")]
pub async fn ack_member_receipt(
    state: State<'_, AppState>,
    receipt: String,
    reservation: String,
) -> Result<PairingCommandResponse, UiError> {
    let expected = parse_peer(&reservation)?;
    let local_ip = local_virtual_ip(state.inner()).await?;
    match state.engine().phase() {
        EnginePhase::Running => {
            let result = pairing(state.inner())
                .acknowledge(&receipt, expected, local_ip)
                .await;
            finish_pairing(state.inner(), result).await
        }
        EnginePhase::Stopped => {
            // The local gate verifies ownership before any file write; the
            // shared offline helper then verifies inviter/nonce and stays
            // pending_broadcast.
            if let Err(error) = validate_receipt_for_reservation(&receipt, expected, local_ip) {
                return Ok(offline_response(state.engine().view(), Some(error)));
            }
            let service = state.engine().service();
            match run_blocking(move || service.offline_acknowledge(&receipt)).await {
                Ok(Ok(snapshot)) => {
                    let mut response = offline_response(state.engine().view(), None);
                    response.snapshot = Some(snapshot);
                    Ok(response)
                }
                Ok(Err(error)) => Ok(offline_response(state.engine().view(), Some(error))),
                Err(error) => Err(error),
            }
        }
        _ => Err(engine_busy()),
    }
}

/// Generate a connection INVITE for an existing address (never allocates).
#[tauri::command(rename_all = "snake_case")]
pub async fn create_member_invite(
    state: State<'_, AppState>,
    peer: String,
) -> Result<PairingCommandResponse, UiError> {
    let peer = parse_peer(&peer)?;
    let result = pairing(state.inner()).create_invite(peer).await;
    finish_pairing(state.inner(), result).await
}

/// Joiner: validate the INVITE against this node's address, then join and
/// auto-confirm.
#[tauri::command(rename_all = "snake_case")]
pub async fn join_member_invite(
    state: State<'_, AppState>,
    invite: String,
) -> Result<PairingCommandResponse, UiError> {
    let local_ip = local_virtual_ip(state.inner()).await?;
    let result = pairing(state.inner()).join_invite(&invite, local_ip).await;
    finish_pairing(state.inner(), result).await
}

/// Inviter: submit the REPLY, then auto-confirm the comparison code.
#[tauri::command(rename_all = "snake_case")]
pub async fn submit_member_reply(
    state: State<'_, AppState>,
    peer: String,
    reply: String,
) -> Result<PairingCommandResponse, UiError> {
    let peer = parse_peer(&peer)?;
    let result = pairing(state.inner()).submit_reply(peer, &reply).await;
    finish_pairing(state.inner(), result).await
}

/// Cancel one in-progress pairing; the reservation is retained.
#[tauri::command(rename_all = "snake_case")]
pub async fn cancel_member_pairing(
    state: State<'_, AppState>,
    peer: String,
) -> Result<PairingCommandResponse, UiError> {
    let peer = parse_peer(&peer)?;
    let result = pairing(state.inner()).cancel_pairing(peer).await;
    finish_pairing(state.inner(), result).await
}

/// Explicitly release an owner reservation (lost-credential recovery). This is
/// never implied by cancelling a pairing.
#[tauri::command(rename_all = "snake_case")]
pub async fn cancel_member_reservation(
    state: State<'_, AppState>,
    peer: String,
) -> Result<PairingCommandResponse, UiError> {
    let peer = parse_peer(&peer)?;
    let result = pairing(state.inner()).cancel_reservation(peer).await;
    finish_pairing(state.inner(), result).await
}

/// Close exactly one peer session (row-level, already confirmed in the UI).
#[tauri::command(rename_all = "snake_case")]
pub async fn disconnect_peer(
    state: State<'_, AppState>,
    peer: String,
) -> Result<PairingCommandResponse, UiError> {
    let peer = parse_peer(&peer)?;
    let result = pairing(state.inner()).disconnect(peer).await;
    finish_pairing(state.inner(), result).await
}

/// Close every peer session, keeping the engine and TUN alive.
#[tauri::command(rename_all = "snake_case")]
pub async fn disconnect_all_peers(
    state: State<'_, AppState>,
) -> Result<PairingCommandResponse, UiError> {
    let result = pairing(state.inner()).disconnect_all().await;
    finish_pairing(state.inner(), result).await
}

/// User confirmed closing: stop a live engine, then exit.
#[tauri::command(rename_all = "snake_case")]
pub async fn confirm_close(app: AppHandle, state: State<'_, AppState>) -> Result<(), UiError> {
    state.set_wizard_dirty(false);
    state.engine().stop_for_close().await;
    app.exit(0);
    Ok(())
}

/// Exit without touching the engine (data-directory page / stopped app).
#[tauri::command(rename_all = "snake_case")]
pub fn quit_app(app: AppHandle, state: State<'_, AppState>) {
    if state.engine().phase().is_live() {
        // Never exit silently while a privileged engine may still be running.
        state.set_wizard_dirty(false);
        let engine = Arc::clone(state.engine());
        tauri::async_runtime::spawn(async move {
            engine.stop_for_close().await;
            app.exit(0);
        });
        return;
    }
    app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::embedded::{Seq, SequencedEvent};
    use p2p_net_gui_core::app::AppService;
    use p2p_net_gui_core::data_dir::RealDataDirFs;
    use p2p_net_gui_core::engine::{EngineLauncher, EngineView, LaunchContext, LaunchOutcome};
    use p2p_net_gui_core::ipc_client::{BoxPipe, PipeConnector};
    use p2p_net_gui_core::platform::RandomSource;
    use p2p_net_gui_core::runtime::RuntimeEvents;
    use p2p_net_gui_core::settings::system_settings;
    use std::io;
    use std::path::PathBuf;

    use crate::engine_runtime::EngineRuntime;

    struct NoopEvents;

    impl RuntimeEvents for NoopEvents {
        fn engine_changed(&self, _view: &EngineView) {}
        fn engine_event(&self, _event: &SequencedEvent) {}
        fn engine_gap(&self, _expected: Seq, _got: Seq) {}
        fn engine_instance_changed(&self, _instance_id: &str, _event_seq: Seq) {}
    }

    struct NoopLauncher;

    impl EngineLauncher for NoopLauncher {
        fn launch(&self, _context: &LaunchContext) -> LaunchOutcome {
            LaunchOutcome::Failed(UiError::new("test", "engine", "unused", None))
        }
    }

    struct NoopProbe;

    impl p2p_net_gui_core::engine::EngineProbe for NoopProbe {
        fn version(
            &self,
            _engine_path: &std::path::Path,
        ) -> Result<p2p_net_gui_core::engine::EngineVersion, UiError> {
            Err(UiError::new("test", "engine", "unused", None))
        }
    }

    struct NoopWebView;

    impl p2p_net_gui_core::engine::WebViewProbe for NoopWebView {
        fn available(&self) -> bool {
            false
        }
    }

    struct NoopFs;

    impl p2p_net_gui_core::engine::LaunchFs for NoopFs {
        fn is_file(&self, _path: &std::path::Path) -> bool {
            false
        }

        fn ensure_writable_dir(&self, _path: &std::path::Path) -> Result<(), UiError> {
            Ok(())
        }
    }

    struct NoopConnector;

    #[async_trait::async_trait]
    impl PipeConnector for NoopConnector {
        async fn connect(&self, _pipe_name: &str) -> io::Result<BoxPipe> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "unused"))
        }
    }

    struct NoopRandom;

    impl RandomSource for NoopRandom {
        fn fill(&self, buffer: &mut [u8]) -> io::Result<()> {
            buffer.fill(7);
            Ok(())
        }
    }

    fn runtime() -> Arc<EngineRuntime> {
        let service = AppService::new(
            system_settings(),
            Arc::new(RealDataDirFs),
            Arc::new(net_core::embedded::FileConfigApi::new()),
            PathBuf::from("data"),
            PathBuf::from("logs"),
            "test",
        );
        Arc::new(EngineRuntime::new(
            Arc::new(service),
            None,
            PathBuf::from("p2p-net.exe"),
            Arc::new(NoopLauncher),
            Arc::new(NoopProbe),
            Arc::new(NoopWebView),
            Arc::new(NoopFs),
            Arc::new(NoopConnector),
            Arc::new(NoopRandom),
            Arc::new(NoopEvents),
        ))
    }

    #[test]
    fn wizard_dirty_flag_defaults_to_clean() {
        let state = AppState::new(runtime());
        assert!(!state.is_wizard_dirty());
        state.set_wizard_dirty(true);
        assert!(state.is_wizard_dirty());
        state.set_wizard_dirty(false);
        assert!(!state.is_wizard_dirty());
    }

    #[test]
    fn a_stopped_runtime_has_a_stopped_view_and_exits_directly() {
        let state = AppState::new(runtime());
        assert_eq!(
            state.engine().view().phase,
            p2p_net_gui_core::engine::EnginePhase::Stopped
        );
        assert_eq!(
            state.engine().close_action(false),
            p2p_net_gui_core::engine::CloseAction::ExitDirectly
        );
    }
}
