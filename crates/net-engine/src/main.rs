//! `net-engine` process entry (ticket 054 skeleton, SPEC §18.2.2/§18.10 W2).
//!
//! This ticket supplies only the pieces the Windows TUN ticket needs:
//!
//! * `--version` prints `net-engine <version> (protocol <n>)` and never checks
//!   elevation, so the GUI can run it before the UAC prompt.
//! * `--self-test-tun --config <absolute>` exercises the Wintun provider on a
//!   real Windows host. It is hidden from help output and is not a user
//!   interface.
//!
//! Ticket 055 adds the named-pipe IPC, single-instance mutex and full lifecycle
//! (`--pipe`, `--nonce`, `--gui-pid`, `--protocol-version`, `--data-dir`,
//! `--log-dir`, `--cleanup`). Those flags are intentionally absent here.

mod self_test;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

/// GUI ↔ engine pipe protocol version (SPEC §18.2.2).
pub const PIPE_PROTOCOL_VERSION: u32 = 1;

/// `--version` payload; clap prefixes the binary name.
pub const ENGINE_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (protocol 1)");

/// Stable exit code for a malformed/relative/UNC config path (SPEC §18.2.2).
pub const EXIT_USAGE: u8 = 2;
/// Stable exit code for a TUN/driver/address/MTU/route failure.
pub const EXIT_TUN: u8 = 3;
/// Stable exit code for a failed packet round-trip.
pub const EXIT_PACKET: u8 = 4;
/// Stable exit code when the adapter or route survived cleanup.
pub const EXIT_CLEANUP: u8 = 5;
/// Reserved for ticket 055: engine started without an elevated token.
pub const EXIT_NOT_ELEVATED: u8 = 10;

#[derive(Debug, Parser)]
#[command(
    name = "net-engine",
    version = ENGINE_VERSION,
    about = "p2p-net privileged engine (Windows v0.2)"
)]
struct Cli {
    /// Hidden Windows TUN self-test; not a user-facing command.
    #[arg(long, hide = true, requires = "config")]
    self_test_tun: bool,

    /// Absolute config path for the hidden TUN self-test.
    #[arg(long, value_name = "PATH", hide = true, requires = "self_test_tun")]
    config: Option<PathBuf>,
}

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
    let text = path.to_string_lossy();
    if text.is_empty() {
        return Err(ConfigPathError::Empty);
    }
    if looks_like_unc(&text) {
        return Err(ConfigPathError::Unc);
    }
    if !is_absolute_like(&text) {
        return Err(ConfigPathError::Relative);
    }
    Ok(())
}

/// Absolute-path syntax for both Windows (`C:\...`, `C:/...`) and Unix
/// (`/...`), independent of the host running the test.
fn is_absolute_like(text: &str) -> bool {
    if text.starts_with('/') {
        return true;
    }
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn looks_like_unc(text: &str) -> bool {
    text.starts_with(r"\\") || text.starts_with("//")
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    if cli.self_test_tun {
        let Some(path) = cli.config else {
            // `requires` normally makes this unreachable; keep the stable code.
            return ExitCode::from(EXIT_USAGE);
        };
        if let Err(error) = validate_config_argument(&path) {
            eprintln!("net-engine: {}", error.message());
            return ExitCode::from(EXIT_USAGE);
        }
        return self_test::run(&path);
    }

    eprintln!(
        "net-engine: engine IPC and lifecycle are implemented in ticket 055; \
         only --version and the hidden --self-test-tun exist today"
    );
    ExitCode::from(EXIT_USAGE)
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
