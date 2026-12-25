//! Engine launch, preflight and the global lifecycle state machine
//! (ticket 058, SPEC §18.2.2–§18.2.4, §18.7.2).
//!
//! Everything here is platform-neutral: the OS-specific `ShellExecuteExW`
//! launcher, engine `--version` probe, WebView2 probe and named-pipe connector
//! live behind traits and are implemented under `cfg(windows)` in
//! [`crate::platform`]. That keeps the transition rules and the pre-UAC
//! preflight testable on Linux.
//!
//! The GUI never uses `cmd.exe` or `std::process::Command` to start the
//! privileged engine: launching is the job of [`EngineLauncher`], whose Windows
//! implementation uses `ShellExecuteExW(verb="runas", ...)` and keeps the
//! process handle.

use std::path::{Path, PathBuf};
use std::time::Duration;

use net_core::config::NetworkConfig;
use net_core::domain::SessionState;
use net_core::embedded::EngineSnapshot;
use net_core::error::UiError;
use net_core::ipc::PIPE_PROTOCOL_VERSION;
use serde::Serialize;

use crate::pairing::{
    peer_rows, reservation_rows, session_overview, PeerRow, ReservationRow, SessionOverview,
};

/// Engine process exit codes (SPEC §18.2.5).
///
/// Mirrors the constants in `net-engine` without taking a build dependency on
/// that crate; sharing the names here removes magic numbers from the GUI.
pub mod exit_code {
    /// Normal stop.
    pub const SUCCESS: u32 = 0;
    /// Invalid arguments/configuration.
    pub const USAGE: u32 = 2;
    /// Token was not elevated.
    pub const NOT_ELEVATED: u32 = 10;
    /// Post-UAC preflight failed.
    pub const PREFLIGHT: u32 = 11;
    /// Another engine holds the instance mutex.
    pub const ALREADY_RUNNING: u32 = 12;
    /// Pipe/handshake/protocol failure.
    pub const IPC: u32 = 13;
    /// Fatal runtime error.
    pub const RUNTIME_FATAL: u32 = 14;
    /// GUI absent or connect timeout (clean exit path).
    pub const GUI_ABSENT: u32 = 15;
    /// Cleanup incomplete.
    pub const CLEANUP_INCOMPLETE: u32 = 16;
}

/// How long the GUI waits for the engine process to exit after `stop`.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// How long the engine waits for the GUI connection (SPEC §18.2.4).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Global engine phase; a refinement of the SPEC §18.7.2 table for the
/// configured branch. The configuration phases (`needs_data_dir`,
/// `unconfigured`, `configured`, `config_invalid`) stay in
/// [`crate::app::AppSnapshot::phase`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EnginePhase {
    /// Config exists, no engine process.
    #[default]
    Stopped,
    /// The UAC system prompt is up; the application cannot click it.
    WaitingUac,
    /// Engine process launched, pipe not yet handshaken/ready.
    Starting,
    /// Engine and TUN are running.
    Running,
    /// `stop` sent; waiting for cleanup and process exit.
    Stopping,
    /// UAC was cancelled or elevation failed; configuration is unchanged.
    NeedsAdmin,
    /// Engine crashed, preflight failed or IPC failed; no auto-restart.
    EngineError,
}

impl EnginePhase {
    /// Stable lowercase name for logs and tests.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::WaitingUac => "waiting_uac",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::NeedsAdmin => "needs_admin",
            Self::EngineError => "engine_error",
        }
    }

    /// Whether a process is (or may be) alive.
    pub fn is_live(self) -> bool {
        matches!(
            self,
            Self::WaitingUac | Self::Starting | Self::Running | Self::Stopping
        )
    }

    /// Whether the user may request a new start.
    pub fn can_start(self) -> bool {
        matches!(self, Self::Stopped | Self::NeedsAdmin | Self::EngineError)
    }
}

pub(crate) fn serialize_counter<S: serde::Serializer>(
    value: &u64,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if *value >= 1 << 53 {
        serializer.collect_str(value)
    } else {
        serializer.serialize_u64(*value)
    }
}

/// Compact engine status shown by the running panel and diagnostics. Built from
/// [`EngineSnapshot::status`] so the frontend never names a `net-core` runtime
/// type it cannot serialize.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct EngineStatusSummary {
    /// `starting`/`running`/`stopping`/`stopped`.
    pub engine_state: String,
    /// Configured peers.
    pub peer_total: usize,
    /// Peers whose session is `connected`.
    pub peer_connected: usize,
    /// Connected peers whose address-book write failed.
    pub unpersisted_peers: usize,
    /// Data-plane drop counters (diagnostics).
    #[serde(serialize_with = "serialize_counter")]
    pub drop_unknown_address: u64,
    /// Packets to configured peers with no session.
    #[serde(serialize_with = "serialize_counter")]
    pub drop_peer_offline: u64,
    /// Malformed packets.
    #[serde(serialize_with = "serialize_counter")]
    pub drop_invalid: u64,
    /// Peer rows with per-row state, statistics and allowed actions.
    pub peers: Vec<PeerRow>,
    /// Engine-reported reservations (add-member selection).
    pub reservations: Vec<ReservationRow>,
    /// Running-console overview; a single failed peer never escalates the
    /// global engine phase (SPEC §18.7.2).
    pub overview: SessionOverview,
}

