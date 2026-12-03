//! Command-line surface and argument validation (ticket 055, SPEC §18.2.2).
//!
//! The engine is launched by the GUI with absolute paths only. Everything the
//! GUI passes is re-validated here before the process touches a pipe: a bad
//! argument always exits with [`crate::EXIT_USAGE`] (2), regardless of whether
//! the token is elevated.
//!
//! Path *shape* checks are platform-neutral so they are unit-tested on Linux;
//! filesystem checks (regular file/directory, no reparse point or symbolic
//! link) use the native metadata call on each platform.

use std::fmt;
use std::path::{Path, PathBuf};

use clap::Parser;

/// Prefix of the engine's named pipe (`\\.\pipe\p2p-net-<32 hex>`).
pub const PIPE_NAME_PREFIX: &str = r"\\.\pipe\p2p-net-";

/// Full engine command line.
///
/// `--version` and `--help` are handled by clap before any of this is used,
/// so they never require elevation. `--self-test-tun` is the hidden ticket 054
/// driver; the test-only switches exist only with the `test-tun` feature.
#[derive(Debug, Parser)]
#[command(
    name = "net-engine",
    version = crate::ENGINE_VERSION,
    about = "p2p-net privileged engine (Windows v0.2)"
)]
pub struct Cli {
    /// Hidden Windows TUN self-test; not a user-facing command.
    #[arg(long, hide = true)]
    pub self_test_tun: bool,

    /// Absolute `--pipe` path given by the GUI (`\\.\pipe\p2p-net-<32 hex>`).
    #[arg(long, value_name = "PIPE")]
    pub pipe: Option<String>,

    /// 128-bit handshake nonce, 32 hex characters.
    #[arg(long, value_name = "HEX")]
    pub nonce: Option<String>,

    /// PID of the GUI process that will connect.
    #[arg(long, value_name = "PID")]
    pub gui_pid: Option<u32>,

    /// GUI <-> engine pipe protocol version (must match exactly).
    #[arg(long, value_name = "N")]
    pub protocol_version: Option<u32>,

    /// Absolute `config.toml` path.
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Absolute data directory.
    #[arg(long, value_name = "PATH")]
    pub data_dir: Option<PathBuf>,

    /// Absolute log directory (`engine-*.log`).
    #[arg(long, value_name = "PATH")]
    pub log_dir: Option<PathBuf>,

    /// GUI-local display name; becomes `EngineOptions.hostname` (ticket 057
    /// stores it in HKCU, which an elevated engine cannot reliably read).
    #[arg(long, value_name = "NAME")]
    pub display_name: Option<String>,

    /// Test only: run with the in-memory mock TUN instead of Wintun.
    #[cfg(feature = "test-tun")]
    #[arg(long, hide = true)]
    pub mock_tun: bool,

    /// Test only: make the elevation self-check fail deterministically.
    #[cfg(feature = "test-tun")]
    #[arg(long, hide = true)]
    pub mock_unelevated: bool,
}

/// Validated engine launch arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineArgs {
    /// Full pipe path.
    pub pipe: String,
    /// Handshake nonce.
    pub nonce: String,
    /// GUI process id.
    pub gui_pid: u32,
    /// Requested protocol version.
    pub protocol_version: u32,
    /// Configuration file.
    pub config: PathBuf,
    /// Data directory.
    pub data_dir: PathBuf,
    /// Log directory.
    pub log_dir: PathBuf,
    /// Optional GUI-local display name overriding the OS hostname.
    pub display_name: Option<String>,
}

/// Argument or path problem found before touching the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgsError {
    /// A required switch is absent.
    Missing(&'static str),
    /// `--pipe` is not in the engine's namespace.
    BadPipe,
    /// `--nonce` is not 32 hex characters.
    BadNonce,
    /// `--gui-pid` is zero.
    BadGuiPid,
    /// Protocol version is not the one this build speaks.
    ProtocolMismatch {
        /// Version compiled into this engine.
        expected: u32,
        /// Version supplied by the GUI.
        got: u32,
    },
    /// A path is structurally unusable.
    Path(PathError),
}

