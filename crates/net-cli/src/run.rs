//! `p2p-net run`: foreground engine plus local control socket (SPEC §7, §11).

use std::path::PathBuf;
use std::process::ExitCode;

use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{broadcast, watch};

use net_core::actor::ActorHandle;
use net_core::config::{load_config, NetworkConfig, VirtualIp};
use net_core::config_path::{resolve_config_target, sudo_owner};
use net_core::config_store::Owner;
use net_core::control::{bind_listener, default_socket_path, serve_with_shutdown};
use net_core::domain::Event;
use net_core::engine::spawn_data_plane;
use net_core::error::NetError;
use net_core::redact::Redaction;
use net_core::tun::{self, TunDevice};

use crate::labels::{engine_state_zh, peer_left_event_zh, session_state_zh};
use crate::logging;

/// Options accepted by `p2p-net run`.
pub struct RunArgs {
    /// `--config`.
    pub config: Option<PathBuf>,
    /// `--tun-name` override.
    pub tun_name: Option<String>,
    /// `--mtu` override.
    pub mtu: Option<u16>,
    /// `--virtual-ip` override.
    pub virtual_ip: Option<VirtualIp>,
    /// `--verbose`: show addresses and ports in logs.
    pub verbose: bool,
    /// `--dry-run`: validate and preflight only.
    pub dry_run: bool,
}

/// Execute `p2p-net run`.
pub fn run(args: RunArgs) -> ExitCode {
    logging::init(args.verbose);
    let redaction = Redaction::new(args.verbose);
    let (config, config_path) = match resolve_config(&args) {
        Ok(resolved) => resolved,
        Err(code) => return code,
    };
    if args.dry_run {
        return dry_run(&config);
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("run: 无法启动 Tokio 运行时: {error}");
            return ExitCode::from(7);
        }
    };
    runtime.block_on(run_engine(config, config_path, sudo_owner(), redaction))
}

fn resolve_config(args: &RunArgs) -> Result<(NetworkConfig, std::path::PathBuf), ExitCode> {
    let resolved = resolve_config_target(args.config.as_deref())
        .map_err(|error| {
            eprintln!("run: {error}");
            ExitCode::from(2)
        })?
        .ok_or_else(|| {
            eprintln!(
                "run: 无法确定配置路径；请设置 P2P_NET_CONFIG，或先运行 `p2p-net config init`"
            );
            ExitCode::from(2)
        })?;
    let config = load_config(&resolved.path).map_err(|error| {
        eprintln!(
            "config: {}（{}）: {error}",
            resolved.path.display(),
            resolved.source.as_str()
        );
        ExitCode::from(2)
    })?;
    let config = apply_overrides(config, args);
    config.validate().map_err(|error| {
        eprintln!("config: {error}");
        ExitCode::from(2)
    })?;
    Ok((config, resolved.path))
}

/// Apply the CLI overrides allowed by SPEC §8.2.
pub(crate) fn apply_overrides(mut config: NetworkConfig, args: &RunArgs) -> NetworkConfig {
    if let Some(tun_name) = &args.tun_name {
        config.tun_name = tun_name.clone();
    }
    if let Some(mtu) = args.mtu {
        config.mtu = mtu;
    }
    if let Some(virtual_ip) = args.virtual_ip {
        config.virtual_ip = virtual_ip;
    }
    config
}

