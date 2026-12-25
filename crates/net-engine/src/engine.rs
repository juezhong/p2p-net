//! Windows engine orchestration (ticket 055, SPEC §18.3.3).
//!
//! Startup order: arguments/paths → elevated token (exit 10) → load config
//! (needed for the mutex name) → `Global\p2p-net-<tun_name>` (exit 12) → pipe
//! with the GUI's DACL → one connection within 30 s (exit 15) → hello
//! validation → `hello_ack` → post-UAC preflight (`fatal` + exit 11) →
//! `Engine::start` → serve until `stop`, disconnect or GUI exit.
//!
//! The config is parsed before the mutex because the mutex name is the TUN
//! name. That parse failure is a GUI-preflight-class error (exit 2); the
//! *post-UAC* preflight below re-checks elevation, the Wintun provider and the
//! writable directories (exit 11).

use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use net_core::config::{load_config, NetworkConfig};
use net_core::domain::Command;
use net_core::embedded::{
    CommandResult, Engine, EngineHandle, EngineOptions, FileConfigStore, TunHandle, TunProvider,
};
use net_core::error::{NetError, UiError};
use tokio::sync::watch;
use tracing::{error, info, warn};

use crate::args::{self, Cli, EngineArgs, PIPE_NAME_PREFIX};
use crate::logging;
use crate::platform::windows::{
    acquire_instance_mutex, client_identity, create_pipe, is_elevated, random_instance_id,
    ClientCallerIdentity, GuiProcess, PipeLiveness, PipeSecurity,
};
use crate::preflight::writable_directories;
use crate::session::{handshake, ClientIdentity, HandshakeExpectations, ServeEnd, SessionHandler};
use crate::{
    EXIT_ALREADY_RUNNING, EXIT_CLEANUP_INCOMPLETE, EXIT_GUI_ABSENT, EXIT_IPC, EXIT_NOT_ELEVATED,
    EXIT_PREFLIGHT, EXIT_RUNTIME_FATAL, EXIT_USAGE, PIPE_PROTOCOL_VERSION,
};

/// How long the engine waits for the GUI's single connection (SPEC §18.2.4).
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(30);
/// How often the GUI-exit watcher polls its process handle.
const GUI_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Provider selected for this run (real Wintun, or the test-only mock).
enum Provider {
    Wintun(net_core::tun::WintunProvider),
    #[cfg(feature = "test-tun")]
    Mock(net_core::embedded::MockTunProvider),
}

impl TunProvider for Provider {
    fn preflight(&self, config: &NetworkConfig) -> Result<(), NetError> {
        match self {
            Self::Wintun(provider) => provider.preflight(config),
            #[cfg(feature = "test-tun")]
            Self::Mock(provider) => provider.preflight(config),
        }
    }

    fn open(&self, config: &NetworkConfig) -> Result<TunHandle, NetError> {
        match self {
            Self::Wintun(provider) => provider.open(config),
            #[cfg(feature = "test-tun")]
            Self::Mock(provider) => provider.open(config),
        }
    }
}

fn build_provider(use_mock: bool) -> Result<Provider, NetError> {
    #[cfg(feature = "test-tun")]
    {
        if use_mock {
            return Ok(Provider::Mock(net_core::embedded::MockTunProvider::new()));
        }
    }
    let _ = use_mock;
    Ok(Provider::Wintun(
        net_core::tun::WintunProvider::from_current_exe()?,
    ))
}

/// `SessionHandler` that sends business commands to the embedded engine and
/// normalizes the snapshot's `instance_id` to the process id announced in
/// `hello_ack`.
struct EngineCommandHandler {
    handle: EngineHandle,
    instance_id: String,
}

#[async_trait]
impl SessionHandler for EngineCommandHandler {
    async fn send(&self, command: Command) -> CommandResult {
        let mut result = self.handle.send(command).await;
        if let Some(snapshot) = result.snapshot.as_mut() {
            snapshot.instance_id.clone_from(&self.instance_id);
        }
        result
    }
}