impl fmt::Display for ArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(flag) => write!(f, "missing required argument {flag}"),
            Self::BadPipe => write!(f, "--pipe must be {}{{32 hex}}", PIPE_NAME_PREFIX),
            Self::BadNonce => f.write_str("--nonce must be exactly 32 hex characters"),
            Self::BadGuiPid => f.write_str("--gui-pid must be a non-zero process id"),
            Self::ProtocolMismatch { expected, got } => write!(
                f,
                "--protocol-version must be exactly {expected} (got {got})"
            ),
            Self::Path(error) => error.fmt(f),
        }
    }
}

/// Why a path argument is rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    /// Empty argument.
    Empty,
    /// Relative path; the engine never guesses a working directory.
    Relative,
    /// UNC path.
    Unc,
    /// The path does not exist.
    NotFound,
    /// A symbolic link, junction or other reparse point.
    Reparse,
    /// Neither a regular file nor a directory, as the argument requires.
    NotRegular,
}

impl PathError {
    /// Stable, loggable description (no user data).
    pub fn message(&self) -> &'static str {
        match self {
            Self::Empty => "path must not be empty",
            Self::Relative => "path must be absolute",
            Self::Unc => "path must not be a UNC path",
            Self::NotFound => "path does not exist",
            Self::Reparse => "path must not be a symbolic link or reparse point",
            Self::NotRegular => "path has the wrong file type",
        }
    }
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// What an argument expects to find on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathExpectation {
    /// A regular file.
    File,
    /// A directory.
    Directory,
}

/// Validate `--pipe`: exact engine namespace plus 32 hex characters.
pub fn validate_pipe_name(name: &str) -> Result<(), ArgsError> {
    let Some(suffix) = name.strip_prefix(PIPE_NAME_PREFIX) else {
        return Err(ArgsError::BadPipe);
    };
    if suffix.len() != 32 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ArgsError::BadPipe);
    }
    Ok(())
}

/// Validate `--nonce`: exactly 32 hex characters.
pub fn validate_nonce(nonce: &str) -> Result<(), ArgsError> {
    if nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ArgsError::BadNonce)
    }
}

/// Validate `--protocol-version`: the pipe protocol is an exact match.
pub fn validate_protocol_version(version: u32) -> Result<(), ArgsError> {
    if version == crate::PIPE_PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(ArgsError::ProtocolMismatch {
            expected: crate::PIPE_PROTOCOL_VERSION,
            got: version,
        })
    }
}

/// Structural path check that never touches the filesystem.
pub fn validate_path_shape(path: &Path) -> Result<(), PathError> {
    let text = path.to_string_lossy();
    if text.is_empty() {
        return Err(PathError::Empty);
    }
    if looks_like_unc(&text) {
        return Err(PathError::Unc);
    }
    if !is_absolute_like(&text) {
        return Err(PathError::Relative);
    }
    Ok(())
}

/// Absolute-path syntax for Windows (`C:\...`, `C:/...`) and Unix (`/...`),
/// independent of the host running the test.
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

/// Turn the parsed CLI into validated engine arguments.
pub fn engine_args(cli: &Cli) -> Result<EngineArgs, ArgsError> {
    let pipe = cli.pipe.clone().ok_or(ArgsError::Missing("--pipe"))?;
    let nonce = cli.nonce.clone().ok_or(ArgsError::Missing("--nonce"))?;
    let gui_pid = cli.gui_pid.ok_or(ArgsError::Missing("--gui-pid"))?;
    let protocol_version = cli
        .protocol_version
        .ok_or(ArgsError::Missing("--protocol-version"))?;
    let config = cli.config.clone().ok_or(ArgsError::Missing("--config"))?;
    let data_dir = cli
        .data_dir
        .clone()
        .ok_or(ArgsError::Missing("--data-dir"))?;
    let log_dir = cli.log_dir.clone().ok_or(ArgsError::Missing("--log-dir"))?;

    validate_pipe_name(&pipe)?;
    validate_nonce(&nonce)?;
    if gui_pid == 0 {
        return Err(ArgsError::BadGuiPid);
    }
    validate_protocol_version(protocol_version)?;
    validate_path_shape(&config).map_err(ArgsError::Path)?;
    validate_path_shape(&data_dir).map_err(ArgsError::Path)?;
    validate_path_shape(&log_dir).map_err(ArgsError::Path)?;

    Ok(EngineArgs {
        pipe,
        nonce,
        gui_pid,
        protocol_version,
        config,
        data_dir,
        log_dir,
        display_name: cli.display_name.clone(),
    })
}