/// `--dry-run` validates configuration and capability preflight without
/// creating a TUN device, engine or control socket.
fn dry_run(config: &NetworkConfig) -> ExitCode {
    match tun::preflight(config) {
        Ok(()) => {
            println!(
                "预检通过：配置合法，网络 {}（{} 个 peer）",
                config.name,
                config.peers.len()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            exit_code(&error)
        }
    }
}

async fn run_engine(
    config: NetworkConfig,
    config_path: std::path::PathBuf,
    owner: Option<Owner>,
    redaction: Redaction,
) -> ExitCode {
    // Install SIGINT/SIGTERM handlers before creating any resource: the TUN
    // interface becomes visible before startup finishes, so an early signal
    // must already enter the normal cleanup path (SPEC §7.4).
    let (mut sigint, mut sigterm) = match (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) {
        (Ok(sigint), Ok(sigterm)) => (sigint, sigterm),
        (Err(error), _) | (_, Err(error)) => {
            eprintln!("run: 无法安装信号处理器: {error}");
            return ExitCode::from(7);
        }
    };

    let socket_path = match default_socket_path() {
        Some(path) => path,
        None => {
            eprintln!("run: 无法确定控制 socket 路径（请检查 XDG_RUNTIME_DIR/TMPDIR）");
            return ExitCode::from(3);
        }
    };
    let (listener, socket_guard) = match bind_listener(&socket_path) {
        Ok(bound) => bound,
        Err(error) => {
            eprintln!(
                "run: 无法绑定控制 socket {}: {error}",
                socket_path.display()
            );
            return ExitCode::from(3);
        }
    };

    let tun = match TunDevice::open(&config) {
        Ok(tun) => tun,
        Err(error) => {
            eprintln!("{error}");
            return exit_code(&error);
        }
    };
    let (source, sink) = tun.into_split();

    let (events, _events_rx) = broadcast::channel(256);
    let data_plane = spawn_data_plane(&config, source, sink, events.clone());
    // The actor is the single configuration writer: runtime peer
    // registration (ticket 020) rewrites this exact path atomically.
    let actor =
        ActorHandle::spawn_persistent(config.clone(), data_plane, events, config_path, owner);
    let mut event_rx = actor.subscribe();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server = tokio::spawn(serve_with_shutdown(listener, actor.clone(), shutdown_rx));

    println!(
        "p2p-net 已运行：网络 {}，虚拟 IP {}，TUN {}，控制 socket {}",
        config.name,
        config.virtual_ip,
        config.tun_name,
        socket_path.display()
    );

    let code = tokio::select! {
        _ = sigint.recv() => ExitCode::SUCCESS,
        _ = sigterm.recv() => ExitCode::SUCCESS,
        code = pump_events(&mut event_rx, &redaction) => code,
    };

    let _ = shutdown_tx.send(true);
    let _ = server.await;
    actor.shutdown().await;
    drop(socket_guard);
    code
}

async fn pump_events(events: &mut broadcast::Receiver<Event>, redaction: &Redaction) -> ExitCode {
    use tokio::sync::broadcast::error::RecvError;

    loop {
        match events.recv().await {
            Ok(event) => {
                print_event(&event, redaction);
                if let Event::Error(error) = &event {
                    // A failing TUN read/write and a caught task panic are
                    // fatal (SPEC §10.1, §10.5).
                    if matches!(error, NetError::Tun(_)) || error.is_fatal_panic() {
                        return exit_code(error);
                    }
                }
            }
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return ExitCode::from(7),
        }
    }
}

fn print_event(event: &Event, redaction: &Redaction) {
    match event {
        Event::EngineState(state) => println!("引擎: {}", engine_state_zh(*state)),
        Event::PeerState { peer, state } => {
            println!("peer {peer}: {}", session_state_zh(*state));
        }
        // Ticket 040: make the automatic close visible with its reason rather
        // than only the generic "已关闭" peer-state line.
        Event::PeerLeft { peer, reason } => {
            println!("peer {peer}: {}", peer_left_event_zh(*reason));
        }
        Event::Error(error) => {
            // Error text may contain a remote endpoint; redact it unless the
            // operator asked for `--verbose` (SPEC §6.5, §10.2).
            eprintln!("错误: {}", redaction.text(&error.to_string()));
            if matches!(error, NetError::Tun(_)) {
                tracing::error!(
                    event = "fatal_error",
                    category = error.category(),
                    error = %error,
                    "fatal engine error"
                );
            } else {
                tracing::warn!(
                    event = "engine_error",
                    category = error.category(),
                    error = %error,
                    "engine error"
                );
            }
        }
        Event::Log(record) => println!("[{}] {}", record.level, record.message),
        Event::IntroductionStarted {
            peer,
            introducer,
            session_id,
        } => {
            println!(
                "peer {peer}: 开始介绍配对（介绍人 {introducer}，会话 {session_id}，信任介绍人，自动确认）"
            );
        }
        Event::IntroductionSucceeded {
            peer,
            introducer,
            session_id,
        } => {
            println!(
                "peer {peer}: 介绍配对成功（介绍人 {introducer}，会话 {session_id}，已自动确认）"
            );
        }
        Event::IntroductionFailed {
            peer,
            introducer,
            session_id,
            error,
        } => {
            eprintln!(
                "peer {peer}: 介绍配对失败（介绍人 {introducer}，会话 {session_id}）: {}",
                redaction.text(&error.to_string())
            );
        }
        // Pairing text is printed exactly once by the `pair` client, and
        // periodic link statistics are surfaced by `status`. `PeerFailure` is
        // carried for `status`; the matching `Error` above already prints it,
        // so it must not be duplicated (ticket 050).
        Event::LinkStats { .. } | Event::PairingPrompt(_) | Event::PeerFailure { .. } => {}
        // The short credential is printed once by `reserve`; it is never
        // logged by the foreground engine.
        Event::JoinCredential { .. } => {}
        // Reservation events share one renderer with the `reserve` subcommands
        // so their wording and persistence markers cannot drift.
        Event::ReservationState { .. } | Event::ReservationConflict { .. } => {
            crate::client::print_reservation_event(event);
        }
    }
}

fn exit_code(error: &NetError) -> ExitCode {
    ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::PeerConfig;

    fn base_config() -> NetworkConfig {
        NetworkConfig {
            name: "home".to_string(),
            virtual_ip: "10.77.0.1".parse().unwrap(),
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2pnet0".to_string(),
            peers: vec![PeerConfig {
                virtual_ip: "10.77.0.2".parse().unwrap(),
                label: Some("desktop".to_string()),
            }],
        }
    }

    #[test]
    fn cli_overrides_replace_only_the_named_fields() {
        let args = RunArgs {
            config: None,
            tun_name: Some("p2ptest9".to_string()),
            mtu: Some(1000),
            virtual_ip: Some("10.77.0.9".parse().unwrap()),
            verbose: false,
            dry_run: true,
        };
        let config = apply_overrides(base_config(), &args);
        assert_eq!(config.tun_name, "p2ptest9");
        assert_eq!(config.mtu, 1000);
        assert_eq!(config.virtual_ip, "10.77.0.9".parse().unwrap());
        assert_eq!(config.name, "home");
        assert_eq!(config.prefix_len, 24);
        assert_eq!(config.peers.len(), 1);
    }

    #[test]
    fn absent_overrides_keep_file_values() {
        let args = RunArgs {
            config: None,
            tun_name: None,
            mtu: None,
            virtual_ip: None,
            verbose: false,
            dry_run: false,
        };
        assert_eq!(apply_overrides(base_config(), &args), base_config());
    }
}
