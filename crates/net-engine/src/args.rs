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

pub use net_core::ipc::PIPE_NAME_PREFIX;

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

    /// Uninstall thorough cleanup: remove p2p-net's adapter and, only when no
    /// other Wintun adapters exist, the shared driver (SPEC §18.8.5).
    #[arg(long)]
    pub cleanup: bool,

    /// TUN name whose adapter `--cleanup` may remove. Required with
    /// `--cleanup` unless `--config`/`--data-dir` supplies it; the same
    /// 1–15 character rule as `config.toml`.
    #[arg(long, value_name = "NAME")]
    pub tun_name: Option<String>,

    /// Write `ok` or `failed` plus a message to this absolute file before
    /// `--cleanup` exits, so the uninstaller can report the real outcome
    /// (`ExecShellWait` does not expose the child exit code).
    #[arg(long, value_name = "PATH")]
    pub result_file: Option<PathBuf>,
}

/// Validated `--cleanup` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupArgs {
    /// TUN name the cleanup may remove; never a wildcard. Derived from
    /// `--tun-name`, `--config` or `--data-dir\config.toml`.
    pub tun_name: String,
    /// Optional file that receives the cleanup outcome before exit.
    pub result_file: Option<PathBuf>,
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
    /// `--cleanup` was combined with a switch that belongs to engine mode.
    Conflicting(&'static str),
    /// `--tun-name` is empty, too long, or contains `/`/whitespace.
    BadTunName,
    /// More than one of `--tun-name`, `--config`, `--data-dir` was given.
    MultipleTunSources,
    /// `--config`/`--data-dir` did not yield a readable configuration.
    Config(String),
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
            Self::Conflicting(flag) => write!(f, "argument {flag} cannot be used in this mode"),
            Self::BadTunName => {
                f.write_str("--tun-name must be 1..=15 characters without '/' or whitespace")
            }
            Self::MultipleTunSources => {
                f.write_str("give exactly one of --tun-name, --config or --data-dir to --cleanup")
            }
            Self::Config(error) => write!(f, "cannot read the cleanup configuration: {error}"),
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

/// Validate `--tun-name` with the same rule as a loaded `config.toml`.
pub fn validate_cleanup_tun_name(name: &str) -> Result<(), ArgsError> {
    net_core::config::validate_tun_name(name).map_err(|_| ArgsError::BadTunName)
}

/// Turn `--cleanup` into validated arguments.
///
/// The TUN name comes from exactly one of `--tun-name`, `--config` or
/// `--data-dir` (the latter reads `<dir>\config.toml`). Deriving it from the
/// user's real configuration is what lets an uninstaller clean up a renamed
/// `[tun] name` (SPEC §18.8.5). Cleanup never builds a pipe or data plane, so
/// every engine-mode switch is rejected rather than silently ignored. The
/// hidden `--self-test-tun` mode is rejected too; the binary dispatches cleanup
/// before the self-test.
pub fn cleanup_args(cli: &Cli) -> Result<CleanupArgs, ArgsError> {
    if cli.self_test_tun {
        return Err(ArgsError::Conflicting("--self-test-tun"));
    }
    for (present, flag) in [
        (cli.pipe.is_some(), "--pipe"),
        (cli.nonce.is_some(), "--nonce"),
        (cli.gui_pid.is_some(), "--gui-pid"),
        (cli.protocol_version.is_some(), "--protocol-version"),
        (cli.log_dir.is_some(), "--log-dir"),
        (cli.display_name.is_some(), "--display-name"),
    ] {
        if present {
            return Err(ArgsError::Conflicting(flag));
        }
    }

    let sources = usize::from(cli.tun_name.is_some())
        + usize::from(cli.config.is_some())
        + usize::from(cli.data_dir.is_some());
    if sources == 0 {
        return Err(ArgsError::Missing("--tun-name, --config or --data-dir"));
    }
    if sources > 1 {
        return Err(ArgsError::MultipleTunSources);
    }

    let tun_name = if let Some(tun_name) = &cli.tun_name {
        validate_cleanup_tun_name(tun_name)?;
        tun_name.clone()
    } else if let Some(config) = &cli.config {
        validate_path_shape(config).map_err(ArgsError::Path)?;
        read_tun_name(config)?
    } else {
        let data_dir = cli.data_dir.as_deref().expect("exactly one source");
        validate_path_shape(data_dir).map_err(ArgsError::Path)?;
        read_tun_name(&data_dir.join("config.toml"))?
    };

    let result_file = match &cli.result_file {
        Some(path) => {
            validate_path_shape(path).map_err(ArgsError::Path)?;
            Some(path.clone())
        }
        None => None,
    };

    Ok(CleanupArgs {
        tun_name,
        result_file,
    })
}

/// Read `config.toml` and return its validated TUN name.
fn read_tun_name(config: &Path) -> Result<String, ArgsError> {
    let config = net_core::config::load_config(config)
        .map_err(|error| ArgsError::Config(error.to_string()))?;
    Ok(config.tun_name)
}

/// Turn the parsed CLI into validated engine arguments.
pub fn engine_args(cli: &Cli) -> Result<EngineArgs, ArgsError> {
    if cli.cleanup {
        return Err(ArgsError::Conflicting("--cleanup"));
    }
    if cli.tun_name.is_some() {
        return Err(ArgsError::Conflicting("--tun-name requires --cleanup"));
    }
    if cli.result_file.is_some() {
        return Err(ArgsError::Conflicting("--result-file requires --cleanup"));
    }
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

    // -- ticket 062: `--cleanup` argument contract -------------------------

    fn cleanup_cli(extra: &[&str]) -> Cli {
        let mut args = vec!["net-engine", "--cleanup", "--tun-name", "p2pnet0"];
        args.extend_from_slice(extra);
        Cli::try_parse_from(args).expect("cleanup command line")
    }

    #[test]
    fn cleanup_requires_a_tun_name_source() {
        let cli = Cli::try_parse_from(["net-engine", "--cleanup"]).expect("cleanup flag");
        assert_eq!(
            cleanup_args(&cli),
            Err(ArgsError::Missing("--tun-name, --config or --data-dir"))
        );
    }

    #[test]
    fn cleanup_accepts_the_documented_tun_name() {
        let args = cleanup_args(&cleanup_cli(&[])).expect("valid cleanup");
        assert_eq!(args.tun_name, "p2pnet0");
        let max = Cli::try_parse_from(["net-engine", "--cleanup", "--tun-name", "123456789012345"])
            .expect("15 characters");
        assert_eq!(
            cleanup_args(&max).expect("max length").tun_name,
            "123456789012345"
        );
    }

    #[test]
    fn cleanup_rejects_unusable_tun_names() {
        for bad in ["", "1234567890123456", "p2p net0", "p2p/net0"] {
            let cli = Cli::try_parse_from(["net-engine", "--cleanup", "--tun-name", bad])
                .expect("clap accepts the raw value");
            assert_eq!(cleanup_args(&cli), Err(ArgsError::BadTunName), "{bad:?}");
        }
    }

    #[test]
    fn cleanup_rejects_engine_only_arguments() {
        let cases: [(&[&str], &'static str); 6] = [
            (
                &[
                    "--pipe",
                    r"\\.\pipe\p2p-net-0123456789abcdef0123456789abcdef",
                ],
                "--pipe",
            ),
            (&["--nonce", "0123456789abcdef0123456789abcdef"], "--nonce"),
            (&["--gui-pid", "42"], "--gui-pid"),
            (&["--protocol-version", "1"], "--protocol-version"),
            (&["--log-dir", "/tmp/logs"], "--log-dir"),
            (&["--display-name", "host"], "--display-name"),
        ];
        for (extra, flag) in cases {
            assert_eq!(
                cleanup_args(&cleanup_cli(extra)),
                Err(ArgsError::Conflicting(flag)),
                "{flag}"
            );
        }
    }

    // -- uninstaller: derive the TUN name from the user's real config ------

    fn write_config(tag: &str, tun_name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-cleanup-args-{tag}-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut config = net_core::config_init::config_for_creator();
        config.tun_name = tun_name.to_string();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            net_core::config::render_config(&config).expect("render config"),
        )
        .expect("write config");
        (dir, path)
    }

    #[test]
    fn cleanup_derives_the_tun_name_from_an_absolute_config() {
        let (dir, path) = write_config("config", "renamed0");
        let cli = Cli::try_parse_from([
            "net-engine",
            "--cleanup",
            "--config",
            path.to_str().expect("UTF-8 path"),
        ])
        .expect("cleanup config");
        assert_eq!(cleanup_args(&cli).expect("valid").tun_name, "renamed0");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cleanup_derives_the_tun_name_from_a_data_directory() {
        let (dir, _path) = write_config("data-dir", "renamed1");
        let cli = Cli::try_parse_from([
            "net-engine",
            "--cleanup",
            "--data-dir",
            dir.to_str().expect("UTF-8 path"),
        ])
        .expect("cleanup data dir");
        assert_eq!(cleanup_args(&cli).expect("valid").tun_name, "renamed1");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cleanup_rejects_ambiguous_or_unreadable_tun_name_sources() {
        let (dir, path) = write_config("ambiguous", "renamed2");
        let both = Cli::try_parse_from([
            "net-engine",
            "--cleanup",
            "--tun-name",
            "p2pnet0",
            "--config",
            path.to_str().expect("UTF-8 path"),
        ])
        .expect("two sources");
        assert_eq!(cleanup_args(&both), Err(ArgsError::MultipleTunSources));

        // A data directory without config.toml is a hard error, not a silent
        // fallback to p2pnet0 (the NSIS hook only uses the fallback after
        // checking FileExists).
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).expect("empty dir");
        let missing = Cli::try_parse_from([
            "net-engine",
            "--cleanup",
            "--data-dir",
            empty.to_str().expect("UTF-8 path"),
        ])
        .expect("data dir");
        assert!(matches!(cleanup_args(&missing), Err(ArgsError::Config(_))));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cleanup_accepts_an_absolute_result_file() {
        let result = std::env::temp_dir().join("p2p-net-cleanup-result.txt");
        let cli = Cli::try_parse_from([
            "net-engine",
            "--cleanup",
            "--tun-name",
            "p2pnet0",
            "--result-file",
            result.to_str().expect("UTF-8 path"),
        ])
        .expect("result file");
        assert_eq!(cleanup_args(&cli).expect("valid").result_file, Some(result));

        let relative = Cli::try_parse_from([
            "net-engine",
            "--cleanup",
            "--tun-name",
            "p2pnet0",
            "--result-file",
            "result.txt",
        ])
        .expect("relative result file parses");
        assert_eq!(
            cleanup_args(&relative),
            Err(ArgsError::Path(PathError::Relative))
        );
    }

    #[test]
    fn cleanup_rejects_the_hidden_self_test_mode() {
        let cli = Cli::try_parse_from([
            "net-engine",
            "--cleanup",
            "--tun-name",
            "p2pnet0",
            "--self-test-tun",
        ])
        .expect("combined flags parse");
        assert_eq!(
            cleanup_args(&cli),
            Err(ArgsError::Conflicting("--self-test-tun"))
        );
    }

    #[test]
    fn engine_mode_rejects_the_cleanup_only_tun_name() {
        let mut cli = valid_cli();
        cli.tun_name = Some("p2pnet0".into());
        assert_eq!(
            engine_args(&cli),
            Err(ArgsError::Conflicting("--tun-name requires --cleanup"))
        );
    }
}