/// Filesystem checks: regular file/directory and no reparse point or symlink.
pub fn validate_existing_paths(args: &EngineArgs) -> Result<(), PathError> {
    inspect_path(&args.config, PathExpectation::File)?;
    inspect_path(&args.data_dir, PathExpectation::Directory)?;
    inspect_path(&args.log_dir, PathExpectation::Directory)?;
    Ok(())
}

#[cfg(windows)]
fn inspect_path(path: &Path, expected: PathExpectation) -> Result<(), PathError> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        INVALID_FILE_ATTRIBUTES,
    };

    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call.
    let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Err(PathError::NotFound);
    }
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(PathError::Reparse);
    }
    let is_directory = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    match (expected, is_directory) {
        (PathExpectation::File, false) | (PathExpectation::Directory, true) => Ok(()),
        _ => Err(PathError::NotRegular),
    }
}

#[cfg(not(windows))]
fn inspect_path(path: &Path, expected: PathExpectation) -> Result<(), PathError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| PathError::NotFound)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(PathError::Reparse);
    }
    match (expected, file_type) {
        (PathExpectation::File, kind) if kind.is_file() => Ok(()),
        (PathExpectation::Directory, kind) if kind.is_dir() => Ok(()),
        _ => Err(PathError::NotRegular),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn valid_cli() -> Cli {
        Cli::try_parse_from([
            "net-engine",
            "--pipe",
            r"\\.\pipe\p2p-net-0123456789abcdef0123456789abcdef",
            "--nonce",
            "0123456789abcdef0123456789abcdef",
            "--gui-pid",
            "4242",
            "--protocol-version",
            "1",
            "--config",
            "/tmp/config.toml",
            "--data-dir",
            "/tmp/data",
            "--log-dir",
            "/tmp/logs",
        ])
        .expect("valid command line")
    }

    #[test]
    fn cli_shape_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn valid_arguments_are_accepted() {
        let args = engine_args(&valid_cli()).expect("valid");
        assert_eq!(args.gui_pid, 4242);
        assert_eq!(args.protocol_version, 1);
        assert_eq!(
            args.pipe,
            r"\\.\pipe\p2p-net-0123456789abcdef0123456789abcdef"
        );
    }

    #[test]
    fn every_required_switch_is_reported() {
        let mut cli = valid_cli();
        cli.pipe = None;
        assert_eq!(engine_args(&cli), Err(ArgsError::Missing("--pipe")));
        let mut cli = valid_cli();
        cli.nonce = None;
        assert_eq!(engine_args(&cli), Err(ArgsError::Missing("--nonce")));
        let mut cli = valid_cli();
        cli.gui_pid = None;
        assert_eq!(engine_args(&cli), Err(ArgsError::Missing("--gui-pid")));
        let mut cli = valid_cli();
        cli.protocol_version = None;
        assert_eq!(
            engine_args(&cli),
            Err(ArgsError::Missing("--protocol-version"))
        );
        let mut cli = valid_cli();
        cli.config = None;
        assert_eq!(engine_args(&cli), Err(ArgsError::Missing("--config")));
        let mut cli = valid_cli();
        cli.data_dir = None;
        assert_eq!(engine_args(&cli), Err(ArgsError::Missing("--data-dir")));
        let mut cli = valid_cli();
        cli.log_dir = None;
        assert_eq!(engine_args(&cli), Err(ArgsError::Missing("--log-dir")));
    }

    #[test]
    fn pipe_names_outside_the_namespace_are_rejected() {
        let mut cli = valid_cli();
        cli.pipe = Some(r"\\.\pipe\other".into());
        assert_eq!(engine_args(&cli), Err(ArgsError::BadPipe));
        let mut cli = valid_cli();
        cli.pipe = Some(r"\\.\pipe\p2p-net-xyz".into());
        assert_eq!(engine_args(&cli), Err(ArgsError::BadPipe));
        let mut cli = valid_cli();
        cli.pipe = Some(r"\\.\pipe\p2p-net-0123456789abcdef0123456789abcde".into());
        assert_eq!(engine_args(&cli), Err(ArgsError::BadPipe));
    }

    #[test]
    fn pipe_names_accept_uppercase_hex() {
        assert_eq!(
            validate_pipe_name(r"\\.\pipe\p2p-net-ABCDEF0123456789ABCDEF0123456789"),
            Ok(())
        );
    }

    #[test]
    fn nonces_are_exactly_32_hex_characters() {
        assert_eq!(validate_nonce(&"a".repeat(32)), Ok(()));
        assert_eq!(validate_nonce(&"a".repeat(31)), Err(ArgsError::BadNonce));
        assert_eq!(validate_nonce(&"g".repeat(32)), Err(ArgsError::BadNonce));
    }

    #[test]
    fn protocol_versions_must_match_exactly() {
        assert_eq!(validate_protocol_version(1), Ok(()));
        assert_eq!(
            validate_protocol_version(2),
            Err(ArgsError::ProtocolMismatch {
                expected: 1,
                got: 2
            })
        );
    }

    #[test]
    fn a_zero_gui_pid_is_rejected() {
        let mut cli = valid_cli();
        cli.gui_pid = Some(0);
        assert_eq!(engine_args(&cli), Err(ArgsError::BadGuiPid));
    }

    #[test]
    fn relative_and_unc_paths_are_rejected() {
        assert_eq!(
            validate_path_shape(Path::new("config.toml")),
            Err(PathError::Relative)
        );
        assert_eq!(validate_path_shape(Path::new("")), Err(PathError::Empty));
        assert_eq!(
            validate_path_shape(Path::new(r"\\server\share\config.toml")),
            Err(PathError::Unc)
        );
        assert_eq!(
            validate_path_shape(Path::new("//server/share/config.toml")),
            Err(PathError::Unc)
        );
        assert_eq!(
            validate_path_shape(Path::new(r"C:\ProgramData\p2p-net\config.toml")),
            Ok(())
        );
        assert_eq!(
            validate_path_shape(Path::new("/etc/p2p-net/config.toml")),
            Ok(())
        );
    }

    #[test]
    fn existing_paths_are_checked_by_type() {
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-engine-args-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let file = dir.join("config.toml");
        std::fs::write(&file, "").expect("config file");
        let args = EngineArgs {
            pipe: r"\\.\pipe\p2p-net-0123456789abcdef0123456789abcdef".into(),
            nonce: "a".repeat(32),
            gui_pid: 1,
            protocol_version: 1,
            config: file.clone(),
            data_dir: dir.clone(),
            log_dir: dir.clone(),
            display_name: None,
        };
        assert_eq!(validate_existing_paths(&args), Ok(()));

        let wrong = EngineArgs {
            config: dir.clone(),
            ..args.clone()
        };
        assert_eq!(validate_existing_paths(&wrong), Err(PathError::NotRegular));
        let missing = EngineArgs {
            config: dir.join("missing.toml"),
            ..args.clone()
        };
        assert_eq!(validate_existing_paths(&missing), Err(PathError::NotFound));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_are_rejected() {
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-engine-link-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let target = dir.join("config.toml");
        std::fs::write(&target, "").expect("target");
        let link = dir.join("link.toml");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert_eq!(
            inspect_path(&link, PathExpectation::File),
            Err(PathError::Reparse)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    fn unique_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }
}