impl From<&EngineSnapshot> for EngineStatusSummary {
    fn from(snapshot: &EngineSnapshot) -> Self {
        let status = &snapshot.status;
        let peers = peer_rows(snapshot);
        Self {
            engine_state: status.engine.as_str().to_string(),
            peer_total: status.peers.len(),
            peer_connected: status
                .peers
                .iter()
                .filter(|peer| peer.state == SessionState::Connected)
                .count(),
            unpersisted_peers: status.unpersisted_peers.len(),
            drop_unknown_address: status.drop_unknown_address,
            drop_peer_offline: status.drop_peer_offline,
            drop_invalid: status.drop_invalid,
            overview: session_overview(&peers),
            reservations: reservation_rows(snapshot),
            peers,
        }
    }
}

/// Engine view attached to every application snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct EngineView {
    /// Current global engine phase.
    pub phase: EnginePhase,
    /// Actionable error/last notice (UAC cancelled, crash, preflight failure).
    pub message: Option<UiError>,
    /// Engine process id, when launched.
    pub engine_pid: Option<u32>,
    /// `hello_ack.engine_version`.
    pub engine_version: Option<String>,
    /// `hello_ack.instance_id` (32 hex).
    pub instance_id: Option<String>,
    /// Highest observed event sequence, as a decimal string.
    pub event_seq: Option<String>,
    /// Last engine process exit code, shown with the error page and diagnostics.
    ///
    /// `None` while no process has exited and after a clean stop/restart.
    pub exit_code: Option<u32>,
    /// `stop` exceeded [`STOP_TIMEOUT`]; the engine may still be cleaning up.
    pub stop_timeout: bool,
    /// Last `QueryStatus` summary.
    pub status: Option<EngineStatusSummary>,
}

impl EngineView {
    /// A stopped engine with no message.
    pub fn stopped() -> Self {
        Self::default()
    }

    /// Replace the phase and clear any previous message.
    pub fn transition(&mut self, phase: EnginePhase) {
        self.phase = phase;
        self.stop_timeout = false;
        if matches!(
            phase,
            EnginePhase::Stopped
                | EnginePhase::WaitingUac
                | EnginePhase::Starting
                | EnginePhase::Running
        ) {
            self.message = None;
        }
    }
}

/// Pure lifecycle state machine. Invalid transitions are ignored (the engine
/// is the source of truth), except for a second `start` while the previous
/// engine is still exiting, which returns a specific error.
#[derive(Debug, Clone, Default)]
pub struct EngineStateMachine {
    view: EngineView,
}

impl EngineStateMachine {
    /// Fresh stopped machine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Current view.
    pub fn view(&self) -> &EngineView {
        &self.view
    }

    /// Request a start (preflight has already passed). `Stopping` refuses with
    /// the “engine is exiting” message required by SPEC §18.2.4.
    pub fn begin_start(&mut self) -> Result<(), UiError> {
        match self.view.phase {
            EnginePhase::Stopping => Err(UiError::new(
                "engine.already_running",
                "engine",
                "引擎正在退出，请稍候重试",
                None,
            )),
            EnginePhase::WaitingUac | EnginePhase::Starting | EnginePhase::Running => Ok(()),
            EnginePhase::Stopped | EnginePhase::NeedsAdmin | EnginePhase::EngineError => {
                self.view = EngineView {
                    phase: EnginePhase::WaitingUac,
                    ..EngineView::default()
                };
                Ok(())
            }
        }
    }

    /// The user allowed UAC; the engine process is about to launch.
    pub fn uac_allowed(&mut self) {
        if self.view.phase == EnginePhase::WaitingUac {
            self.view.transition(EnginePhase::Starting);
        }
    }

    /// The user cancelled UAC (`ERROR_CANCELLED` 1223) or elevation failed.
    /// Configuration is unchanged; the main action is “重新请求授权”.
    pub fn uac_cancelled(&mut self) {
        if matches!(
            self.view.phase,
            EnginePhase::WaitingUac | EnginePhase::Starting
        ) {
            self.view.phase = EnginePhase::NeedsAdmin;
            self.view.message = Some(UiError::new(
                "uac.cancelled",
                "uac",
                "需要管理员授权才能启动网络",
                Some("用户取消了 UAC 授权或提权失败".to_string()),
            ));
            self.view.engine_pid = None;
        }
    }

    /// `ShellExecuteExW` failed for a reason other than cancellation.
    pub fn launch_failed(&mut self, error: UiError) {
        if self.view.phase.is_live() {
            self.view.phase = EnginePhase::EngineError;
            self.view.message = Some(error);
            self.view.engine_pid = None;
        }
    }

    /// Record the launched engine process.
    pub fn engine_launched(&mut self, pid: u32) {
        if matches!(
            self.view.phase,
            EnginePhase::WaitingUac | EnginePhase::Starting
        ) {
            self.view.phase = EnginePhase::Starting;
            self.view.engine_pid = Some(pid);
        }
    }

    /// `hello_ack` succeeded; the engine is handshaken but may still be running
    /// its post-UAC preflight. `QueryStatus` decides when we show “运行中”.
    pub fn hello_ack(&mut self, engine_version: String, instance_id: String) {
        if matches!(
            self.view.phase,
            EnginePhase::WaitingUac | EnginePhase::Starting
        ) {
            self.view.phase = EnginePhase::Starting;
            self.view.engine_version = Some(engine_version);
            self.view.instance_id = Some(instance_id);
        }
    }

