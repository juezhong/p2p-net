//! Configuration-only runtime for the Android shell (ticket 066).
//!
//! Until the in-process engine lands (ticket 069), the Android app must still
//! open, run the existing configuration wizard and persist `config.toml` in
//! the app-private files directory. This runtime serves that shell: it owns
//! the [`AppService`] and reports an honest "not available yet" error instead
//! of pretending to run a data plane.
//!
//! It is platform-neutral and unit-tested on Linux. Ticket 069 replaces it on
//! Android with the JNI-driven embedded engine; it never appears in the
//! Windows runtime path.

use std::sync::Arc;

use async_trait::async_trait;
use net_core::domain::Command;
use net_core::embedded::CommandResult;
use net_core::error::UiError;

use crate::app::{AppService, AppSnapshot, Diagnostics};
use crate::engine::{self, CloseAction, EnginePhase, EngineView};
use crate::pairing::PairingBackend;
use crate::runtime::GuiRuntime;

/// Stable error code for "this build has no data plane yet".
pub const ENGINE_UNAVAILABLE: &str = "engine.unavailable";

/// A runtime that answers configuration commands and refuses to start.
pub struct ConfigOnlyRuntime {
    service: Arc<AppService>,
}

impl ConfigOnlyRuntime {
    /// Wrap the configuration service.
    pub fn new(service: Arc<AppService>) -> Self {
        Self { service }
    }

    fn view(&self) -> EngineView {
        EngineView::default()
    }
}

fn unavailable() -> UiError {
    UiError::new(
        ENGINE_UNAVAILABLE,
        "engine",
        "当前构建尚未接入数据面，暂不能启动网络",
        None,
    )
}

fn not_running() -> UiError {
    UiError::new("engine.not_running", "engine", "引擎未运行", None)
}

#[async_trait]
impl GuiRuntime for ConfigOnlyRuntime {
    fn view(&self) -> EngineView {
        ConfigOnlyRuntime::view(self)
    }

    fn phase(&self) -> EnginePhase {
        EnginePhase::Stopped
    }

    fn service(&self) -> Arc<AppService> {
        Arc::clone(&self.service)
    }

    fn app_snapshot(&self) -> AppSnapshot {
        self.service.snapshot()
    }

    fn diagnostics(&self) -> Diagnostics {
        self.service.diagnostics()
    }

    fn close_action(&self, wizard_dirty: bool) -> CloseAction {
        engine::close_action(EnginePhase::Stopped, wizard_dirty)
    }

    async fn send_command(&self, _command: Command) -> Result<CommandResult, UiError> {
        Err(not_running())
    }

    async fn refresh_view(&self) -> Result<EngineView, UiError> {
        Ok(self.view())
    }

    async fn recover_session(&self) -> Result<EngineView, UiError> {
        Ok(self.view())
    }

    async fn start(&self) -> Result<EngineView, UiError> {
        Err(unavailable())
    }

    async fn stop(&self) -> Result<EngineView, UiError> {
        Err(not_running())
    }

    fn dismiss_notice(&self) -> EngineView {
        self.view()
    }

    async fn stop_for_close(&self) {}

    fn pairing_backend(self: Arc<Self>) -> Arc<dyn PairingBackend> {
        self
    }
}

#[async_trait]
impl PairingBackend for ConfigOnlyRuntime {
    async fn request(&self, _command: Command) -> Result<CommandResult, UiError> {
        Err(not_running())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::data_dir::RealDataDirFs;
    use crate::settings::system_settings;

    fn runtime() -> Arc<ConfigOnlyRuntime> {
        let service = AppService::new(
            system_settings(),
            Arc::new(RealDataDirFs),
            Arc::new(net_core::embedded::FileConfigApi::new()),
            PathBuf::from("data"),
            PathBuf::from("logs"),
            "test",
        );
        Arc::new(ConfigOnlyRuntime::new(Arc::new(service)))
    }

    #[tokio::test]
    async fn it_reports_stopped_and_never_pretends_to_run() {
        let runtime = runtime();
        assert_eq!(runtime.phase(), EnginePhase::Stopped);
        assert_eq!(runtime.view().phase, EnginePhase::Stopped);
        assert_eq!(runtime.close_action(false), CloseAction::ExitDirectly);
        assert!(Arc::clone(&runtime)
            .pairing_backend()
            .request(Command::QueryStatus)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn start_fails_with_a_stable_code() {
        let runtime = runtime();
        let error = runtime.start().await.expect_err("start must fail");
        assert_eq!(error.code, ENGINE_UNAVAILABLE);
        assert_eq!(
            runtime.stop().await.expect_err("stop must fail").code,
            "engine.not_running"
        );
    }
}
