//! Tauri-side engine orchestration (ticket 058, SPEC §18.2–§18.3, §18.7).
//!
//! This module owns the process handle, the pipe session and the global phase.
//! The pure transition rules, preflight and frame client live in
//! `p2p-net-gui-core` and are unit-tested on Linux; here we only sequence them
//! and emit UI events.
//!
//! No `std::process::Command` and no `cmd.exe` are used to start the engine:
//! the privileged process is created by the core [`EngineLauncher`], whose
//! Windows implementation calls `ShellExecuteExW(verb="runas", ...)`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use net_core::domain::Command;
use net_core::embedded::CommandResult;
use net_core::error::UiError;
use p2p_net_gui_core::app::{AppService, AppSnapshot, Diagnostics};
use p2p_net_gui_core::engine::{
    self, CloseAction, EngineLauncher, EnginePhase, EngineProbe, EngineStateMachine, EngineView,
    LaunchFs, LaunchOutcome, LaunchedProcess, WaitOutcome, WebViewProbe, CONNECT_TIMEOUT,
    STOP_TIMEOUT,
};
use p2p_net_gui_core::gui_log::GuiLog;
use p2p_net_gui_core::ipc_client::{
    self, ConnectedSession, PipeConnector, SessionEnd, SessionEvent, SessionHandle,
};
use p2p_net_gui_core::pairing::PairingBackend;
use p2p_net_gui_core::platform::{self, RandomSource};
use tauri::{AppHandle, Emitter};

/// Event emitted whenever the engine view changes.
pub const ENGINE_CHANGED: &str = "engine-changed";
/// Emitted when a close request needs a confirmation dialog.
pub const CLOSE_CONFIRM_REQUESTED: &str = "close-confirm-requested";
/// Emitted for every sequenced engine event (ticket 059 consumes this).
pub const ENGINE_EVENT: &str = "engine-event";
/// Emitted when the GUI must re-baseline after an event gap.
pub const ENGINE_GAP: &str = "engine-gap";
/// Emitted when the engine process instance changes.
pub const ENGINE_INSTANCE_CHANGED: &str = "engine-instance-changed";

/// Live process and pipe state. The mutex is never held across an `.await`.
struct RuntimeState {
    machine: EngineStateMachine,
    process: Option<Arc<dyn LaunchedProcess>>,
    session: Option<SessionHandle>,
    exit: Option<tokio::sync::watch::Receiver<Option<u32>>>,
    generation: u64,
}

/// Shared engine runtime.
pub struct EngineRuntime {
    state: Mutex<RuntimeState>,
    service: Arc<AppService>,
    log: Option<GuiLog>,
    executable: PathBuf,
    launcher: Arc<dyn EngineLauncher>,
    probe: Arc<dyn EngineProbe>,
    webview: Arc<dyn WebViewProbe>,
    launch_fs: Arc<dyn LaunchFs>,
    connector: Arc<dyn PipeConnector>,
    random: Arc<dyn RandomSource>,
}