    /// Successful `QueryStatus`: the engine and TUN are ready.
    pub fn mark_running(&mut self, snapshot: &EngineSnapshot) {
        if self.view.phase == EnginePhase::Starting {
            self.view.phase = EnginePhase::Running;
            self.view.message = None;
        }
        self.apply_snapshot(snapshot);
    }

    /// Merge a status snapshot (also used while running).
    pub fn apply_snapshot(&mut self, snapshot: &EngineSnapshot) {
        self.view.instance_id = Some(snapshot.instance_id.clone());
        self.view.event_seq = Some(snapshot.event_seq.to_string());
        self.view.status = Some(EngineStatusSummary::from(snapshot));
    }

    /// Update the highest observed event sequence.
    pub fn note_event_seq(&mut self, seq: u64) {
        self.view.event_seq = Some(seq.to_string());
    }

    /// Engine-side fatal frame or a post-UAC preflight failure.
    pub fn fatal(&mut self, error: UiError) {
        if self.view.phase != EnginePhase::Stopped {
            self.view.phase = EnginePhase::EngineError;
            self.view.message = Some(error);
        }
    }

    /// Request a stop; from `Starting`/`Running` this enters `Stopping`.
    pub fn begin_stop(&mut self) -> Result<(), UiError> {
        match self.view.phase {
            EnginePhase::Starting | EnginePhase::Running => {
                self.view.transition(EnginePhase::Stopping);
                Ok(())
            }
            EnginePhase::Stopping => Ok(()),
            _ => Err(UiError::new(
                "engine.not_running",
                "engine",
                "引擎未运行",
                None,
            )),
        }
    }

    /// The `stop` frame was acknowledged; cleanup continues.
    pub fn stop_acknowledged(&mut self) {
        if matches!(
            self.view.phase,
            EnginePhase::Starting | EnginePhase::Running
        ) {
            self.view.phase = EnginePhase::Stopping;
        }
    }

    /// `WaitForSingleObject` exceeded [`STOP_TIMEOUT`]. Do not fake success:
    /// stay in `Stopping` with the “引擎未退出” notice.
    pub fn stop_timed_out(&mut self) {
        if self.view.phase == EnginePhase::Stopping {
            self.view.stop_timeout = true;
            self.view.message = Some(UiError::new(
                "engine.stop_timeout",
                "engine",
                "引擎未退出，可能仍在清理虚拟网卡与路由",
                Some(format!("已等待 {} 秒", STOP_TIMEOUT.as_secs())),
            ));
        }
    }

    /// The process exited (any phase). A clean exit while stopping returns to
    /// the configured console; anything else becomes an engine error.
    pub fn process_exited(&mut self, code: u32) {
        let was_stopping = self.view.phase == EnginePhase::Stopping;
        let already_failed = self.view.phase == EnginePhase::EngineError;
        self.view.engine_pid = None;
        self.view.status = None;
        self.view.exit_code = Some(code);
        if was_stopping && code == exit_code::SUCCESS {
            self.view = EngineView::stopped();
            return;
        }

        if already_failed {
            // A specific `fatal` frame or launch/handshake error is more useful
            // than a generic exit-code message; keep it but now also expose the
            // exit code. A clean exit after a fatal frame is still an error.
            return;
        }
        match code {
            exit_code::CLEANUP_INCOMPLETE => self.fatal(UiError::new(
                "engine.cleanup_incomplete",
                "engine",
                "引擎清理未完成，适配器或路由可能残留",
                None,
            )),
            _ => self.fatal(exit_code_error(code)),
        }
    }

    /// Drop a UAC-cancelled / engine-error notice and return to the configured
    /// console without touching the configuration.
    pub fn dismiss_notice(&mut self) {
        if matches!(
            self.view.phase,
            EnginePhase::NeedsAdmin | EnginePhase::EngineError
        ) {
            self.view = EngineView::stopped();
        }
    }
}

/// Map SPEC §18.2.5 engine exit codes onto stable UI errors.
pub fn exit_code_error(code: u32) -> UiError {
    match code {
        exit_code::USAGE => UiError::new(
            "engine.preflight_failed",
            "engine",
            "引擎拒绝启动参数或配置无效",
            Some(format!("退出码 {code}")),
        ),
        exit_code::NOT_ELEVATED => UiError::new(
            "engine.not_elevated",
            "engine",
            "引擎没有管理员权限",
            Some(format!("退出码 {code}")),
        ),
        exit_code::PREFLIGHT => UiError::new(
            "engine.preflight_failed",
            "engine",
            "引擎在 UAC 后自检失败",
            Some(format!("退出码 {code}")),
        ),
        exit_code::ALREADY_RUNNING => UiError::new(
            "engine.already_running",
            "engine",
            "已有引擎在运行或正在退出，请稍候重试",
            Some(format!("退出码 {code}")),
        ),
        exit_code::IPC => UiError::new(
            "ipc.handshake",
            "ipc",
            "引擎管道握手失败",
            Some(format!("退出码 {code}")),
        ),
        exit_code::RUNTIME_FATAL => UiError::new(
            "engine.runtime_fatal",
            "engine",
            "引擎运行时发生致命错误",
            Some(format!("退出码 {code}")),
        ),
        exit_code::GUI_ABSENT => UiError::new(
            "ipc.pipe",
            "ipc",
            "引擎在 GUI 连接前退出",
            Some(format!("退出码 {code}")),
        ),
        exit_code::CLEANUP_INCOMPLETE => UiError::new(
            "engine.cleanup_incomplete",
            "engine",
            "引擎清理未完成",
            Some(format!("退出码 {code}")),
        ),
        exit_code::SUCCESS => UiError::new(
            "engine.exited_unexpectedly",
            "engine",
            "引擎已退出",
            Some("未收到停止请求".to_string()),
        ),
        other => UiError::new(
            "engine.runtime_fatal",
            "engine",
            "引擎意外退出",
            Some(format!("退出码 {other}")),
        ),
    }
}

