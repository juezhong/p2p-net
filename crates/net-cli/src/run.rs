//! `p2p-net run`: foreground engine plus local control socket (SPEC §7, §11).

use std::path::PathBuf;
use std::process::ExitCode;

use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{broadcast, watch};

use net_core::actor::ActorHandle;
use net_core::config::{default_config_path, load_config, NetworkConfig, VirtualIp};
use net_core::control::{bind_listener, default_socket_path, serve_with_shutdown};
use net_core::domain::Event;
use net_core::engine::spawn_data_plane;
use net_core::error::NetError;
use net_core::tun::TunDevice;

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
    /// `--dry-run`: validate and preflight only.
    pub dry_run: bool,
}

/// Execute `p2p-net run`.
pub fn run(args: RunArgs) -> ExitCode {
    let config = match resolve_config(&args) {
        Ok(config) => config,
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
            eprintln!("run: failed to start the Tokio runtime: {error}");
            return ExitCode::from(7);
        }
    };
    runtime.block_on(run_engine(config))
}

fn resolve_config(args: &RunArgs) -> Result<NetworkConfig, ExitCode> {
    let path = args
        .config
        .clone()
        .or_else(default_config_path)
        .ok_or_else(|| {
            eprintln!("run: no config path given and neither XDG_CONFIG_HOME nor HOME is set");
            ExitCode::from(2)
        })?;
    let config = load_config(&path).map_err(|error| {
        eprintln!("config: {error}");
        ExitCode::from(2)
    })?;
    let config = apply_overrides(config, args);
    config.validate().map_err(|error| {
        eprintln!("config: {error}");
        ExitCode::from(2)
    })?;
    Ok(config)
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
    match TunDevice::preflight(config) {
        Ok(()) => {
            println!(
                "dry run: configuration OK for {} ({} peer(s)); preflight passed",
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

async fn run_engine(config: NetworkConfig) -> ExitCode {
    let socket_path = match default_socket_path() {
        Some(path) => path,
        None => {
            eprintln!("run: XDG_RUNTIME_DIR is not set; cannot place the control socket");
            return ExitCode::from(3);
        }
    };
    let (listener, socket_guard) = match bind_listener(&socket_path) {
        Ok(bound) => bound,
        Err(error) => {
            eprintln!(
                "run: failed to bind control socket {}: {error}",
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
    let actor = ActorHandle::spawn(config.clone(), data_plane, events);
    let mut event_rx = actor.subscribe();

    let (mut sigint, mut sigterm) = match (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) {
        (Ok(sigint), Ok(sigterm)) => (sigint, sigterm),
        (Err(error), _) | (_, Err(error)) => {
            eprintln!("run: failed to install signal handlers: {error}");
            actor.shutdown().await;
            return ExitCode::from(7);
        }
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let server = tokio::spawn(serve_with_shutdown(listener, actor.clone(), shutdown_rx));

    println!(
        "p2p-net running: network {}, virtual IP {}, TUN {}, control {}",
        config.name,
        config.virtual_ip,
        config.tun_name,
        socket_path.display()
    );

    let code = tokio::select! {
        _ = sigint.recv() => ExitCode::SUCCESS,
        _ = sigterm.recv() => ExitCode::SUCCESS,
        code = pump_events(&mut event_rx) => code,
    };

    let _ = shutdown_tx.send(true);
    let _ = server.await;
    actor.shutdown().await;
    drop(socket_guard);
    code
}

async fn pump_events(events: &mut broadcast::Receiver<Event>) -> ExitCode {
    use tokio::sync::broadcast::error::RecvError;

    loop {
        match events.recv().await {
            Ok(event) => {
                print_event(&event);
                if let Event::Error(error) = &event {
                    if matches!(error, NetError::Tun(_)) {
                        // A failing TUN read/write is fatal (SPEC §10.1).
                        return exit_code(error);
                    }
                }
            }
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return ExitCode::from(7),
        }
    }
}

fn print_event(event: &Event) {
    match event {
        Event::EngineState(state) => println!("engine: {state:?}"),
        Event::PeerState { peer, state } => println!("peer {peer}: {state:?}"),
        Event::Error(error) => eprintln!("error: {error}"),
        Event::Log(record) => println!("[{}] {}", record.level, record.message),
        // Pairing text is printed exactly once by the `pair` client, and
        // periodic link statistics are surfaced by `status`.
        Event::LinkStats { .. } | Event::PairingPrompt(_) => {}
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
            dry_run: false,
        };
        assert_eq!(apply_overrides(base_config(), &args), base_config());
    }
}
