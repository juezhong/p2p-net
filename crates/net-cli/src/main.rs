//! `p2p-net` CLI (SPEC §11). v0.1 ships `run`, `pair`, `status` and
//! `config check`; the remaining M4 subcommands belong to ticket 008.

mod client;
mod run;

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{ArgGroup, Parser, Subcommand};
use net_core::config::{default_config_path, load_config, VirtualIp};
use net_core::domain::PairAction;

#[derive(Debug, Parser)]
#[command(name = "p2p-net", version, about = "Secure L3 P2P virtual network")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Inspect or validate configuration.
    Config {
        #[command(subcommand)]
        action: ConfigCommands,
    },
    /// Run the tunnel in the foreground and serve the local control socket.
    Run {
        /// Path to config.toml; defaults to the XDG config path.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// Override the TUN interface name.
        #[arg(long, value_name = "NAME")]
        tun_name: Option<String>,
        /// Override the TUN MTU (576..=1160).
        #[arg(long, value_name = "N")]
        mtu: Option<u16>,
        /// Override this node's virtual IP.
        #[arg(long, value_name = "IP")]
        virtual_ip: Option<VirtualIp>,
        /// Validate configuration and preflight only; create no TUN or socket.
        #[arg(long)]
        dry_run: bool,
    },
    /// Drive the manual pairing flow through the running engine.
    #[command(group(ArgGroup::new("pair_action").required(true)))]
    Pair {
        /// Peer virtual IP.
        peer: VirtualIp,
        /// Generate this side's INVITE.
        #[arg(long, group = "pair_action")]
        create: bool,
        /// Paste the remote side's INVITE text (`-` reads stdin).
        #[arg(
            long,
            value_name = "INVITE",
            group = "pair_action",
            allow_hyphen_values = true
        )]
        join: Option<String>,
        /// Paste the remote side's REPLY text (`-` reads stdin).
        #[arg(
            long,
            value_name = "REPLY",
            group = "pair_action",
            allow_hyphen_values = true
        )]
        reply: Option<String>,
        /// Accept the displayed comparison code and connect.
        #[arg(long, group = "pair_action")]
        confirm: bool,
        /// Reject the displayed comparison code.
        #[arg(long, group = "pair_action")]
        reject: bool,
    },
    /// Show a human-readable status snapshot from the running engine.
    Status,
}

#[derive(Debug, Subcommand)]
enum ConfigCommands {
    /// Validate a configuration file.
    ///
    /// Exits 0 when valid and 2 when the configuration is invalid.
    Check {
        /// Path to config.toml; defaults to the XDG config path.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Commands::Config { action } => match action {
            ConfigCommands::Check { config } => config_check(config),
        },
        Commands::Run {
            config,
            tun_name,
            mtu,
            virtual_ip,
            dry_run,
        } => run::run(run::RunArgs {
            config,
            tun_name,
            mtu,
            virtual_ip,
            dry_run,
        }),
        Commands::Pair {
            peer,
            create,
            join,
            reply,
            confirm,
            reject,
        } => match pair_action(create, join, reply, confirm, reject) {
            Ok(action) => client::pair(peer, action),
            Err(message) => {
                eprintln!("pair: {message}");
                ExitCode::from(2)
            }
        },
        Commands::Status => client::status(),
    }
}

fn pair_action(
    create: bool,
    join: Option<String>,
    reply: Option<String>,
    confirm: bool,
    reject: bool,
) -> Result<PairAction, String> {
    let selected = [create, join.is_some(), reply.is_some(), confirm, reject]
        .into_iter()
        .filter(|selected| *selected)
        .count();
    if selected != 1 {
        return Err(
            "exactly one of --create, --join, --reply, --confirm or --reject is required"
                .to_string(),
        );
    }

    if create {
        Ok(PairAction::CreateInvite)
    } else if let Some(invite) = join {
        Ok(PairAction::JoinInvite {
            invite: read_text(invite)?,
        })
    } else if let Some(reply) = reply {
        Ok(PairAction::SubmitReply {
            reply: read_text(reply)?,
        })
    } else if confirm {
        Ok(PairAction::Confirm { accept: true })
    } else {
        Ok(PairAction::Confirm { accept: false })
    }
}