/// Everything needed to build the engine command line and preflight it.
#[derive(Debug, Clone)]
pub struct LaunchContext {
    /// Absolute `<install>\net-engine.exe`.
    pub engine_path: PathBuf,
    /// Absolute `config.toml`.
    pub config_path: PathBuf,
    /// Absolute data directory.
    pub data_dir: PathBuf,
    /// Absolute log directory.
    pub log_dir: PathBuf,
    /// Parsed and validated configuration.
    pub config: NetworkConfig,
    /// GUI-local display name; becomes `EngineOptions.hostname`.
    pub display_name: Option<String>,
    /// Current GUI process id (`--gui-pid`).
    pub gui_pid: u32,
    /// `\\.\pipe\p2p-net-<32 hex>`.
    pub pipe_name: String,
    /// 32-hex nonce.
    pub nonce: String,
}

impl LaunchContext {
    /// Arguments after the executable, in a stable order. Every path is
    /// absolute (SPEC §18.2.2).
    pub fn arguments(&self) -> Vec<String> {
        let mut arguments = vec![
            "--pipe".to_string(),
            self.pipe_name.clone(),
            "--nonce".to_string(),
            self.nonce.clone(),
            "--gui-pid".to_string(),
            self.gui_pid.to_string(),
            "--protocol-version".to_string(),
            PIPE_PROTOCOL_VERSION.to_string(),
            "--config".to_string(),
            self.config_path.to_string_lossy().into_owned(),
            "--data-dir".to_string(),
            self.data_dir.to_string_lossy().into_owned(),
            "--log-dir".to_string(),
            self.log_dir.to_string_lossy().into_owned(),
        ];
        // The GUI-local display name lives in HKCU, which an elevated engine
        // running as another administrator cannot reliably read (ticket 057).
        if let Some(name) = &self.display_name {
            arguments.push("--display-name".to_string());
            arguments.push(name.clone());
        }
        arguments
    }

    /// One `lpParameters` string with Windows quoting, safe for spaces and
    /// Chinese paths.
    pub fn parameters(&self) -> String {
        self.arguments()
            .iter()
            .map(|argument| quote_windows_argument(argument))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Quote one Windows command-line argument per the `CommandLineToArgvW` rules.
///
/// Arguments without spaces, tabs, quotes or a leading quote are returned
/// unchanged. Backslashes are only special immediately before a quote, and a
/// trailing backslash must be doubled so it does not escape the closing quote.
pub fn quote_windows_argument(argument: &str) -> String {
    let needs_quotes = argument.is_empty()
        || argument
            .chars()
            .any(|ch| matches!(ch, ' ' | '\t' | '"' | '\n' | '\u{0b}'));
    if !needs_quotes {
        return argument.to_string();
    }
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in argument.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
                quoted.push('\\');
            }
            '"' => {
                for _ in 0..=backslashes {
                    quoted.push('\\');
                }
                quoted.push('"');
                backslashes = 0;
            }
            other => {
                backslashes = 0;
                quoted.push(other);
            }
        }
    }
    for _ in 0..backslashes {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

/// Parsed `net-engine --version` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineVersion {
    /// Package version, for example `0.2.0`.
    pub engine_version: String,
    /// Protocol version from `(protocol <n>)`.
    pub protocol_version: u32,
}

/// Parse `net-engine 0.2.0 (protocol 1)` (clap prints two leading spaces).
pub fn parse_version_output(text: &str) -> Option<EngineVersion> {
    let text = text.trim();
    let rest = text
        .strip_prefix("net-engine ")
        .or_else(|| text.strip_prefix("net-engine\t"))?;
    let (engine_version, protocol) = rest.split_once(" (protocol ")?;
    let protocol = protocol.strip_suffix(')')?;
    let protocol_version = protocol.parse().ok()?;
    let engine_version = engine_version.trim();
    if engine_version.is_empty() {
        return None;
    }
    Some(EngineVersion {
        engine_version: engine_version.to_string(),
        protocol_version,
    })
}

/// `net-engine --version` probe. Implemented with `CreateProcessW` (never a
/// shell) and tested with a fake on Linux.
pub trait EngineProbe: Send + Sync {
    /// Run `--version` and return the parsed output.
    fn version(&self, engine_path: &Path) -> Result<EngineVersion, UiError>;
}

/// Whether the WebView2 Evergreen runtime is installed.
pub trait WebViewProbe: Send + Sync {
    /// `true` when a runtime version is registered.
    fn available(&self) -> bool;
}

/// Filesystem checks used by the pre-UAC preflight.
pub trait LaunchFs: Send + Sync {
    /// Whether `path` is an existing regular file.
    fn is_file(&self, path: &Path) -> bool;

    /// Ensure `path` is (or can be created as) a writable directory.
    fn ensure_writable_dir(&self, path: &Path) -> Result<(), UiError>;
}

fn preflight_error(message_zh: &'static str, detail: impl Into<String>) -> UiError {
    UiError::new(
        "engine.preflight_failed",
        "engine",
        message_zh,
        Some(detail.into()),
    )
}

