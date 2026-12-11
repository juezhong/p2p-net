//! Android in-process engine runtime (tickets 068/069, SPEC §19.2–§19.5).
//!
//! The `VpnService` owns the Android VPN lifecycle and hands the detached TUN
//! fd to [`FdTunProvider`]; this runtime owns the `net-core` engine and maps it
//! onto the same [`GuiRuntime`] seam the Windows sidecar implements. There is
//! no sidecar, no named pipe and no UAC on Android.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jni::objects::GlobalRef;
use jni::JavaVM;
use net_core::config::load_config;
use net_core::domain::Command;
use net_core::embedded::{
    CommandResult, Engine, EngineHandle, EngineOptions, EngineSnapshot, FileConfigStore, Seq,
    SequencedEvent,
};
use net_core::error::UiError;
use tokio::sync::broadcast::error::RecvError;

use p2p_net_gui_core::app::{AppService, AppSnapshot, Diagnostics};
use p2p_net_gui_core::engine::{self, CloseAction, EnginePhase, EngineStatusSummary, EngineView};
use p2p_net_gui_core::gui_log::GuiLog;
use p2p_net_gui_core::pairing::PairingBackend;
use p2p_net_gui_core::runtime::{GuiRuntime, RuntimeEvents};

use crate::android::FdTunProvider;

/// Runtime state guarded by one mutex; never held across an `.await`.
struct State {
    phase: EnginePhase,
    message: Option<UiError>,
    engine: Option<Engine>,
    handle: Option<EngineHandle>,
    event_seq: String,
    instance_id: Option<String>,
    status: Option<EngineStatusSummary>,
    local_network: bool,
}

/// Android runtime: one engine, one TUN fd, one foreground service.
#[derive(Clone)]
pub struct AndroidRuntime {
    service: Arc<AppService>,
    state: Arc<Mutex<State>>,
    // Replaceable: a rebuilt WebView brings a new AppHandle (SPEC §19.2).
    events: Arc<Mutex<Arc<dyn RuntimeEvents>>>,
    log: Option<GuiLog>,
}