/// Parse arguments, enforce elevation, take the mutex and run the pipe.
pub fn run(cli: &Cli) -> std::process::ExitCode {
    let engine_args = match args::engine_args(cli) {
        Ok(engine_args) => engine_args,
        Err(error) => {
            eprintln!("net-engine: {error}");
            return exit(EXIT_USAGE);
        }
    };
    if let Err(error) = args::validate_existing_paths(&engine_args) {
        eprintln!(
            "net-engine: invalid --config/--data-dir/--log-dir: {}",
            error.message()
        );
        return exit(EXIT_USAGE);
    }

    let use_mock = mock_tun_requested(cli);
    let elevated = elevation_result(cli);
    match elevated {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("net-engine: refusing to run without an elevated token");
            return exit(EXIT_NOT_ELEVATED);
        }
        Err(error) => {
            eprintln!("net-engine: cannot query token elevation: {error}");
            return exit(EXIT_NOT_ELEVATED);
        }
    }

    // The GUI handle also yields the caller SID/session used for the pipe
    // DACL; an absent GUI is the documented exit-15 path.
    let gui = match GuiProcess::open(engine_args.gui_pid) {
        Ok(gui) => gui,
        Err(error) => {
            eprintln!(
                "net-engine: cannot open GUI process {}: {error}",
                engine_args.gui_pid
            );
            return exit(EXIT_GUI_ABSENT);
        }
    };
    let gui_identity = match gui.identity() {
        Ok(identity) => identity,
        Err(error) => {
            eprintln!("net-engine: cannot read GUI token identity: {error}");
            return exit(EXIT_GUI_ABSENT);
        }
    };

    let _log = match logging::init(&engine_args.log_dir, Some(&gui_identity.sid)) {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("net-engine: cannot open the engine log: {error}");
            return exit(EXIT_USAGE);
        }
    };
    info!(
        event = "engine_starting",
        category = "engine",
        protocol = PIPE_PROTOCOL_VERSION,
        "engine starting"
    );

    let config = match load_config(&engine_args.config) {
        Ok(config) => config,
        Err(error) => {
            error!(
                event = "engine_config_invalid",
                category = "config",
                error = %error,
                "engine refused an invalid configuration"
            );
            eprintln!("net-engine: invalid configuration: {error}");
            return exit(EXIT_USAGE);
        }
    };

    // Hold the mutex until the process exits.
    let _mutex = match acquire_instance_mutex(&config.tun_name) {
        Ok(mutex) => mutex,
        Err(error) => {
            error!(
                event = "engine_already_running",
                category = "engine",
                error = %error,
                "another engine holds the instance mutex"
            );
            eprintln!("net-engine: another engine is already running: {error}");
            return exit(EXIT_ALREADY_RUNNING);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("net-engine: cannot start the Tokio runtime: {error}");
            return exit(EXIT_RUNTIME_FATAL);
        }
    };

    runtime.block_on(run_async(engine_args, gui, gui_identity, config, use_mock))
}