/// UAC-preflight (SPEC §18.2.2): configuration, engine file, engine
/// version/protocol, WebView2 and writable data/log directories. A failure
/// must leave the user in “已配置” without showing UAC.
///
/// Returns the probed [`EngineVersion`] so the caller can verify that the
/// process that finishes the handshake is the same build that was probed.
pub fn preflight(
    context: &LaunchContext,
    probe: &dyn EngineProbe,
    webview: &dyn WebViewProbe,
    fs: &dyn LaunchFs,
) -> Result<EngineVersion, UiError> {
    context
        .config
        .validate()
        .map_err(|error| net_core::error::NetError::Config(error).ui())?;

    if !fs.is_file(&context.engine_path) {
        return Err(preflight_error(
            "找不到 net-engine.exe",
            context.engine_path.to_string_lossy().into_owned(),
        ));
    }

    let version = probe.version(&context.engine_path)?;
    // The pipe protocol is an exact match. The package version is reported by
    // `hello_ack` and shown in diagnostics; it is not compared with the GUI's
    // own crate version because the engine ships from the 0.1 workspace while
    // the GUI workspace is 0.2.
    if version.protocol_version != PIPE_PROTOCOL_VERSION {
        return Err(UiError::new(
            "ipc.protocol_mismatch",
            "ipc",
            "引擎管道协议与 GUI 不匹配",
            Some(format!(
                "engine {} vs gui {}",
                version.protocol_version, PIPE_PROTOCOL_VERSION
            )),
        ));
    }

    if !webview.available() {
        return Err(UiError::new(
            "webview2.missing",
            "engine",
            "缺少 WebView2 运行时，请先安装",
            None,
        ));
    }

    fs.ensure_writable_dir(&context.data_dir)?;
    fs.ensure_writable_dir(&context.log_dir).map_err(|_| {
        UiError::new(
            "engine.log_dir_not_writable",
            "engine",
            "日志目录不可写",
            Some(context.log_dir.to_string_lossy().into_owned()),
        )
    })?;
    Ok(version)
}

/// Result of `ShellExecuteExW(verb="runas")`.
pub enum LaunchOutcome {
    /// A process was created; the handle is kept for waiting.
    Launched(std::sync::Arc<dyn LaunchedProcess>),
    /// `ERROR_CANCELLED` (1223).
    Cancelled,
    /// Any other launch failure.
    Failed(UiError),
}

/// A launched engine process. `wait` may be called from the stop path and the
/// background exit watcher concurrently.
pub trait LaunchedProcess: Send + Sync {
    /// OS process id.
    fn pid(&self) -> u32;

    /// Wait for exit (or `timeout`). A second caller sees the same exit code.
    fn wait(&self, timeout: Option<Duration>) -> WaitOutcome;
}

/// Result of waiting for the engine process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    /// Process exited with this code.
    Exited(u32),
    /// Timeout elapsed first.
    TimedOut,
}

/// Start the privileged engine. The Windows implementation is the only caller
/// of `ShellExecuteExW`; other platforms return an explicit unsupported error.
pub trait EngineLauncher: Send + Sync {
    /// Launch one engine process.
    fn launch(&self, context: &LaunchContext) -> LaunchOutcome;
}

/// How a window-close request must be handled (SPEC §18.2.4, §18.7.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Stop the engine first, then exit (with a second confirmation).
    ConfirmStopEngine,
    /// UAC prompt is still up: ignore the in-app close.
    IgnoreDuringUac,
    /// Engine error: confirm, warning that an adapter/route may remain.
    ConfirmEngineError,
    /// Unsubmitted wizard input would be lost.
    ConfirmDiscardWizard,
    /// Nothing live: close immediately.
    ExitDirectly,
}

/// Decide the close behavior from the engine phase and wizard dirtiness.
pub fn close_action(phase: EnginePhase, wizard_dirty: bool) -> CloseAction {
    match phase {
        EnginePhase::WaitingUac => CloseAction::IgnoreDuringUac,
        EnginePhase::Starting | EnginePhase::Running | EnginePhase::Stopping => {
            CloseAction::ConfirmStopEngine
        }
        EnginePhase::EngineError => CloseAction::ConfirmEngineError,
        EnginePhase::NeedsAdmin | EnginePhase::Stopped => {
            if wizard_dirty {
                CloseAction::ConfirmDiscardWizard
            } else {
                CloseAction::ExitDirectly
            }
        }
    }
}

