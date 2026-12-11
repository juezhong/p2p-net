//! Platform-neutral GUI runtime seam (ticket 065, SPEC §19.2).
//!
//! The Tauri command layer talks to [`GuiRuntime`] and nothing else. Windows
//! implements it with the privileged sidecar, the named pipe and UAC
//! (`p2p-net-gui`); Android will implement it with `net-core`'s in-process
//! engine driven over JNI. Neither shell leaks into the commands.
//!
//! [`RuntimeEvents`] is the push half of the seam: a runtime reports engine
//! changes here, and the platform shell forwards them to its webview. A
//! runtime never needs to know whether that is Tauri's `emit` or anything
//! else.
//!
//! This module deliberately contains no OS-specific code, so the contract
//! compiles and is tested on Linux.

use std::sync::Arc;

use async_trait::async_trait;
use net_core::domain::Command;
use net_core::embedded::{CommandResult, Seq, SequencedEvent};
use net_core::error::UiError;

use crate::app::{AppService, AppSnapshot, Diagnostics};
use crate::engine::{CloseAction, EnginePhase, EngineView};
use crate::pairing::PairingBackend;

/// Events an engine runtime pushes to the webview.
///
/// The frontend treats these as hints only: it reconciles with
/// `snapshot + event_seq`, so a dropped event is recoverable and a rebuilt
/// WebView never depends on the old one's JS state (SPEC §19.2).
pub trait RuntimeEvents: Send + Sync {
    /// The engine view changed (phase, peers, notices, statistics).
    fn engine_changed(&self, view: &EngineView);
    /// One sequenced engine event.
    fn engine_event(&self, event: &SequencedEvent);
    /// A sequence gap: the shell must tell the UI to re-baseline.
    fn engine_gap(&self, expected: Seq, got: Seq);
    /// The engine process instance changed; event baselines reset.
    fn engine_instance_changed(&self, instance_id: &str, event_seq: Seq);

    /// Same-LAN access was granted or revoked (`ACCESS_LOCAL_NETWORK`).
    ///
    /// The default ignores it; the Android shell forwards it to the UI so the
    /// degraded state is visible without blocking the public path (SPEC §19.5).
    fn local_network_changed(&self, _granted: bool) {}
}

/// The command surface a Tauri shell drives.
///
/// Implementations own their engine lifecycle; the UI only attaches, queries
/// and asks for start/stop. Every method must be callable from any thread and
/// must never hold a lock across an `.await`.
///
/// The Windows implementation is `EngineRuntime` in `p2p-net-gui` (sidecar +
/// named pipe + UAC). The Android implementation will drive `net-core`'s
/// in-process engine; both share the same Tauri commands.
#[async_trait]
pub trait GuiRuntime: Send + Sync {
    /// Current engine view.
    fn view(&self) -> EngineView;

    /// Current engine phase.
    fn phase(&self) -> EnginePhase;

    /// The configuration service shared with the shell.
    fn service(&self) -> Arc<AppService>;

    /// Attach the current engine view to a configuration snapshot.
    fn app_snapshot(&self) -> AppSnapshot;

    /// Attach the current engine view to diagnostics.
    fn diagnostics(&self) -> Diagnostics;

    /// Close decision for the window event handler.
    fn close_action(&self, wizard_dirty: bool) -> CloseAction;

    /// Send one business command to a running engine.
    async fn send_command(&self, command: Command) -> Result<CommandResult, UiError>;

    /// Re-query `QueryStatus` and refresh the view.
    async fn refresh_view(&self) -> Result<EngineView, UiError>;

    /// Reconcile a rebuilt WebView with the live engine (`snapshot + event_seq`).
    async fn recover_session(&self) -> Result<EngineView, UiError>;

    /// Start the engine.
    async fn start(&self) -> Result<EngineView, UiError>;

    /// Stop the engine and wait for cleanup.
    async fn stop(&self) -> Result<EngineView, UiError>;

    /// Drop a start-failure notice.
    fn dismiss_notice(&self) -> EngineView;

    /// Stop for window close (never blocks longer than one stop timeout).
    async fn stop_for_close(&self);

    /// Whether same-LAN direct connections are available.
    ///
    /// Desktop always has them; Android returns the current
    /// `ACCESS_LOCAL_NETWORK` state so the UI can restore its banner after a
    /// WebView rebuild (SPEC §19.5).
    fn local_network_available(&self) -> bool {
        true
    }

    /// The command backend the pairing sequences run against.
    fn pairing_backend(self: Arc<Self>) -> Arc<dyn PairingBackend>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::data_dir::RealDataDirFs;
    use crate::settings::system_settings;

    struct NoopEvents;

    impl RuntimeEvents for NoopEvents {
        fn engine_changed(&self, _view: &EngineView) {}
        fn engine_event(&self, _event: &SequencedEvent) {}
        fn engine_gap(&self, _expected: Seq, _got: Seq) {}
        fn engine_instance_changed(&self, _instance_id: &str, _event_seq: Seq) {}
    }

    /// A runtime that never touches a process or a pipe. Its only job is to
    /// prove the seam is usable through `Arc<dyn GuiRuntime>`.
    struct FakeRuntime {
        service: Arc<AppService>,
        view: EngineView,
    }

    impl FakeRuntime {
        fn new() -> Self {
            let service = AppService::new(
                system_settings(),
                Arc::new(RealDataDirFs),
                Arc::new(net_core::embedded::FileConfigApi::new()),
                PathBuf::from("data"),
                PathBuf::from("logs"),
                "test",
            );
            Self {
                service: Arc::new(service),
                view: EngineView::default(),
            }
        }
    }

    #[async_trait]
    impl GuiRuntime for FakeRuntime {
        fn view(&self) -> EngineView {
            self.view.clone()
        }

        fn phase(&self) -> EnginePhase {
            self.view.phase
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

        fn close_action(&self, _wizard_dirty: bool) -> CloseAction {
            CloseAction::ExitDirectly
        }

        async fn send_command(&self, _command: Command) -> Result<CommandResult, UiError> {
            Err(UiError::new(
                "test.not_running",
                "engine",
                "引擎未运行",
                None,
            ))
        }

        async fn refresh_view(&self) -> Result<EngineView, UiError> {
            Ok(self.view())
        }

        async fn recover_session(&self) -> Result<EngineView, UiError> {
            Ok(self.view())
        }

        async fn start(&self) -> Result<EngineView, UiError> {
            Ok(self.view())
        }

        async fn stop(&self) -> Result<EngineView, UiError> {
            Ok(self.view())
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
    impl PairingBackend for FakeRuntime {
        async fn request(&self, command: Command) -> Result<CommandResult, UiError> {
            self.send_command(command).await
        }
    }

    #[tokio::test]
    async fn the_command_layer_drives_a_runtime_through_the_trait_object() {
        let runtime: Arc<dyn GuiRuntime> = Arc::new(FakeRuntime::new());
        assert_eq!(runtime.phase(), EnginePhase::Stopped);
        assert_eq!(runtime.view().phase, EnginePhase::Stopped);
        assert!(runtime.refresh_view().await.is_ok());
        assert!(runtime.recover_session().await.is_ok());
        runtime.stop_for_close().await;

        let backend = Arc::clone(&runtime).pairing_backend();
        assert!(backend.request(Command::QueryStatus).await.is_err());
    }

    #[test]
    fn noop_events_accept_every_notification() {
        let events: Arc<dyn RuntimeEvents> = Arc::new(NoopEvents);
        events.engine_changed(&EngineView::default());
        events.engine_gap(Seq::new(1), Seq::new(3));
        events.engine_instance_changed("abc", Seq::new(4));
    }
}