/// Read pairing text from stdin when the argument is `-`, so the text need
/// not enter shell history (SPEC §11).
fn read_text(value: String) -> Result<String, String> {
    if value != "-" {
        return Ok(value);
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|err| format!("failed to read pairing text from stdin: {err}"))?;
    Ok(text.trim().to_string())
}

fn config_check(config: Option<PathBuf>) -> ExitCode {
    let path = match config.or_else(default_config_path) {
        Some(path) => path,
        None => {
            eprintln!("config: no config path given and neither XDG_CONFIG_HOME nor HOME is set");
            return ExitCode::from(2);
        }
    };

    match load_config(&path) {
        Ok(config) => {
            println!(
                "configuration OK: {} ({} peer(s))",
                config.name,
                config.peers.len()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(args)
    }

    #[test]
    fn parses_run_overrides_and_dry_run() {
        let cli = parse(&[
            "p2p-net",
            "run",
            "--dry-run",
            "--tun-name",
            "p2pnet9",
            "--mtu",
            "1000",
            "--virtual-ip",
            "10.77.0.5",
        ])
        .expect("valid run command");
        match cli.command {
            Commands::Run {
                tun_name,
                mtu,
                virtual_ip,
                dry_run,
                ..
            } => {
                assert_eq!(tun_name.as_deref(), Some("p2pnet9"));
                assert_eq!(mtu, Some(1000));
                assert_eq!(virtual_ip, Some("10.77.0.5".parse().unwrap()));
                assert!(dry_run);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn pair_requires_exactly_one_action() {
        assert!(parse(&["p2p-net", "pair", "10.77.0.2"]).is_err());
        assert!(parse(&["p2p-net", "pair", "10.77.0.2", "--create", "--confirm"]).is_err());
        assert!(parse(&["p2p-net", "pair", "10.77.0.2", "--create"]).is_ok());
        assert!(parse(&["p2p-net", "pair", "10.77.0.2", "--reject"]).is_ok());
    }

    #[test]
    fn pair_join_accepts_the_stdin_marker() {
        let cli =
            parse(&["p2p-net", "pair", "10.77.0.2", "--join", "-"]).expect("stdin marker parses");
        match cli.command {
            Commands::Pair { join, .. } => assert_eq!(join.as_deref(), Some("-")),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn pair_actions_map_to_domain_commands() {
        assert_eq!(
            pair_action(true, None, None, false, false).unwrap(),
            PairAction::CreateInvite
        );
        assert_eq!(
            pair_action(false, Some("INVITE".to_string()), None, false, false).unwrap(),
            PairAction::JoinInvite {
                invite: "INVITE".to_string()
            }
        );
        assert_eq!(
            pair_action(false, None, Some("REPLY".to_string()), false, false).unwrap(),
            PairAction::SubmitReply {
                reply: "REPLY".to_string()
            }
        );
        assert_eq!(
            pair_action(false, None, None, true, false).unwrap(),
            PairAction::Confirm { accept: true }
        );
        assert_eq!(
            pair_action(false, None, None, false, true).unwrap(),
            PairAction::Confirm { accept: false }
        );
        assert!(pair_action(false, None, None, false, false).is_err());
    }

    #[test]
    fn invalid_peer_ip_is_a_parse_error() {
        assert!(parse(&["p2p-net", "pair", "not-an-ip", "--create"]).is_err());
    }

    #[test]
    fn status_subcommand_parses() {
        assert!(matches!(
            parse(&["p2p-net", "status"]).unwrap().command,
            Commands::Status
        ));
    }
}