/// `<install>\net-engine.exe` next to the GUI executable.
pub fn engine_path_for_executable(executable: &Path) -> PathBuf {
    executable
        .parent()
        .map(|parent| parent.join("net-engine.exe"))
        .unwrap_or_else(|| PathBuf::from("net-engine.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_errors_expose_the_exit_code_and_restart_clears_it() {
        let mut machine = EngineStateMachine::new();
        machine.begin_start().unwrap();
        machine.uac_allowed();
        machine.engine_launched(9);
        machine.hello_ack("0.2.0".into(), "b".repeat(32));
        machine.mark_running(&snapshot(1, 7));

        machine.process_exited(14);
        assert_eq!(machine.view().phase, EnginePhase::EngineError);
        assert_eq!(machine.view().exit_code, Some(14));

        // A fatal frame followed by a process exit keeps the specific error but
        // still records the exit code.
        let mut framed = EngineStateMachine::new();
        framed.begin_start().unwrap();
        framed.fatal(UiError::new("tun.permission", "tun", "缺少权限", None));
        framed.process_exited(11);
        assert_eq!(
            framed.view().message.as_ref().unwrap().code,
            "tun.permission"
        );
        assert_eq!(framed.view().exit_code, Some(11));

        // Restarting starts a fresh view with no stale exit code.
        machine.begin_start().expect("restart");
        assert_eq!(machine.view().phase, EnginePhase::WaitingUac);
        assert_eq!(machine.view().exit_code, None);

        // A clean stop clears it as well.
        let mut clean = EngineStateMachine::new();
        clean.begin_start().unwrap();
        clean.uac_allowed();
        clean.engine_launched(1);
        clean.hello_ack("0.2.0".into(), "c".repeat(32));
        clean.mark_running(&snapshot(0, 1));
        clean.begin_stop().unwrap();
        clean.process_exited(0);
        assert_eq!(clean.view().phase, EnginePhase::Stopped);
        assert_eq!(clean.view().exit_code, None);
    }

    #[test]
    fn start_goes_through_uac_and_refuses_while_exiting() {
        let mut machine = EngineStateMachine::new();
        assert_eq!(machine.view().phase, EnginePhase::Stopped);
        machine.begin_start().expect("start");
        assert_eq!(machine.view().phase, EnginePhase::WaitingUac);

        machine.uac_allowed();
        assert_eq!(machine.view().phase, EnginePhase::Starting);
        machine.engine_launched(4242);
        assert_eq!(machine.view().engine_pid, Some(4242));

        machine.hello_ack("0.2.0".into(), "a".repeat(32));
        assert_eq!(machine.view().engine_version.as_deref(), Some("0.2.0"));
        assert_eq!(
            machine.view().instance_id.as_deref(),
            Some("a".repeat(32).as_str())
        );

        machine.begin_stop().expect("stop");
        assert_eq!(machine.view().phase, EnginePhase::Stopping);
        let error = machine.begin_start().expect_err("exiting");
        assert_eq!(error.code, "engine.already_running");
        assert!(error.message_zh.contains("正在退出"));

        machine.stop_acknowledged();
        machine.process_exited(0);
        assert_eq!(machine.view().phase, EnginePhase::Stopped);
        assert_eq!(machine.view().engine_pid, None);
        // The same machine can start again.
        machine.begin_start().expect("restart after exit");
    }

    #[test]
    fn uac_cancel_requires_authorization_and_keeps_configuration() {
        let mut machine = EngineStateMachine::new();
        machine.begin_start().unwrap();
        machine.uac_cancelled();
        assert_eq!(machine.view().phase, EnginePhase::NeedsAdmin);
        let message = machine.view().message.clone().expect("reason");
        assert_eq!(message.code, "uac.cancelled");
        assert_eq!(message.category, "uac");
        // A retry is allowed; dismissing returns to the configured console.
        machine.begin_start().expect("retry");
        assert_eq!(machine.view().phase, EnginePhase::WaitingUac);
        machine.uac_cancelled();
        machine.dismiss_notice();
        assert_eq!(machine.view().phase, EnginePhase::Stopped);
    }

    #[test]
    fn launch_failure_and_fatal_frames_enter_engine_error_without_restart() {
        let mut machine = EngineStateMachine::new();
        machine.begin_start().unwrap();
        machine.uac_allowed();
        machine.launch_failed(UiError::new(
            "engine.preflight_failed",
            "engine",
            "启动失败",
            None,
        ));
        assert_eq!(machine.view().phase, EnginePhase::EngineError);
        assert_eq!(
            machine.view().message.as_ref().unwrap().code,
            "engine.preflight_failed"
        );
        // No automatic restart: the phase stays until the user acts.
        machine.process_exited(0);
        assert_eq!(machine.view().phase, EnginePhase::EngineError);

        let mut machine = EngineStateMachine::new();
        machine.begin_start().unwrap();
        machine.fatal(UiError::new(
            "tun.permission",
            "tun",
            "缺少管理员权限",
            None,
        ));
        assert_eq!(machine.view().phase, EnginePhase::EngineError);
    }

    #[test]
    fn a_running_engine_crash_is_an_error_and_not_a_clean_stop() {
        let mut machine = EngineStateMachine::new();
        machine.begin_start().unwrap();
        machine.uac_allowed();
        machine.engine_launched(9);
        machine.hello_ack("0.2.0".into(), "b".repeat(32));
        machine.mark_running(&snapshot(1, 7));
        assert_eq!(machine.view().phase, EnginePhase::Running);

        machine.process_exited(14);
        assert_eq!(machine.view().phase, EnginePhase::EngineError);
        assert_eq!(
            machine.view().message.as_ref().unwrap().code,
            "engine.runtime_fatal"
        );
    }

    #[test]
    fn stop_timeout_does_not_fake_success() {
        let mut machine = EngineStateMachine::new();
        machine.begin_start().unwrap();
        machine.uac_allowed();
        machine.engine_launched(1);
        machine.hello_ack("0.2.0".into(), "c".repeat(32));
        machine.mark_running(&snapshot(1, 3));
        machine.begin_stop().unwrap();
        machine.stop_timed_out();
        assert_eq!(machine.view().phase, EnginePhase::Stopping);
        assert!(machine.view().stop_timeout);
        assert_eq!(
            machine.view().message.as_ref().unwrap().code,
            "engine.stop_timeout"
        );
        // The process eventually exits cleanly.
        machine.process_exited(0);
        assert_eq!(machine.view().phase, EnginePhase::Stopped);
        assert!(!machine.view().stop_timeout);
    }

    #[test]
    fn engine_exit_codes_map_to_stable_ui_codes() {
        let cases = [
            (2, "engine.preflight_failed"),
            (10, "engine.not_elevated"),
            (11, "engine.preflight_failed"),
            (12, "engine.already_running"),
            (13, "ipc.handshake"),
            (14, "engine.runtime_fatal"),
            (15, "ipc.pipe"),
            (16, "engine.cleanup_incomplete"),
            (0, "engine.exited_unexpectedly"),
            (99, "engine.runtime_fatal"),
        ];
        for (code, expected) in cases {
            assert_eq!(exit_code_error(code).code, expected, "exit {code}");
        }
        assert!(exit_code_error(12).message_zh.contains("正在退出"));
    }

    #[test]
    fn close_policy_matches_the_spec_matrix() {
        assert_eq!(
            close_action(EnginePhase::Running, false),
            CloseAction::ConfirmStopEngine
        );
        assert_eq!(
            close_action(EnginePhase::Starting, false),
            CloseAction::ConfirmStopEngine
        );
        assert_eq!(
            close_action(EnginePhase::Stopping, false),
            CloseAction::ConfirmStopEngine
        );
        assert_eq!(
            close_action(EnginePhase::WaitingUac, false),
            CloseAction::IgnoreDuringUac
        );
        assert_eq!(
            close_action(EnginePhase::EngineError, false),
            CloseAction::ConfirmEngineError
        );
        assert_eq!(
            close_action(EnginePhase::Stopped, false),
            CloseAction::ExitDirectly
        );
        assert_eq!(
            close_action(EnginePhase::Stopped, true),
            CloseAction::ConfirmDiscardWizard
        );
        assert_eq!(
            close_action(EnginePhase::NeedsAdmin, true),
            CloseAction::ConfirmDiscardWizard
        );
    }

    #[test]
    fn diagnostic_counters_preserve_large_integers_and_saturate_drops() {
        let mut data = snapshot(1, u64::MAX);
        data.status.drop_invalid = u64::MAX;
        let stats = &mut data.status.peers[0].stats;
        stats.drop_queue_full = u64::MAX;
        stats.drop_invalid = 1;
        stats.sent_packets = u64::MAX;
        stats.received_packets = (1 << 53) + 1;
        let summary = EngineStatusSummary::from(&data);
        let json = serde_json::to_value(summary).unwrap();
        assert_eq!(json["drop_invalid"], "18446744073709551615");
        let row = &json["peers"][0];
        assert_eq!(row["drop_total"], "18446744073709551615");
        assert_eq!(row["sent_packets"], "18446744073709551615");
        assert_eq!(row["received_packets"], "9007199254740993");
    }

    #[test]
    fn snapshot_summary_counts_connected_peers() {
        let snapshot = snapshot(3, 11);
        let summary = EngineStatusSummary::from(&snapshot);
        assert_eq!(summary.engine_state, "running");
        assert_eq!(summary.peer_total, 3);
        assert_eq!(summary.peer_connected, 1);
        assert_eq!(summary.drop_invalid, 5);
        assert_eq!(summary.peers.len(), 3);
        assert_eq!(summary.peers[0].state, "connected");
        assert_eq!(
            summary.peers[1].actions,
            vec![crate::pairing::PeerAction::Reprime]
        );
        assert_eq!(summary.overview, crate::pairing::SessionOverview::Connected);
        assert!(summary.reservations.is_empty());
    }

    fn snapshot(peers: usize, seq: u64) -> EngineSnapshot {
        use net_core::actor::{PeerStatus, StatusSnapshot};
        use net_core::domain::{EngineState, SessionState};
        use net_core::link::LinkStats;
        let peers_status = (0..peers)
            .map(|index| PeerStatus {
                peer: format!("10.77.0.{}", index + 2).parse().unwrap(),
                state: if index == 0 {
                    SessionState::Connected
                } else {
                    SessionState::Idle
                },
                generation: None,
                rtt_ms: None,
                stats: LinkStats::default(),
                origin: Default::default(),
                introduced_by: None,
                control_available: false,
                display_name: None,
                remote_left: None,
                last_failure: None,
                intent: None,
            })
            .collect();
        EngineSnapshot {
            status: StatusSnapshot {
                engine: EngineState::Running,
                peers: peers_status,
                unpersisted_peers: Vec::new(),
                config_path: None,
                reservations: Vec::new(),
                reservation_error: None,
                drop_unknown_address: 1,
                drop_peer_offline: 2,
                drop_invalid: 5,
                introduction: Default::default(),
            },
            event_seq: net_core::embedded::Seq::new(seq),
            instance_id: "d".repeat(32),
        }
    }

    #[test]
    fn launch_arguments_are_absolute_and_quoted_for_spaces_and_chinese() {
        let context = LaunchContext {
            engine_path: PathBuf::from(r"C:\Program Files\p2p-net\net-engine.exe"),
            config_path: PathBuf::from(r"C:\Users\张三\p2p data\config.toml"),
            data_dir: PathBuf::from(r"C:\Users\张三\p2p data"),
            log_dir: PathBuf::from(r"C:\Program Files\p2p-net\logs"),
            config: net_core::config_init::config_for_creator(),
            display_name: Some("Alice".into()),
            gui_pid: 4242,
            pipe_name: format!(r"\\.\pipe\p2p-net-{}", "a".repeat(32)),
            nonce: "b".repeat(32),
        };
        let arguments = context.arguments();
        assert_eq!(arguments[0], "--pipe");
        assert!(arguments.contains(&"--gui-pid".to_string()));
        assert!(arguments.contains(&"4242".to_string()));
        assert!(arguments.contains(&"--protocol-version".to_string()));
        assert!(arguments.contains(&PIPE_PROTOCOL_VERSION.to_string()));
        assert_eq!(
            arguments
                .iter()
                .position(|argument| argument == "--config")
                .map(|index| arguments[index + 1].as_str()),
            Some(r"C:\Users\张三\p2p data\config.toml")
        );
        let parameters = context.parameters();
        assert!(parameters.contains(r#""C:\Users\张三\p2p data\config.toml""#));
        assert!(arguments.contains(&"--display-name".to_string()));
        assert!(arguments.contains(&"Alice".to_string()));
    }

    #[test]
    fn windows_argument_quoting_matches_command_line_to_argv() {
        assert_eq!(quote_windows_argument("plain"), "plain");
        assert_eq!(quote_windows_argument("two words"), r#""two words""#);
        assert_eq!(
            quote_windows_argument(r"C:\Program Files\x"),
            r#""C:\Program Files\x""#
        );
        assert_eq!(quote_windows_argument("a\"b"), r#""a\"b""#);
        // A trailing backslash must not escape the closing quote.
        assert_eq!(
            quote_windows_argument(r"C:\dir with space\"),
            r#""C:\dir with space\\""#
        );
        assert_eq!(quote_windows_argument(""), r#""""#);
    }

    #[test]
    fn version_output_is_parsed_strictly() {
        assert_eq!(
            parse_version_output("net-engine 0.2.0 (protocol 1)\n"),
            Some(EngineVersion {
                engine_version: "0.2.0".into(),
                protocol_version: 1,
            })
        );
        assert_eq!(parse_version_output("net-engine 0.2.0"), None);
        assert_eq!(parse_version_output("something else"), None);
        assert_eq!(parse_version_output("net-engine  (protocol 1)"), None);
    }

    #[test]
    fn preflight_rejects_each_failure_before_uac() {
        struct FakeProbe(Result<EngineVersion, UiError>);
        impl EngineProbe for FakeProbe {
            fn version(&self, _path: &Path) -> Result<EngineVersion, UiError> {
                self.0.clone()
            }
        }
        struct FakeWebView(bool);
        impl WebViewProbe for FakeWebView {
            fn available(&self) -> bool {
                self.0
            }
        }
        struct FakeFs {
            engine_file: bool,
            writable: Result<(), UiError>,
        }
        impl LaunchFs for FakeFs {
            fn is_file(&self, _path: &Path) -> bool {
                self.engine_file
            }
            fn ensure_writable_dir(&self, _path: &Path) -> Result<(), UiError> {
                self.writable.clone()
            }
        }
        let context = LaunchContext {
            engine_path: PathBuf::from("/opt/p2p-net/net-engine.exe"),
            config_path: PathBuf::from("/data/config.toml"),
            data_dir: PathBuf::from("/data"),
            log_dir: PathBuf::from("/opt/p2p-net/logs"),
            config: net_core::config_init::config_for_creator(),
            display_name: None,
            gui_pid: 1,
            pipe_name: format!(r"\\.\pipe\p2p-net-{}", "a".repeat(32)),
            nonce: "b".repeat(32),
        };
        let ok_version = EngineVersion {
            engine_version: "0.2.0".into(),
            protocol_version: PIPE_PROTOCOL_VERSION,
        };

        let probed = preflight(
            &context,
            &FakeProbe(Ok(ok_version.clone())),
            &FakeWebView(true),
            &FakeFs {
                engine_file: true,
                writable: Ok(()),
            },
        )
        .expect("preflight passes");
        assert_eq!(probed, ok_version);

        let missing = preflight(
            &context,
            &FakeProbe(Ok(ok_version.clone())),
            &FakeWebView(true),
            &FakeFs {
                engine_file: false,
                writable: Ok(()),
            },
        )
        .expect_err("missing engine");
        assert_eq!(missing.code, "engine.preflight_failed");

        let mismatch = preflight(
            &context,
            &FakeProbe(Ok(EngineVersion {
                engine_version: "0.2.0".into(),
                protocol_version: 2,
            })),
            &FakeWebView(true),
            &FakeFs {
                engine_file: true,
                writable: Ok(()),
            },
        )
        .expect_err("protocol mismatch");
        assert_eq!(mismatch.code, "ipc.protocol_mismatch");

        let no_webview = preflight(
            &context,
            &FakeProbe(Ok(ok_version.clone())),
            &FakeWebView(false),
            &FakeFs {
                engine_file: true,
                writable: Ok(()),
            },
        )
        .expect_err("webview missing");
        assert_eq!(no_webview.code, "webview2.missing");

        let unwritable = preflight(
            &context,
            &FakeProbe(Ok(ok_version)),
            &FakeWebView(true),
            &FakeFs {
                engine_file: true,
                writable: Err(UiError::new(
                    "data_dir.not_writable",
                    "data_dir",
                    "数据目录不可写",
                    None,
                )),
            },
        )
        .expect_err("unwritable");
        assert_eq!(unwritable.code, "data_dir.not_writable");
    }
}