async fn run_async(
    engine_args: EngineArgs,
    gui: GuiProcess,
    gui_identity: ClientIdentity,
    config: NetworkConfig,
    use_mock: bool,
) -> std::process::ExitCode {
    let security = match PipeSecurity::for_gui_sid(&gui_identity.sid) {
        Ok(security) => security,
        Err(error) => {
            error!(
                event = "engine_pipe_security_failed",
                category = "ipc",
                error = %error,
                "cannot build the pipe security descriptor"
            );
            return exit(EXIT_IPC);
        }
    };
    let pipe = match create_pipe(&engine_args.pipe, &security) {
        Ok(pipe) => pipe,
        Err(error) => {
            error!(
                event = "engine_pipe_create_failed",
                category = "ipc",
                pipe = %redact_pipe(&engine_args.pipe),
                error = %error,
                "cannot create the named pipe"
            );
            return exit(EXIT_IPC);
        }
    };

    let gui = Arc::new(gui);
    let (exit_tx, exit_rx) = watch::channel(false);
    tokio::spawn(gui_exit_watcher(Arc::clone(&gui), exit_tx.clone()));

    let connected = tokio::select! {
        result = pipe.connect() => match result {
            Ok(()) => true,
            Err(error) => {
                error!(
                    event = "engine_pipe_connect_failed",
                    category = "ipc",
                    error = %error,
                    "named pipe connect failed"
                );
                return exit(EXIT_IPC);
            }
        },
        _ = wait_for_gui_exit(exit_rx.clone()) => {
            warn!(
                event = "engine_gui_exited_before_connect",
                category = "engine",
                "GUI exited before connecting"
            );
            false
        }
        _ = tokio::time::sleep(ACCEPT_TIMEOUT) => {
            warn!(
                event = "engine_gui_connect_timeout",
                category = "engine",
                "no GUI connection within 30 s"
            );
            false
        }
    };
    if !connected {
        return exit(EXIT_GUI_ABSENT);
    }

    let client = match client_identity(&pipe) {
        Ok(client) => client,
        Err(error) => {
            error!(
                event = "engine_client_identity_failed",
                category = "ipc",
                error = %error,
                "cannot read the pipe client identity"
            );
            return exit(EXIT_IPC);
        }
    };

    // Tokio's Windows pipe read does not reliably report a client close as
    // EOF; poll a duplicated handle so a GUI crash/pipe drop always ends the
    // session and lets the engine clean up (SPEC §18.2.3).
    let liveness = match PipeLiveness::new(&pipe) {
        Ok(liveness) => liveness,
        Err(error) => {
            error!(
                event = "engine_pipe_liveness_failed",
                category = "ipc",
                error = %error,
                "cannot duplicate the pipe handle for disconnect detection"
            );
            return exit(EXIT_IPC);
        }
    };

    let instance_id = match random_instance_id() {
        Ok(instance_id) => instance_id,
        Err(error) => {
            error!(
                event = "engine_instance_id_failed",
                category = "engine",
                error = %error,
                "cannot generate the engine instance id"
            );
            return exit(EXIT_PREFLIGHT);
        }
    };
    let expectations = HandshakeExpectations {
        protocol_version: PIPE_PROTOCOL_VERSION,
        nonce: engine_args.nonce.clone(),
        gui_pid: engine_args.gui_pid,
        engine_version: env!("CARGO_PKG_VERSION").to_string(),
        instance_id: instance_id.clone(),
        gui_sid: gui_identity.sid.clone(),
        gui_session: gui_identity.session,
    };
    // The caller token cannot be captured until the client has written its
    // first frame, so the handshake captures it right after reading `hello`
    // and before sending `hello_ack` (SPEC §18.6.3).
    let pipe_handle = pipe.as_raw_handle();
    let mut caller_slot: Option<Arc<ClientCallerIdentity>> = None;
    let mut session =
        match handshake(
            pipe,
            &expectations,
            &client,
            || match ClientCallerIdentity::capture_handle(pipe_handle) {
                Ok(captured) => {
                    caller_slot = Some(Arc::new(captured));
                    Ok(())
                }
                Err(error) => Err(format!("capture caller token: {error}")),
            },
        )
        .await
        {
            Ok(session) => session,
            Err(error) => {
                error!(
                    event = "engine_handshake_failed",
                    category = "ipc",
                    error = %error,
                    "pipe handshake failed"
                );
                return exit(EXIT_IPC);
            }
        };
    let caller = match caller_slot {
        Some(caller) => caller,
        None => {
            error!(
                event = "engine_impersonation_failed",
                category = "ipc",
                "handshake completed without a caller token"
            );
            return exit(EXIT_IPC);
        }
    };

    // Post-UAC preflight (SPEC §18.3.3 step 4): a failure is delivered as a
    // `fatal` frame so the GUI can show a specific error, then exit 11.
    let provider = match build_provider(use_mock) {
        Ok(provider) => provider,
        Err(error) => {
            session.send_fatal(error.ui()).await;
            error!(
                event = "engine_preflight_failed",
                category = "engine",
                error = %error,
                "engine provider preflight failed"
            );
            return exit(EXIT_PREFLIGHT);
        }
    };
    if let Err(error) = post_uac_preflight(&engine_args, &config, &provider) {
        session.send_fatal(error.clone()).await;
        error!(
            event = "engine_preflight_failed",
            category = "engine",
            code = error.code,
            detail = error.detail.as_deref().unwrap_or_default(),
            "engine post-UAC preflight failed"
        );
        return exit(EXIT_PREFLIGHT);
    }

    let hostname = engine_args
        .display_name
        .as_deref()
        .and_then(net_core::sys::sanitize_display_name)
        .or_else(net_core::sys::local_hostname);
    // Every runtime write goes through the store, which installs the caller's
    // token around the synchronous atomic write (SPEC §18.6.3). The store also
    // tells the actor where `config.toml`/`reservations.toml` live.
    let store = FileConfigStore::new(engine_args.config.clone()).with_caller_identity(caller);
    let options = EngineOptions::new().with_config_store(Arc::new(store));
    // Ticket 18/42/43: wire the active network's member-identity directory so
    // the engine's directory sync, membership policy and assisted coordination
    // use the same stable network id as the GUI. The SDK exposes no persisted
    // local certificate fingerprint, so `self_member_id` is left unset and the
    // actor resolves its own identity from the directory when available.
    let options = match crate::identity_context::resolve_member_directory(&engine_args.data_dir) {
        Some(directory) => options.with_member_directory(directory),
        None => options,
    };
    let options = match hostname {
        Some(hostname) => options.with_hostname(hostname),
        None => options,
    };
    let engine = match Engine::start(config, provider, options).await {
        Ok(engine) => engine,
        Err(error) => {
            let ui = error.ui();
            session.send_fatal(ui.clone()).await;
            error!(
                event = "engine_start_failed",
                category = "engine",
                code = ui.code,
                error = %error,
                "Engine::start failed after the handshake"
            );
            return exit(EXIT_PREFLIGHT);
        }
    };

    let handle = engine.handle();
    let (baseline, events) = engine.subscribe().await;
    info!(
        event = "engine_running",
        category = "engine",
        instance_id = %instance_id,
        event_seq = baseline.event_seq.get(),
        "engine running"
    );

    let handler = Arc::new(EngineCommandHandler {
        handle,
        instance_id: instance_id.clone(),
    });
    let end = {
        let (pipe_down_tx, pipe_down_rx) = watch::channel(false);
        let probe = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if !liveness.is_connected() {
                    let _ = pipe_down_tx.send(true);
                    return;
                }
            }
        });
        let end = tokio::select! {
            end = session.serve(handler, events, exit_rx) => end,
            _ = wait_for_gui_exit(pipe_down_rx) => {
                info!(
                    event = "engine_pipe_disconnected",
                    "pipe liveness probe detected a client disconnect"
                );
                Ok(ServeEnd::Disconnect)
            }
        };
        probe.abort();
        end
    };
    info!(event = "engine_session_ended", outcome = ?end, "session ended");
    if tokio::time::timeout(Duration::from_secs(15), engine.shutdown())
        .await
        .is_err()
    {
        error!(
            event = "engine_shutdown_timeout",
            "engine cleanup not confirmed"
        );
        return exit(EXIT_CLEANUP_INCOMPLETE);
    }

    match end {
        Ok(end) if end.is_clean() => {
            info!(
                event = "engine_stopped",
                category = "engine",
                outcome = ?end,
                "engine stopped"
            );
            exit(0)
        }
        Ok(end) => {
            error!(
                event = "engine_runtime_fatal",
                category = "engine",
                outcome = ?end,
                "engine stopped after a fatal runtime condition"
            );
            exit(EXIT_RUNTIME_FATAL)
        }
        Err(error) => {
            error!(
                event = "engine_ipc_error",
                category = "ipc",
                error = %error,
                "platform.ipc terminated the session"
            );
            exit(EXIT_IPC)
        }
    }
}