impl AndroidRuntime {
    /// Build the runtime. The Activity/JVM are resolved lazily from
    /// `nativeAttach`, because Tauri setup runs before `MainActivity.onCreate`
    /// finishes (SPEC §19.2).
    pub fn new(
        service: Arc<AppService>,
        events: Arc<dyn RuntimeEvents>,
        log: Option<GuiLog>,
    ) -> Self {
        Self {
            service,
            state: Arc::new(Mutex::new(State {
                phase: EnginePhase::Stopped,
                message: None,
                engine: None,
                handle: None,
                event_seq: "0".to_string(),
                instance_id: None,
                status: None,
                local_network: true,
            })),
            events: Arc::new(Mutex::new(events)),
            log,
        }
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

    /// The Activity/JVM captured by `nativeAttach`.
    fn endpoint(&self) -> Result<(Arc<JavaVM>, Arc<Mutex<GlobalRef>>), UiError> {
        crate::android::endpoint().ok_or_else(|| {
            UiError::new(
                "vpn.no_activity",
                "engine",
                "Android 界面尚未就绪，请重试",
                None,
            )
        })
    }

    /// Point later events at the current shell (after an Activity rebuild).
    pub fn set_events(&self, events: Arc<dyn RuntimeEvents>) {
        if let Ok(mut slot) = self.events.lock() {
            *slot = events;
        }
    }

    /// Record the Android 17 same-LAN permission state and tell the UI.
    pub fn set_local_network(&self, granted: bool) {
        self.lock().local_network = granted;
        if let Ok(events) = self.events.lock() {
            events.local_network_changed(granted);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn emit(&self) {
        let view = self.view();
        if let Ok(events) = self.events.lock() {
            events.engine_changed(&view);
        }
    }

    fn emit_event(&self, event: &SequencedEvent) {
        if let Ok(events) = self.events.lock() {
            events.engine_event(event);
        }
    }

    fn emit_gap(&self) {
        if let Ok(events) = self.events.lock() {
            events.engine_gap(Seq::ZERO, Seq::ZERO);
        }
    }

    /// Ask the Activity to request VPN consent and start the foreground service.
    fn activity_start_vpn(&self, address: &str) -> Result<(), UiError> {
        let (vm, activity) = self.endpoint()?;
        let mut env = vm.attach_current_thread().map_err(|error| {
            UiError::new(
                "vpn.jni",
                "engine",
                "无法连接 Android 运行时",
                Some(error.to_string()),
            )
        })?;
        let address = env.new_string(address).map_err(|error| {
            UiError::new(
                "vpn.jni",
                "engine",
                "无法传递本机地址",
                Some(error.to_string()),
            )
        })?;
        let activity = activity
            .lock()
            .map_err(|_| UiError::new("vpn.jni", "engine", "Android 运行时已失效", None))?;
        let argument = jni::objects::JObject::from(address);
        env.call_method(
            activity.as_obj(),
            "startVpnService",
            "(Ljava/lang/String;)V",
            &[jni::objects::JValue::Object(&argument)],
        )
        .map_err(|error| {
            UiError::new(
                "vpn.start_failed",
                "engine",
                "无法启动 VPN 服务",
                Some(error.to_string()),
            )
        })?;
        Ok(())
    }

    fn activity_stop_vpn(&self) {
        let Ok((vm, activity)) = self.endpoint() else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };
        let Ok(activity) = activity.lock() else {
            return;
        };
        let _ = env.call_method(activity.as_obj(), "stopVpnService", "()V", &[]);
    }

    /// Called by the `VpnService` after `establish()`/`detachFd()`.
    pub async fn start_engine(&self, fd: i32, data_dir: String, hostname: String) {
        // The GUI-local display name wins over the device model (SPEC §19.6).
        let hostname = self
            .service
            .snapshot()
            .local_display_name
            .unwrap_or(hostname);
        let config_path = PathBuf::from(&data_dir).join("config.toml");
        let config = match load_config(&config_path) {
            Ok(config) => config,
            Err(error) => {
                self.fail(UiError::new(
                    "vpn.config",
                    "config",
                    "无法读取配置，请先完成配置向导",
                    Some(error.to_string()),
                ));
                self.activity_stop_vpn();
                return;
            }
        };
        let options = EngineOptions::new()
            .with_config_store(Arc::new(FileConfigStore::new(config_path)))
            .with_hostname(hostname);
        self.log_info("android engine starting");
        match Engine::start(config, FdTunProvider::new(fd), options).await {
            Ok(engine) => {
                let handle = engine.handle();
                let (snapshot, receiver) = handle.subscribe().await;
                {
                    let mut state = self.lock();
                    state.engine = Some(engine);
                    state.handle = Some(handle);
                    state.phase = EnginePhase::Running;
                    state.message = None;
                    state.event_seq = snapshot.event_seq.get().to_string();
                    state.instance_id = Some(snapshot.instance_id.clone());
                    state.status = Some(EngineStatusSummary::from(&snapshot));
                }
                self.log_info("android engine running");
                self.emit();
                self.spawn_event_pump(receiver);
            }
            Err(error) => {
                self.log_error(&format!("android engine start failed: {error}"));
                self.fail(error.ui());
                self.activity_stop_vpn();
            }
        }
    }

    fn spawn_event_pump(&self, mut receiver: tokio::sync::broadcast::Receiver<SequencedEvent>) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => {
                        runtime.lock().event_seq = event.seq.get().to_string();
                        runtime.emit_event(&event);
                    }
                    Err(RecvError::Lagged(_)) => {
                        // No replay: the frontend re-baselines with QueryStatus.
                        runtime.emit_gap();
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    /// The foreground notification's "disconnect" action stops the tunnel.
    pub fn disconnect_requested(&self) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            let _ = GuiRuntime::stop(&runtime).await;
        });
    }

    /// The default network changed; the link layer reconnects on its own and
    /// the UI re-baselines from `QueryStatus`.
    pub fn network_changed(&self) {
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            let _ = GuiRuntime::refresh_view(&runtime).await;
        });
    }

    /// The system revoked the VPN or another VPN took over.
    pub fn revoked(&self) {
        let engine = {
            let mut state = self.lock();
            state.phase = EnginePhase::Stopping;
            state.engine.take()
        };
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(engine) = engine {
                engine.shutdown().await;
            }
            {
                let mut state = runtime.lock();
                state.handle = None;
                state.phase = EnginePhase::Stopped;
                state.message = None;
                state.status = None;
                state.instance_id = None;
            }
            runtime.emit();
        });
    }

    /// A start failure reported by the Kotlin service (consent denied, no fd).
    pub fn fail_with(&self, code: &str, message: &str) {
        let error = UiError::new(code, "engine", message, None);
        if code == "vpn.denied" {
            // Denial is a user choice, not an engine crash (SPEC §19.5).
            {
                let mut state = self.lock();
                state.phase = EnginePhase::Stopped;
                state.message = Some(error);
                state.engine = None;
                state.handle = None;
                state.status = None;
                state.instance_id = None;
            }
            self.emit();
            return;
        }
        self.fail(error);
        self.activity_stop_vpn();
    }

    fn fail(&self, error: UiError) {
        {
            let mut state = self.lock();
            state.phase = EnginePhase::EngineError;
            state.message = Some(error);
            state.engine = None;
            state.handle = None;
            state.status = None;
            state.instance_id = None;
        }
        self.emit();
    }
}

fn view_from_snapshot(snapshot: &EngineSnapshot) -> EngineView {
    EngineView {
        phase: EnginePhase::Running,
        message: None,
        engine_pid: None,
        engine_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        instance_id: Some(snapshot.instance_id.clone()),
        event_seq: Some(snapshot.event_seq.get().to_string()),
        exit_code: None,
        stop_timeout: false,
        status: Some(EngineStatusSummary::from(snapshot)),
    }
}

