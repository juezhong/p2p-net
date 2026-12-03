//! `net-engine --cleanup` uninstall mode (ticket 062, SPEC §18.8.5).
//!
//! This mode is deliberately separate from the engine: it never creates a
//! named pipe, never starts a data plane and only reads `config.toml` to learn
//! the user's TUN name. It takes the same `Global\p2p-net-<tun_name>` mutex as
//! a running engine, so a live network blocks cleanup instead of having its
//! adapter deleted under it.
//!
//! Cleanup removes only p2p-net's adapter (name + deterministic GUID/tunnel
//! type) and only uninstalls the shared Wintun driver when no other Wintun
//! adapter exists. Everything ambiguous fails with the stable "cleanup
//! incomplete" exit code and actionable guidance. The real Win32 device
//! removal is only exercised on a real Windows host (SPEC §18.11).
//!
//! `ExecShellWait` cannot report the elevated child's exit code, so
//! `--result-file` writes `ok` or `failed` + detail before exiting. The NSIS
//! hook reads it and reports the real outcome instead of assuming success.

use std::path::Path;
use std::process::ExitCode;

use crate::args::{self, Cli};
use crate::EXIT_USAGE;

/// Observable outcome written to `--result-file`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CleanupOutcome {
    /// `true` only when the requested adapter/driver cleanup completed.
    ok: bool,
    /// Detail for the engine log and the result file.
    message: String,
}

impl CleanupOutcome {
    // Only the Windows cleanup path produces a success outcome at runtime;
    // Linux still needs the shape for the result-file test and the failure path.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn success(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
        }
    }

    fn failed(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: message.into(),
        }
    }
}

/// Validate `--cleanup` arguments, then run the platform cleanup.
pub fn run(cli: &Cli) -> ExitCode {
    let args = match args::cleanup_args(cli) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("net-engine: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let (exit, outcome) = run_cleanup(&args);
    if let Some(path) = &args.result_file {
        if let Err(error) = write_result_file(path, &outcome) {
            eprintln!(
                "net-engine: cannot write the cleanup result to {}: {error}",
                path.display()
            );
        }
    }
    exit
}

fn run_cleanup(args: &args::CleanupArgs) -> (ExitCode, CleanupOutcome) {
    #[cfg(windows)]
    {
        run_windows(args)
    }
    #[cfg(not(windows))]
    {
        eprintln!(
            "net-engine: --cleanup requires Windows and the Wintun backend; \
             this host has neither"
        );
        let _ = args;
        (
            ExitCode::from(crate::EXIT_TUN),
            CleanupOutcome::failed("cleanup requires Windows and Wintun"),
        )
    }
}

/// Write `ok` or `failed` + detail so the uninstaller can read the truth.
///
/// Success is exactly the two bytes `ok` (no trailing newline); failure starts
/// with a `failed` line. The NSIS hook compares the first line, so these first
/// lines are the stable contract.
fn write_result_file(path: &Path, outcome: &CleanupOutcome) -> std::io::Result<()> {
    let mut contents = String::new();
    contents.push_str(if outcome.ok { "ok" } else { "failed" });
    if !outcome.ok && !outcome.message.is_empty() {
        contents.push('\n');
        contents.push_str(&outcome.message);
        contents.push('\n');
    }
    std::fs::write(path, contents)
}

#[cfg(windows)]
fn run_windows(args: &args::CleanupArgs) -> (ExitCode, CleanupOutcome) {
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
            return (
                ExitCode::from(EXIT_ALREADY_RUNNING),
                CleanupOutcome::failed(format!(
                    "the p2p-net engine for {} is still running; stop the network first",
                    args.tun_name
                )),
            );
        }
        Err(error) => {
            eprintln!(
                "net-engine: cannot take the {} instance mutex: {error}; \
                 cleanup was not attempted",
                args.tun_name
            );
            return (
                ExitCode::from(EXIT_CLEANUP_INCOMPLETE),
                CleanupOutcome::failed(format!(
                    "could not take the {} instance mutex: {error}",
                    args.tun_name
                )),
            );
        }
    };

    match net_core::tun::cleanup_installation(&args.tun_name) {
        Ok(report) => {
            report_outcome(&args.tun_name, &report);
            let message = format!(
                "adapter {}: {:?}; other Wintun adapters: {}; shared driver removed: {}",
                args.tun_name, report.adapter, report.other_wintun_adapters, report.driver_removed
            );
            (ExitCode::SUCCESS, CleanupOutcome::success(message))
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
            (
                ExitCode::from(EXIT_CLEANUP_INCOMPLETE),
                CleanupOutcome::failed(format!(
                    "cleanup incomplete for {}: {error}",
                    args.tun_name
                )),
            )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_file_marks_success_and_failure_truthfully() {
        let dir =
            std::env::temp_dir().join(format!("p2p-net-cleanup-result-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("result.txt");

        write_result_file(&path, &CleanupOutcome::success("removed")).expect("success file");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "ok");

        write_result_file(
            &path,
            &CleanupOutcome::failed("adapter is busy; remove it manually"),
        )
        .expect("failure file");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.starts_with("failed\n"), "{text}");
        assert!(text.contains("remove it manually"), "{text}");

        std::fs::remove_dir_all(&dir).ok();
    }
}
