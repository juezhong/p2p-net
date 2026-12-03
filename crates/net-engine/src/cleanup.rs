//! `net-engine --cleanup` uninstall mode (ticket 062, SPEC §18.8.5).
//!
//! This mode is deliberately separate from the engine: it never creates a
//! named pipe, never starts a data plane and never reads `config.toml`. It
//! takes the same `Global\p2p-net-<tun_name>` mutex as a running engine, so a
//! live network blocks cleanup instead of having its adapter deleted under it.
//!
//! Cleanup removes only p2p-net's adapter (name + deterministic GUID/tunnel
//! type) and only uninstalls the shared Wintun driver when no other Wintun
//! adapter exists. Everything ambiguous fails with the stable "cleanup
//! incomplete" exit code and actionable guidance. The real Win32 device
//! removal is only exercised on a real Windows host (SPEC §18.11).

use std::process::ExitCode;

use crate::args::{self, Cli};
use crate::EXIT_USAGE;

/// Validate `--cleanup` arguments, then run the platform cleanup.
pub fn run(cli: &Cli) -> ExitCode {
    let args = match args::cleanup_args(cli) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("net-engine: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    #[cfg(windows)]
    {
        run_windows(&args)
    }
    #[cfg(not(windows))]
    {
        eprintln!(
            "net-engine: --cleanup requires Windows and the Wintun backend; \
             this host has neither"
        );
        let _ = args;
        ExitCode::from(crate::EXIT_TUN)
    }
}

#[cfg(windows)]
fn run_windows(args: &args::CleanupArgs) -> ExitCode {
    use crate::platform::windows::{acquire_instance_mutex, is_already_running};
    use crate::{EXIT_ALREADY_RUNNING, EXIT_CLEANUP_INCOMPLETE};

    // Holding the mutex until process exit proves no engine for this TUN name
    // can be running during deletion (SPEC §18.8.5 step 1).
    let _mutex = match acquire_instance_mutex(&args.tun_name) {
        Ok(mutex) => mutex,
        Err(error) if is_already_running(&error) => {
            eprintln!(
                "net-engine: cannot clean up while the p2p-net engine for {} is running; \
                 stop the network in p2p-net, wait for the engine to exit, then retry",
                args.tun_name
            );
            return ExitCode::from(EXIT_ALREADY_RUNNING);
        }
        Err(error) => {
            eprintln!(
                "net-engine: cannot take the {} instance mutex: {error}; \
                 cleanup was not attempted",
                args.tun_name
            );
            return ExitCode::from(EXIT_CLEANUP_INCOMPLETE);
        }
    };

    match net_core::tun::cleanup_installation(&args.tun_name) {
        Ok(report) => {
            report_outcome(&args.tun_name, &report);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!(
                "net-engine: cleanup incomplete for {}: {error}",
                args.tun_name
            );
            eprintln!(
                "net-engine: if a Wintun adapter or driver remains, remove it in Device Manager \
                 or with `pnputil /enum-drivers` and `pnputil /delete-driver <oemNN.inf> /uninstall`"
            );
            ExitCode::from(EXIT_CLEANUP_INCOMPLETE)
        }
    }
}

#[cfg(windows)]
fn report_outcome(tun_name: &str, report: &net_core::tun::CleanupReport) {
    use net_core::tun::AdapterCleanupOutcome;

    match report.adapter {
        AdapterCleanupOutcome::Removed => {
            println!("net-engine: removed the p2p-net adapter {tun_name}");
        }
        AdapterCleanupOutcome::Absent => {
            println!("net-engine: no p2p-net adapter {tun_name} was present");
        }
    }
    if report.other_wintun_adapters > 0 {
        println!(
            "net-engine: {} other Wintun adapter(s) remain; kept the shared Wintun driver \
             for them (WireGuard/Tailscale/etc. keep working)",
            report.other_wintun_adapters
        );
    } else if report.driver_removed {
        println!("net-engine: uninstalled the shared Wintun driver");
    }
    println!("net-engine: user data and HKCU\\Software\\p2p-net\\DataDir were left untouched");
}