fn not_running() -> UiError {
    UiError::new("engine.not_running", "engine", "引擎未运行", None)
}

#[async_trait]
impl GuiRuntime for AndroidRuntime {
    fn view(&self) -> EngineView {
        let state = self.lock();
        EngineView {
            phase: state.phase,
            message: state.message.clone(),
            engine_pid: None,
            engine_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            instance_id: state.instance_id.clone(),
            event_seq: Some(state.event_seq.clone()),
            exit_code: None,
            stop_timeout: false,
            status: state.status.clone(),
        }
    }

    fn phase(&self) -> EnginePhase {
        self.lock().phase
    }

    fn service(&self) -> Arc<AppService> {
        Arc::clone(&self.service)
    }

    fn app_snapshot(&self) -> AppSnapshot {
        let view = self.view();
        let mut snapshot = self.service.snapshot();
        snapshot.engine = view;
        snapshot
    }

    fn diagnostics(&self) -> Diagnostics {
        let view = self.view();
        let mut diagnostics = self.service.diagnostics();
        diagnostics.engine = view;
        diagnostics
    }

    fn close_action(&self, wizard_dirty: bool) -> CloseAction {
        engine::close_action(self.phase(), wizard_dirty)
    }

    async fn send_command(&self, command: Command) -> Result<CommandResult, UiError> {
        let handle = self.lock().handle.clone().ok_or_else(not_running)?;
        Ok(handle.send(command).await)
    }

    async fn refresh_view(&self) -> Result<EngineView, UiError> {
        let handle = self.lock().handle.clone().ok_or_else(not_running)?;
        let result = handle.send(Command::QueryStatus).await;
        if let Some(error) = result.error {
            return Err(error);
        }
        let snapshot = result.snapshot.ok_or_else(|| {
            UiError::new(
                "ipc.protocol_mismatch",
                "ipc",
                "QueryStatus 没有返回快照",
                None,
            )
        })?;
        {
            let mut state = self.lock();
            state.status = Some(EngineStatusSummary::from(&snapshot));
            state.event_seq = snapshot.event_seq.get().to_string();
            state.instance_id = Some(snapshot.instance_id.clone());
            if state.phase == EnginePhase::Starting {
                state.phase = EnginePhase::Running;
            }
        }
        self.emit();
        Ok(view_from_snapshot(&snapshot))
    }

    async fn recover_session(&self) -> Result<EngineView, UiError> {
        self.refresh_view().await
    }

    async fn start(&self) -> Result<EngineView, UiError> {
        {
            let state = self.lock();
            match state.phase {
                EnginePhase::Stopping => {
                    return Err(UiError::new(
                        "engine.already_running",
                        "engine",
                        "引擎正在退出，请稍候重试",
                        None,
                    ))
                }
                EnginePhase::Starting | EnginePhase::Running => return Ok(self.view()),
                _ => {}
            }
        }
        let address = self.service.local_virtual_ip()?;
        {
            let mut state = self.lock();
            state.phase = EnginePhase::Starting;
            state.message = None;
        }
        self.emit();
        if let Err(error) = self.activity_start_vpn(&address.to_string()) {
            self.fail(error.clone());
            return Err(error);
        }
        Ok(self.view())
    }

    async fn stop(&self) -> Result<EngineView, UiError> {
        let engine = {
            let mut state = self.lock();
            match state.phase {
                EnginePhase::Running | EnginePhase::Starting => {
                    state.phase = EnginePhase::Stopping;
                }
                EnginePhase::Stopping => {}
                _ => return Err(not_running()),
            }
            state.engine.take()
        };
        self.log_info("android engine stopping");
        self.emit();
        if let Some(engine) = engine {
            engine.shutdown().await;
        }
        self.activity_stop_vpn();
        self.log_info("android engine stopped");
        {
            let mut state = self.lock();
            state.handle = None;
            state.phase = EnginePhase::Stopped;
            state.message = None;
            state.status = None;
            state.instance_id = None;
        }
        self.emit();
        Ok(self.view())
    }

    fn dismiss_notice(&self) -> EngineView {
        {
            let mut state = self.lock();
            state.message = None;
            if state.phase == EnginePhase::EngineError {
                state.phase = EnginePhase::Stopped;
            }
        }
        self.emit();
        self.view()
    }

    async fn stop_for_close(&self) {
        if matches!(
            self.phase(),
            EnginePhase::Running | EnginePhase::Starting | EnginePhase::Stopping
        ) {
            let _ = self.stop().await;
        }
    }

    fn local_network_available(&self) -> bool {
        self.lock().local_network
    }

    fn pairing_backend(self: Arc<Self>) -> Arc<dyn PairingBackend> {
        self
    }
}

#[async_trait]
impl PairingBackend for AndroidRuntime {
    async fn request(&self, command: Command) -> Result<CommandResult, UiError> {
        self.send_command(command).await
    }
}