impl EngineRuntime {
    /// Build the runtime with platform implementations or test doubles.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        service: Arc<AppService>,
        log: Option<GuiLog>,
        executable: PathBuf,
        launcher: Arc<dyn EngineLauncher>,
        probe: Arc<dyn EngineProbe>,
        webview: Arc<dyn WebViewProbe>,
        launch_fs: Arc<dyn LaunchFs>,
        connector: Arc<dyn PipeConnector>,
        random: Arc<dyn RandomSource>,
    ) -> Self {
        Self {
            state: Mutex::new(RuntimeState {
                machine: EngineStateMachine::new(),
                process: None,
                session: None,
                exit: None,
                generation: 0,
            }),
            service,
            log,
            executable,
            launcher,
            probe,
            webview,
            launch_fs,
            connector,
            random,
        }
    }

    /// Build with the real Windows implementations.
    pub fn system(service: Arc<AppService>, log: Option<GuiLog>, executable: PathBuf) -> Self {
        Self::new(
            service,
            log,
            executable,
            platform::system_launcher(),
            platform::system_probe(),
            platform::system_webview(),
            platform::real_launch_fs(),
            platform::system_pipe_connector(),
            platform::system_random(),
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RuntimeState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Current engine view.
    pub fn view(&self) -> EngineView {
        self.lock().machine.view().clone()
    }

    /// Current engine phase.
    pub fn phase(&self) -> EnginePhase {
        self.lock().machine.view().phase
    }

    /// The configuration service (ticket 057 commands).
    pub fn service(&self) -> Arc<AppService> {
        Arc::clone(&self.service)
    }

    /// Attach the current engine view to a configuration snapshot.
    pub fn app_snapshot(&self) -> AppSnapshot {
        let view = self.view();
        let mut snapshot = self.service.snapshot();
        snapshot.engine = view;
        snapshot
    }

    /// Attach the current engine view to diagnostics.
    pub fn diagnostics(&self) -> Diagnostics {
        let view = self.view();
        let mut diagnostics = self.service.diagnostics();
        diagnostics.engine = view;
        diagnostics
    }

    /// Clone of the single live pipe session, if the engine is running.
    fn session_handle(&self) -> Result<SessionHandle, UiError> {
        self.lock().session.clone().ok_or_else(not_running)
    }

    /// Send one business command over the existing pipe. Never opens a second
    /// connection (SPEC §18.3.1).
    pub async fn send_command(&self, command: Command) -> Result<CommandResult, UiError> {
        self.session_handle()?.request(command).await
    }

    /// Re-query `QueryStatus`, merge the snapshot into the global view and
    /// notify the frontend. Used after every add-member/pairing command so
    /// peer rows and reservations are fresh without a separate poll.
    pub async fn refresh_view(self: &Arc<Self>, app: &AppHandle) -> Result<EngineView, UiError> {
        let session = self.session_handle()?;
        for _ in 0..20 {
            match session.request(Command::QueryStatus).await {
                Ok(result) => {
                    if let Some(error) = result.error {
                        return Err(error);
                    }
                    let Some(snapshot) = result.snapshot else {
                        return Err(UiError::new(
                            "ipc.protocol_mismatch",
                            "ipc",
                            "QueryStatus 没有返回快照",
                            None,
                        ));
                    };
                    {
                        let mut state = self.lock();
                        // The process may have exited while the request was in
                        // flight; never resurrect a stopped view.
                        if state.session.is_some() {
                            state.machine.apply_snapshot(&snapshot);
                        } else {
                            return Err(not_running());
                        }
                    }
                    self.emit(app);
                    return Ok(self.view());
                }
                Err(error) if error.code == "ipc.busy" => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error),
            }
        }
        Err(UiError::new(
            "ipc.busy",
            "ipc",
            "引擎请求繁忙，请稍后重试",
            None,
        ))
    }

    /// Reconcile a rebuilt WebView with the live engine: take a fresh
    /// `QueryStatus` snapshot and its `event_seq` without opening a second
    /// pipe (SPEC §18.4.3/§18.7.8). The one-time texts cannot be restored; the
    /// frontend marks them lost and offers the recovery actions.
    pub async fn recover_session(self: &Arc<Self>, app: &AppHandle) -> Result<EngineView, UiError> {
        self.refresh_view(app).await
    }

    /// Close decision for the window event handler.
    pub fn close_action(&self, wizard_dirty: bool) -> CloseAction {
        engine::close_action(self.phase(), wizard_dirty)
    }

    fn emit(&self, app: &AppHandle) {
        let _ = app.emit(ENGINE_CHANGED, self.view());
    }

    fn log_info(&self, message: &str) {
        if let Some(log) = &self.log {
            log.info(message);
        }
    }

    fn log_error(&self, message: &str) {
        if let Some(log) = &self.log {
            log.error(message);
        }
    }

    /// Start the engine after the pre-UAC preflight.
    pub async fn start(self: &Arc<Self>, app: AppHandle) -> Result<EngineView, UiError> {
        {
            let state = self.lock();
            match state.machine.view().phase {
                EnginePhase::Stopping => {
                    return Err(UiError::new(
                        "engine.already_running",
                        "engine",
                        "引擎正在退出，请稍候重试",
                        None,
                    ))
                }
                EnginePhase::WaitingUac | EnginePhase::Starting | EnginePhase::Running => {
                    return Ok(state.machine.view().clone())
                }
                _ => {}
            }
        }

        let nonce = platform::generate_token(self.random.as_ref()).map_err(|error| {
            UiError::new(
                "engine.launch_failed",
                "engine",
                "无法生成管道握手随机数",
                Some(error.to_string()),
            )
        })?;
        let pipe_name = platform::generate_pipe_name(self.random.as_ref()).map_err(|error| {
            UiError::new(
                "engine.launch_failed",
                "engine",
                "无法生成管道名称",
                Some(error.to_string()),
            )
        })?;
        let gui_pid = std::process::id();
        let engine_path = engine::engine_path_for_executable(&self.executable);

        let service = Arc::clone(&self.service);
        let context = {
            let engine_path = engine_path.clone();
            let pipe_name = pipe_name.clone();
            let nonce = nonce.clone();
            tauri::async_runtime::spawn_blocking(move || {
                service.launch_context(engine_path, gui_pid, pipe_name, nonce)
            })
            .await
            .map_err(|error| {
                UiError::new(
                    "gui.task_failed",
                    "gui",
                    "读取启动配置失败",
                    Some(error.to_string()),
                )
            })??
        };

        // Pre-UAC preflight. Failure leaves the app in "已配置" and never
        // shows UAC (SPEC §18.2.2).
        let probe = Arc::clone(&self.probe);
        let webview = Arc::clone(&self.webview);
        let launch_fs = Arc::clone(&self.launch_fs);
        let preflight_context = context.clone();
        let probed = tauri::async_runtime::spawn_blocking(move || {
            engine::preflight(
                &preflight_context,
                probe.as_ref(),
                webview.as_ref(),
                launch_fs.as_ref(),
            )
        })
        .await
        .map_err(|error| {
            UiError::new(
                "gui.task_failed",
                "gui",
                "启动前检查失败",
                Some(error.to_string()),
            )
        })??;

        let generation = {
            let mut state = self.lock();
            state.machine.begin_start()?;
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        self.log_info("engine start requested; waiting for UAC");
        self.emit(&app);

        let runtime = Arc::clone(self);
        let app_for_task = app.clone();
        tauri::async_runtime::spawn(async move {
            runtime
                .run_start(app_for_task, context, probed, generation)
                .await;
        });
        Ok(self.view())
    }

    async fn run_start(
        self: Arc<Self>,
        app: AppHandle,
        context: engine::LaunchContext,
        probed: engine::EngineVersion,
        generation: u64,
    ) {
        let launcher = Arc::clone(&self.launcher);
        let launch_context = context.clone();
        let outcome =
            tauri::async_runtime::spawn_blocking(move || launcher.launch(&launch_context)).await;

        let process = match outcome {
            Ok(LaunchOutcome::Launched(process)) => process,
            Ok(LaunchOutcome::Cancelled) => {
                self.log_info("UAC cancelled");
                let mut state = self.lock();
                if state.generation == generation {
                    state.machine.uac_cancelled();
                }
                drop(state);
                self.emit(&app);
                return;
            }
            Ok(LaunchOutcome::Failed(error)) => {
                self.log_error(&format!("engine launch failed: {error}"));
                let mut state = self.lock();
                if state.generation == generation {
                    state.machine.launch_failed(error);
                }
                drop(state);
                self.emit(&app);
                return;
            }
            Err(error) => {
                let ui = UiError::new(
                    "engine.launch_failed",
                    "engine",
                    "启动引擎任务失败",
                    Some(error.to_string()),
                );
                self.log_error(&format!("engine launch task failed: {ui}"));
                let mut state = self.lock();
                if state.generation == generation {
                    state.machine.launch_failed(ui);
                }
                drop(state);
                self.emit(&app);
                return;
            }
        };

        let pid = process.pid();
        let (exit_tx, exit_rx) = tokio::sync::watch::channel(None::<u32>);
        {
            let mut state = self.lock();
            if state.generation != generation {
                return;
            }
            state.machine.engine_launched(pid);
            state.process = Some(Arc::clone(&process));
            state.exit = Some(exit_rx.clone());
        }
        self.log_info(&format!("engine launched pid={pid}"));
        self.emit(&app);
        self.spawn_exit_watcher(app.clone(), process, exit_tx, generation);

        // Wait for the engine's single pipe connection, then handshake.
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        let stream = loop {
            // A stop/close during startup cancels the attempt: returning drops
            // the pipe and the engine follows its disconnect path.
            if self.phase() != EnginePhase::Starting {
                return;
            }
            if let Some(code) = *exit_rx.borrow() {
                // The exit watcher already recorded the failure.
                self.log_error(&format!("engine exited before connecting: {code}"));
                return;
            }
            match self.connector.connect(&context.pipe_name).await {
                Ok(stream) => break Some(stream),
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => {
                    self.fail(
                        generation,
                        &app,
                        UiError::new(
                            "ipc.pipe",
                            "ipc",
                            "无法连接引擎管道",
                            Some(error.to_string()),
                        ),
                    );
                    break None;
                }
            }
        };
        let Some(stream) = stream else {
            return;
        };

        // `handshake_stream` owns the stream from here.
        let session =
            match ipc_client::handshake_stream(stream, &context.nonce, context.gui_pid).await {
                Ok(session) => session,
                Err(error) => {
                    self.fail(generation, &app, error);
                    return;
                }
            };

        // The process that completed the handshake must be the same build the
        // pre-UAC probe saw, otherwise the sidecar changed between checks.
        if session.info.engine_version != probed.engine_version {
            self.fail(
                generation,
                &app,
                UiError::new(
                    "ipc.protocol_mismatch",
                    "ipc",
                    "UAC 前后引擎版本不一致",
                    Some(format!(
                        "probe {} vs handshake {}",
                        probed.engine_version, session.info.engine_version
                    )),
                ),
            );
            return;
        }

        {
            let mut state = self.lock();
            if state.generation != generation || state.machine.view().phase != EnginePhase::Starting
            {
                // A stop/close raced the handshake; drop the session so the
                // engine sees a disconnect.
                return;
            }
            state.machine.hello_ack(
                session.info.engine_version.clone(),
                session.info.instance_id.clone(),
            );
            state.session = Some(session.handle.clone());
        }
        self.log_info(&format!(
            "engine handshake ok version={} instance={}",
            session.info.engine_version, session.info.instance_id
        ));
        self.emit(&app);

        // QueryStatus establishes the running panel and the event baseline.
        let status = loop {
            match session.handle.request(Command::QueryStatus).await {
                Ok(result) => match result.snapshot {
                    Some(snapshot) => break Ok(snapshot),
                    None => {
                        break Err(UiError::new(
                            "ipc.protocol_mismatch",
                            "ipc",
                            "QueryStatus 没有返回快照",
                            None,
                        ))
                    }
                },
                Err(error) if error.code == "ipc.busy" => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => break Err(error),
            }
        };
        match status {
            Ok(snapshot) => {
                let mut state = self.lock();
                if state.generation != generation
                    || state.machine.view().phase != EnginePhase::Starting
                {
                    return;
                }
                state.machine.mark_running(&snapshot);
                drop(state);
                self.log_info("engine running");
                self.emit(&app);
            }
            Err(error) => {
                self.fail(generation, &app, error);
                return;
            }
        }

        self.spawn_session_pump(app, session, generation);
    }

    fn spawn_exit_watcher(
        self: &Arc<Self>,
        app: AppHandle,
        process: Arc<dyn LaunchedProcess>,
        exit_tx: tokio::sync::watch::Sender<Option<u32>>,
        generation: u64,
    ) {
        let runtime = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let waited = tauri::async_runtime::spawn_blocking(move || process.wait(None)).await;
            let code = match waited {
                Ok(WaitOutcome::Exited(code)) => code,
                _ => u32::MAX,
            };
            let _ = exit_tx.send(Some(code));
            runtime.on_process_exit(&app, code, generation);
        });
    }

    fn spawn_session_pump(
        self: &Arc<Self>,
        app: AppHandle,
        session: ConnectedSession,
        generation: u64,
    ) {
        let runtime = Arc::clone(self);
        let handle = session.handle.clone();
        let mut events = session.events;
        let mut end = session.end;
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::select! {
                    event = events.recv() => {
                        match event {
                            Ok(SessionEvent::Event(sequenced)) => {
                                if let Ok(mut state) = runtime.state.lock() {
                                    if state.generation == generation {
                                        state.machine.note_event_seq(sequenced.seq.get());
                                    }
                                }
                                let _ = app.emit(ENGINE_EVENT, &sequenced);
                            }
                            Ok(SessionEvent::Gap { expected, got }) => {
                                runtime.log_error(&format!(
                                    "event gap: expected {expected}, got {got}; re-querying status"
                                ));
                                let _ = app.emit(ENGINE_GAP, (expected.to_string(), got.to_string()));
                                // Re-baseline with QueryStatus (SPEC §18.4.3). Retry
                                // if another request is in flight.
                                for _ in 0..20 {
                                    match handle.request(Command::QueryStatus).await {
                                        Ok(result) => {
                                            if let Some(snapshot) = result.snapshot {
                                                if let Ok(mut state) = runtime.state.lock() {
                                                    if state.generation == generation {
                                                        state.machine.apply_snapshot(&snapshot);
                                                    }
                                                }
                                                runtime.emit(&app);
                                            }
                                            break;
                                        }
                                        Err(error) if error.code == "ipc.busy" => {
                                            tokio::time::sleep(Duration::from_millis(50)).await;
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }
                            Ok(SessionEvent::InstanceChanged { instance_id, event_seq }) => {
                                runtime.log_info(&format!(
                                    "engine instance changed to {instance_id} at seq {event_seq}"
                                ));
                                if let Ok(mut state) = runtime.state.lock() {
                                    if state.generation == generation {
                                        state.machine.note_event_seq(event_seq.get());
                                    }
                                }
                                let _ = app.emit(
                                    ENGINE_INSTANCE_CHANGED,
                                    (instance_id, event_seq.to_string()),
                                );
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                // The UI fell behind. No replay: re-baseline from
                                // a fresh QueryStatus snapshot (SPEC §18.4.3).
                                runtime.log_error(&format!(
                                    "event receiver lagged by {skipped}; re-querying status"
                                ));
                                for _ in 0..20 {
                                    match handle.request(Command::QueryStatus).await {
                                        Ok(result) => {
                                            if let Some(snapshot) = result.snapshot {
                                                if let Ok(mut state) = runtime.state.lock() {
                                                    if state.generation == generation {
                                                        state.machine.apply_snapshot(&snapshot);
                                                    }
                                                }
                                                runtime.emit(&app);
                                            }
                                            break;
                                        }
                                        Err(error) if error.code == "ipc.busy" => {
                                            tokio::time::sleep(Duration::from_millis(50)).await;
                                        }
                                        Err(_) => break,
                                    }
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    changed = end.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let reason = end.borrow().clone();
                        match reason {
                            SessionEnd::Open | SessionEnd::StopAcknowledged => {}
                            SessionEnd::Closed => {
                                let stopping = {
                                    let state = runtime.lock();
                                    state.machine.view().phase == EnginePhase::Stopping
                                };
                                if !stopping {
                                    runtime.fail(
                                        generation,
                                        &app,
                                        UiError::new(
                                            "ipc.pipe",
                                            "ipc",
                                            "引擎管道已断开",
                                            None,
                                        ),
                                    );
                                }
                                break;
                            }
                            SessionEnd::Fatal(error) | SessionEnd::Protocol(error) => {
                                runtime.fail(generation, &app, error);
                                break;
                            }
                        }
                    }
                }
            }
        });
    }

    fn on_process_exit(self: &Arc<Self>, app: &AppHandle, code: u32, generation: u64) {
        let view = {
            let mut state = self.lock();
            if state.generation != generation {
                return;
            }
            state.process = None;
            state.session = None;
            state.exit = None;
            state.machine.process_exited(code);
            state.machine.view().clone()
        };
        self.log_info(&format!(
            "engine process exited code={code} phase={}",
            view.phase.as_str()
        ));
        let _ = app.emit(ENGINE_CHANGED, view);
    }

    fn fail(self: &Arc<Self>, generation: u64, app: &AppHandle, error: UiError) {
        self.log_error(&format!("engine failure: {error}"));
        let mut state = self.lock();
        if state.generation == generation {
            state.machine.fatal(error);
            state.session = None;
            state.process = None;
        }
        drop(state);
        self.emit(app);
    }

    /// Stop the engine and wait up to [`STOP_TIMEOUT`] for the process.
    ///
    /// On timeout the phase stays `Stopping` with the “引擎未退出” notice; it
    /// never reports a fake success.
    pub async fn stop(self: &Arc<Self>, app: &AppHandle) -> Result<EngineView, UiError> {
        let (phase, session, exit) = {
            let mut state = self.lock();
            let phase = state.machine.view().phase;
            match phase {
                EnginePhase::Running | EnginePhase::Starting => {
                    state.machine.begin_stop()?;
                }
                EnginePhase::Stopping => {}
                _ => {
                    return Err(UiError::new(
                        "engine.not_running",
                        "engine",
                        "引擎未运行",
                        None,
                    ))
                }
            }
            (
                state.machine.view().phase,
                state.session.clone(),
                state.exit.clone(),
            )
        };
        self.log_info("engine stop requested");
        self.emit(app);
        if phase == EnginePhase::Stopping {
            if let Some(session) = session {
                if let Err(error) = session.stop().await {
                    self.log_error(&format!("stop frame failed: {error}"));
                }
            }
        }
        if let Some(mut exit) = exit {
            let result = tokio::time::timeout(STOP_TIMEOUT, async move {
                loop {
                    if exit.borrow().is_some() {
                        return;
                    }
                    if exit.changed().await.is_err() {
                        return;
                    }
                }
            })
            .await;
            if result.is_err() {
                let mut state = self.lock();
                state.machine.stop_timed_out();
                drop(state);
                self.emit(app);
                return Ok(self.view());
            }
        }
        Ok(self.view())
    }

    /// Drop a UAC-cancelled / engine-error notice.
    pub fn dismiss_notice(&self, app: &AppHandle) -> EngineView {
        {
            let mut state = self.lock();
            state.machine.dismiss_notice();
        }
        self.emit(app);
        self.view()
    }

    /// Stop for window close.
    pub async fn stop_for_close(self: &Arc<Self>, app: &AppHandle) {
        let view = self.view();
        // The previous stop already timed out; do not make the user wait the
        // same 15 s again just to close the window.
        if view.phase == EnginePhase::Stopping && view.stop_timeout {
            return;
        }
        if matches!(
            view.phase,
            EnginePhase::Running | EnginePhase::Starting | EnginePhase::Stopping
        ) {
            let _ = self.stop(app).await;
        }
    }
}

fn not_running() -> UiError {
    UiError::new("engine.not_running", "engine", "引擎未运行", None)
}

#[async_trait::async_trait]
impl PairingBackend for EngineRuntime {
    async fn request(&self, command: Command) -> Result<CommandResult, UiError> {
        self.send_command(command).await
    }
}