/// Post-UAC checks: elevated token, Wintun provider, writable directories.
fn post_uac_preflight(
    args: &EngineArgs,
    config: &NetworkConfig,
    provider: &Provider,
) -> Result<(), UiError> {
    match is_elevated() {
        Ok(true) => {}
        Ok(false) => {
            return Err(UiError::new(
                "engine.not_elevated",
                "engine",
                "引擎令牌未提升",
                None,
            ))
        }
        Err(error) => {
            return Err(UiError::new(
                "engine.not_elevated",
                "engine",
                "无法确认引擎令牌已提升",
                Some(error.to_string()),
            ))
        }
    }

    provider.preflight(config).map_err(|error| error.ui())?;
    writable_directories(&args.config, &args.data_dir, &args.log_dir)
}

async fn gui_exit_watcher(gui: Arc<GuiProcess>, exited: watch::Sender<bool>) {
    loop {
        if gui.has_exited() {
            let _ = exited.send(true);
            return;
        }
        tokio::time::sleep(GUI_POLL_INTERVAL).await;
    }
}

async fn wait_for_gui_exit(mut exited: watch::Receiver<bool>) {
    loop {
        if *exited.borrow() {
            return;
        }
        if exited.changed().await.is_err() {
            return;
        }
    }
}

fn elevation_result(cli: &Cli) -> std::io::Result<bool> {
    #[cfg(feature = "test-tun")]
    {
        if cli.mock_unelevated {
            return Ok(false);
        }
    }
    #[cfg(not(feature = "test-tun"))]
    let _ = cli;
    is_elevated()
}

fn mock_tun_requested(cli: &Cli) -> bool {
    #[cfg(feature = "test-tun")]
    {
        cli.mock_tun
    }
    #[cfg(not(feature = "test-tun"))]
    {
        let _ = cli;
        false
    }
}

/// Log the pipe name without its random suffix.
fn redact_pipe(name: &str) -> String {
    match name.strip_prefix(PIPE_NAME_PREFIX) {
        Some(_) => format!("{PIPE_NAME_PREFIX}<redacted>"),
        None => "<invalid>".to_string(),
    }
}

fn exit(code: u8) -> std::process::ExitCode {
    std::process::ExitCode::from(code)
}
