//! `net-engine` library surface (tickets 054–056, SPEC §18.2/§18.3).
//!
//! The privileged binary is a thin wrapper around this crate; keeping the
//! argument, framing, session and preflight logic in a library lets the
//! process-level tests and the test-only `headless-e2e` client reuse the exact
//! production wire protocol instead of a second implementation.
//!
//! * `--version` prints `net-engine <version> (protocol <n>)` without checking
//!   elevation, for the GUI's pre-UAC preflight and CI.
//! * The hidden `--self-test-tun` exercises the Wintun provider on a real
//!   Windows host (ticket 054).
//! * The full engine mode parses the GUI's absolute arguments, requires an
//!   elevated token, takes the global instance mutex, serves one named pipe
//!   connection and cleans up on `stop`, disconnect or GUI exit (ticket 055).

// The engine consumer (`engine`, `platform::windows`) and the named-pipe
// session exist only on Windows. On a Linux build the shared modules must
// still compile so their cross-platform tests can run; they are deliberately
// unreferenced there.
#![cfg_attr(not(windows), allow(dead_code))]

pub mod args;
pub mod cleanup;
#[cfg(windows)]
pub mod engine;
pub mod harness;
pub mod identity_context;
pub mod logging;
pub mod platform;
pub mod preflight;
pub mod protocol;
pub mod self_test;
pub mod session;

use std::path::Path;
use std::process::ExitCode;

use crate::args::Cli;

/// GUI ↔ engine pipe protocol version (SPEC §18.2.2), shared with the GUI.
pub use net_core::ipc::PIPE_PROTOCOL_VERSION;

/// `--version` payload; clap prefixes the binary name.
pub const ENGINE_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (protocol 1)");

/// Stable exit code for a malformed argument or invalid configuration.
pub const EXIT_USAGE: u8 = 2;
/// Stable exit code for a TUN/driver/address/MTU/route failure.
pub const EXIT_TUN: u8 = 3;
/// Stable exit code for a failed packet round-trip.
pub const EXIT_PACKET: u8 = 4;
/// Stable exit code when the adapter survived cleanup.
pub const EXIT_CLEANUP: u8 = 5;
/// Engine started without an elevated token.
pub const EXIT_NOT_ELEVATED: u8 = 10;
/// Post-UAC preflight or engine-start failure.
pub const EXIT_PREFLIGHT: u8 = 11;
/// The global `p2p-net-<tun_name>` mutex is held by another engine.
pub const EXIT_ALREADY_RUNNING: u8 = 12;
/// Pipe creation, handshake or protocol failure.
pub const EXIT_IPC: u8 = 13;
/// Fatal runtime error after the engine started.
pub const EXIT_RUNTIME_FATAL: u8 = 14;
/// The GUI never connected, exited, or the 30 s accept window elapsed.
pub const EXIT_GUI_ABSENT: u8 = 15;
/// Cleanup did not finish.
pub const EXIT_CLEANUP_INCOMPLETE: u8 = 16;

/// Why a config argument is unusable before touching the filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigPathError {
    /// Empty argument.
    Empty,
    /// Relative path; the engine never guesses a working directory.
    Relative,
    /// UNC path; rejected like the rest of the engine surface.
    Unc,
}

impl ConfigPathError {
    fn message(self) -> &'static str {
        match self {
            Self::Empty => "config path must not be empty",
            Self::Relative => "config path must be absolute",
            Self::Unc => "config path must not be a UNC path",
        }
    }
}

/// Validate the self-test config path without reading it.
///
/// The check is deliberately platform-neutral: UNC-looking paths are rejected
/// even where the host cannot express them, so the rule is testable on Linux.
pub fn validate_config_argument(path: &Path) -> Result<(), ConfigPathError> {
    args::validate_path_shape(path).map_err(|error| match error {
        args::PathError::Empty => ConfigPathError::Empty,
        args::PathError::Relative => ConfigPathError::Relative,
        args::PathError::Unc => ConfigPathError::Unc,
        // A structural shape check cannot report these; keep a stable answer.
        args::PathError::NotFound | args::PathError::Reparse | args::PathError::NotRegular => {
            ConfigPathError::Relative
        }
    })
}

/// Run the hidden `--self-test-tun` mode after argument validation.
pub fn run_self_test(cli: &Cli) -> ExitCode {
    let Some(path) = cli.config.clone() else {
        eprintln!("net-engine: --self-test-tun requires --config <absolute path>");
        return ExitCode::from(EXIT_USAGE);
    };
    if let Err(error) = validate_config_argument(&path) {
        eprintln!("net-engine: {}", error.message());
        return ExitCode::from(EXIT_USAGE);
    }
    self_test::run(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_constant_matches_protocol_number() {
        assert_eq!(
            ENGINE_VERSION,
            format!(
                "{} (protocol {})",
                env!("CARGO_PKG_VERSION"),
                PIPE_PROTOCOL_VERSION
            )
        );
    }

    #[test]
    fn absolute_host_path_is_accepted() {
        assert_eq!(
            validate_config_argument(Path::new("/etc/p2p-net/config.toml")),
            Ok(())
        );
        assert_eq!(
            validate_config_argument(Path::new(r"C:\ProgramData\p2p-net\config.toml")),
            Ok(()),
            "Windows-style absolute paths are structurally valid"
        );
    }

    #[test]
    fn relative_and_empty_paths_are_rejected() {
        assert_eq!(
            validate_config_argument(Path::new("config.toml")),
            Err(ConfigPathError::Relative)
        );
        assert_eq!(
            validate_config_argument(Path::new("")),
            Err(ConfigPathError::Empty)
        );
    }

    #[test]
    fn unc_paths_are_rejected_before_absolute_checks() {
        assert_eq!(
            validate_config_argument(Path::new(r"\\server\share\config.toml")),
            Err(ConfigPathError::Unc)
        );
        assert_eq!(
            validate_config_argument(Path::new("//server/share/config.toml")),
            Err(ConfigPathError::Unc)
        );
    }
}
