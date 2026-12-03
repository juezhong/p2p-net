//! `net-engine` process entry (tickets 054/055, SPEC §18.2/§18.3).
//!
//! Everything non-trivial lives in the `net_engine` library so the headless
//! test harness can reuse the exact argument and framing code. This binary only
//! dispatches the modes and maps the platform-specific "not Windows" answer.

use std::process::ExitCode;

use clap::Parser;

use net_engine::args::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();

    // Uninstall cleanup is a separate mode: no pipe, no data plane, no config.
    // It rejects engine and self-test switches itself (exit 2).
    if cli.cleanup {
        return net_engine::cleanup::run(&cli);
    }

    if cli.self_test_tun {
        return net_engine::run_self_test(&cli);
    }

    #[cfg(windows)]
    {
        net_engine::engine::run(&cli)
    }

    #[cfg(not(windows))]
    {
        eprintln!(
            "net-engine: the named-pipe engine requires Windows; \
             Linux hosts use the net-cli frontend"
        );
        ExitCode::from(net_engine::EXIT_USAGE)
    }
}
