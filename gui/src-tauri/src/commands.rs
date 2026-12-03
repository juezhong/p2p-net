//! Tauri commands for ticket 057.
//!
//! Every command that touches the filesystem or HKCU goes through
//! `spawn_blocking`; the async runtime is never blocked on synchronous I/O.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use net_core::error::UiError;
use p2p_net_gui_core::app::{AppService, AppSnapshot, DataDirCheck, Diagnostics, JoinOutcome};
use tauri::{AppHandle, State};

/// Managed application state shared by commands and the close handler.
pub struct AppState {
    service: Arc<AppService>,
    wizard_dirty: AtomicBool,
}

impl AppState {
    /// Wrap the application service.
    pub fn new(service: AppService) -> Self {
        Self {
            service: Arc::new(service),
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
}

fn task_error(error: impl std::fmt::Display) -> UiError {
    UiError::new(
        "gui.task_failed",
        "gui",
        "GUI 内部任务失败",
        Some(error.to_string()),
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

/// Current phase, data directory, configuration summary and paths.
#[tauri::command(rename_all = "snake_case")]
pub async fn get_app_state(state: State<'_, AppState>) -> Result<AppSnapshot, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.snapshot()).await
}

/// Validate a candidate data directory without persisting it.
#[tauri::command(rename_all = "snake_case")]
pub async fn validate_data_dir(
    state: State<'_, AppState>,
    path: String,
) -> Result<DataDirCheck, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.validate_candidate(&path)).await
}

/// Confirm (validate + persist) the data directory.
#[tauri::command(rename_all = "snake_case")]
pub async fn confirm_data_dir(
    state: State<'_, AppState>,
    path: String,
) -> Result<AppSnapshot, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.confirm_data_dir(&path)).await?
}

/// Create the initial `.1` configuration.
#[tauri::command(rename_all = "snake_case")]
pub async fn create_network(
    state: State<'_, AppState>,
    network_name: String,
    display_name: String,
) -> Result<AppSnapshot, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.create_network(&network_name, &display_name)).await?
}

/// Join with a `p2pjoin1:` credential; the receipt is returned once.
#[tauri::command(rename_all = "snake_case")]
pub async fn join_network(
    state: State<'_, AppState>,
    credential: String,
    display_name: String,
) -> Result<JoinOutcome, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.join_network(&credential, &display_name)).await?
}

/// Rename one configured peer (writes `config.toml`).
#[tauri::command(rename_all = "snake_case")]
pub async fn rename_peer(
    state: State<'_, AppState>,
    peer: String,
    label: String,
) -> Result<AppSnapshot, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.rename_peer(&peer, &label)).await?
}

/// Set or clear the GUI-local display name.
#[tauri::command(rename_all = "snake_case")]
pub async fn set_local_display_name(
    state: State<'_, AppState>,
    name: String,
) -> Result<AppSnapshot, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.set_local_display_name(&name)).await?
}

/// Delete `config.toml` (caller has already confirmed).
#[tauri::command(rename_all = "snake_case")]
pub async fn delete_config(state: State<'_, AppState>) -> Result<AppSnapshot, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.delete_config()).await?
}

/// Read-only diagnostics overlay data.
#[tauri::command(rename_all = "snake_case")]
pub async fn get_diagnostics(state: State<'_, AppState>) -> Result<Diagnostics, UiError> {
    let service = Arc::clone(&state.service);
    run_blocking(move || service.diagnostics()).await
}

/// Track unsubmitted wizard input for the close handler.
#[tauri::command(rename_all = "snake_case")]
pub fn set_wizard_dirty(state: State<'_, AppState>, dirty: bool) {
    state.set_wizard_dirty(dirty);
}

/// User confirmed discarding wizard input: close the application.
#[tauri::command(rename_all = "snake_case")]
pub fn confirm_close(app: AppHandle, state: State<'_, AppState>) {
    state.set_wizard_dirty(false);
    app.exit(0);
}

/// Exit without a wizard confirmation (data-directory page / unconfigured).
#[tauri::command(rename_all = "snake_case")]
pub fn quit_app(app: AppHandle) {
    app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use p2p_net_gui_core::app::AppService;
    use p2p_net_gui_core::data_dir::RealDataDirFs;
    use p2p_net_gui_core::settings::system_settings;
    use std::path::PathBuf;

    #[test]
    fn wizard_dirty_flag_defaults_to_clean() {
        let service = AppService::new(
            system_settings(),
            Arc::new(RealDataDirFs),
            Arc::new(net_core::embedded::FileConfigApi::new()),
            PathBuf::from("data"),
            PathBuf::from("logs"),
            "test",
        );
        let state = AppState::new(service);
        assert!(!state.is_wizard_dirty());
        state.set_wizard_dirty(true);
        assert!(state.is_wizard_dirty());
        state.set_wizard_dirty(false);
        assert!(!state.is_wizard_dirty());
    }
}
