//! `p2p-net` CLI. v0.1 M0 only ships `config check`; other subcommands are
//! added by later tickets (SPEC §11).

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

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
    }
}

fn config_check(config: Option<PathBuf>) -> ExitCode {
    let path = match config.or_else(net_core::config::default_config_path) {
        Some(path) => path,
        None => {
            eprintln!("config: no config path given and neither XDG_CONFIG_HOME nor HOME is set");
            return ExitCode::from(2);
        }
    };

    match net_core::config::load_config(&path) {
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
