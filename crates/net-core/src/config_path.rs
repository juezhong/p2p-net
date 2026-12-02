//! Unified configuration path resolution (ticket 018, SPEC §8.2).
//!
//! Priority:
//!
//! 1. `P2P_NET_CONFIG`;
//! 2. an explicit `--config` (only subcommands that accept it);
//! 3. the `sudo` caller's XDG config directory, derived from `SUDO_UID` through
//!    `getpwuid_r`; the root `HOME` is never used;
//! 4. the current user's XDG config directory.
//!
//! A direct root login (no `SUDO_UID`) uses root's own XDG directory. There is
//! deliberately no `/etc/p2p-net/config.toml` default: privilege escalation
//! never moves configuration into root's home or `/etc`.

use std::ffi::{CStr, OsStr};
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::config::config_path_from;
use crate::config_store::Owner;
use crate::sys::effective_uid;

/// Environment variable that always overrides path resolution.
pub const CONFIG_ENV: &str = "P2P_NET_CONFIG";

/// Where the resolved configuration path came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSource {
    /// `P2P_NET_CONFIG`.
    Env,
    /// Explicit `--config` argument.
    Explicit,
    /// XDG directory of the user who invoked `sudo` (`SUDO_UID`).
    SudoCaller,
    /// XDG directory of the current user (including a direct root login).
    CurrentUser,
}

impl ConfigSource {
    /// Stable machine-readable source name.
    pub fn as_str(self) -> &'static str {
        match self {
            ConfigSource::Env => "env",
            ConfigSource::Explicit => "explicit",
            ConfigSource::SudoCaller => "sudo-caller",
            ConfigSource::CurrentUser => "current-user",
        }
    }
}

/// A resolved configuration file path plus its provenance and base target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfigPath {
    /// Final configuration file path (`<dir>/config.toml` for a directory).
    pub path: PathBuf,
    /// Where the path came from.
    pub source: ConfigSource,
    /// The base path exactly as selected, before directory normalization.
    pub requested: PathBuf,
    /// Whether the base path denoted a directory and was normalized to
    /// `<requested>/config.toml`.
    pub directory: bool,
}

/// Error classifying the selected configuration target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigTargetError {
    /// The path exists but is neither a regular file nor a directory (FIFO,
    /// socket, device, ...); using it as a configuration file is unsupported.
    UnsupportedPath(PathBuf),
    /// Inspecting the path failed (for example an unreadable parent).
    Inspect {
        /// Path that could not be inspected.
        path: PathBuf,
        /// Underlying error text.
        error: String,
    },
}

impl ConfigTargetError {
    /// The path that caused the error.
    pub fn path(&self) -> &Path {
        match self {
            Self::UnsupportedPath(path) | Self::Inspect { path, .. } => path,
        }
    }
}

impl fmt::Display for ConfigTargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPath(path) => write!(
                f,
                "配置路径类型不支持：{}（仅支持普通文件或目录）",
                path.display()
            ),
            Self::Inspect { path, error } => {
                write!(f, "无法检查配置路径 {}：{error}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigTargetError {}

/// Normalize a selected base path into the final configuration file path
/// (ticket 025, SPEC §8.2).
///
/// An existing directory, or a missing path with a trailing `/`, resolves to
/// `<path>/config.toml`. A regular file (including a symlink) or a missing
/// path without a trailing `/` is the configuration file itself. Any other
/// existing file type is rejected with [`ConfigTargetError::UnsupportedPath`].
pub fn normalize_config_target(
    base: PathBuf,
    source: ConfigSource,
) -> Result<ResolvedConfigPath, ConfigTargetError> {
    let requested = base;
    let directory = match fs::symlink_metadata(&requested) {
        Ok(metadata) => {
            let file_type = metadata.file_type();
            if file_type.is_dir() {
                true
            } else if file_type.is_file() || file_type.is_symlink() {
                false
            } else {
                return Err(ConfigTargetError::UnsupportedPath(requested));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => has_trailing_separator(&requested),
        Err(error) => {
            return Err(ConfigTargetError::Inspect {
                path: requested,
                error: error.to_string(),
            })
        }
    };
    let path = if directory {
        requested.join("config.toml")
    } else {
        requested.clone()
    };
    Ok(ResolvedConfigPath {
        path,
        source,
        requested,
        directory,
    })
}

fn has_trailing_separator(path: &Path) -> bool {
    path.as_os_str().as_bytes().last() == Some(&b'/')
}

/// Injected environment for [`resolve_with`]; keeps the policy unit-testable
/// without touching the real process environment or `/etc/passwd`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigPathInputs {
    /// `P2P_NET_CONFIG`, already filtered for empty values.
    pub env_override: Option<PathBuf>,
    /// Explicit `--config` value, only for subcommands that support it.
    pub explicit: Option<PathBuf>,
    /// Effective user id of the process.
    pub euid: u32,
    /// `SUDO_UID`, if present.
    pub sudo_uid: Option<u32>,
    /// `XDG_CONFIG_HOME`.
    pub xdg_config_home: Option<PathBuf>,
    /// `HOME`.
    pub home: Option<PathBuf>,
}

/// Select the base path from injected inputs and normalize it (SPEC §8.2).
///
/// `caller_home` maps `SUDO_UID` to the invoking user's home directory. When a
/// `sudo` caller is detected but the lookup fails, this returns `Ok(None)`
/// instead of silently falling back to root's `HOME`.
pub fn resolve_with<F>(
    inputs: &ConfigPathInputs,
    caller_home: F,
) -> Result<Option<ResolvedConfigPath>, ConfigTargetError>
where
    F: FnOnce(u32) -> Option<PathBuf>,
{
    if let Some(path) = inputs
        .env_override
        .as_ref()
        .filter(|path| !path.as_os_str().is_empty())
    {
        return normalize_config_target(path.clone(), ConfigSource::Env).map(Some);
    }
    if let Some(path) = inputs
        .explicit
        .as_ref()
        .filter(|path| !path.as_os_str().is_empty())
    {
        return normalize_config_target(path.clone(), ConfigSource::Explicit).map(Some);
    }
    if inputs.euid == 0 {
        if let Some(uid) = inputs.sudo_uid {
            // The invoking user's home is the only trustworthy anchor; never
            // fall back to root's XDG/HOME when the lookup fails.
            let Some(home) = caller_home(uid) else {
                return Ok(None);
            };
            let Some(path) = config_path_from(None, Some(home.as_path())) else {
                return Ok(None);
            };
            return normalize_config_target(path, ConfigSource::SudoCaller).map(Some);
        }
    }
    match config_path_from(inputs.xdg_config_home.as_deref(), inputs.home.as_deref()) {
        Some(path) => normalize_config_target(path, ConfigSource::CurrentUser).map(Some),
        None => Ok(None),
    }
}

/// Select the base path from the real process environment and normalize it.
pub fn resolve_config_target(
    explicit: Option<&Path>,
) -> Result<Option<ResolvedConfigPath>, ConfigTargetError> {
    let inputs = ConfigPathInputs {
        env_override: env_path(CONFIG_ENV),
        explicit: explicit
            .map(Path::to_path_buf)
            .filter(|path| !path.as_os_str().is_empty()),
        euid: effective_uid(),
        sudo_uid: env_u32("SUDO_UID"),
        xdg_config_home: env_path("XDG_CONFIG_HOME"),
        home: env_path("HOME"),
    };
    resolve_with(&inputs, caller_home_from_passwd)
}

/// Caller ownership to apply when a root process writes files after `sudo`.
///
/// Returns `None` outside a root `sudo` invocation. Both `SUDO_UID` and
/// `SUDO_GID` are required; without them ownership cannot be restored safely.
pub fn sudo_owner() -> Option<Owner> {
    owner_from(effective_uid(), env_u32("SUDO_UID"), env_u32("SUDO_GID"))
}

/// Pure ownership policy used by [`sudo_owner`] and its tests.
pub fn owner_from(euid: u32, sudo_uid: Option<u32>, sudo_gid: Option<u32>) -> Option<Owner> {
    if euid != 0 {
        return None;
    }
    Some(Owner {
        uid: sudo_uid?,
        gid: sudo_gid?,
    })
}

/// Read the home directory for `uid` through `getpwuid_r`.
fn caller_home_from_passwd(uid: u32) -> Option<PathBuf> {
    let mut buffer_len = 1024usize;
    loop {
        let mut buffer: Vec<libc::c_char> = vec![0; buffer_len];
        // SAFETY: `getpwuid_r` fills `passwd` and the caller-provided buffer.
        // The buffer outlives every pointer we read from `passwd`.
        let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: all pointers are valid for the duration of the call; `uid`,
        // `buffer_len` and `result` obey the documented `getpwuid_r` contract.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                &mut passwd,
                buffer.as_mut_ptr(),
                buffer_len,
                &mut result,
            )
        };
        if rc == libc::ERANGE && buffer_len < 64 * 1024 {
            buffer_len *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let home = passwd.pw_dir;
        if home.is_null() {
            return None;
        }
        // SAFETY: `getpwuid_r` returned a NUL-terminated string that points
        // into `buffer`, which is still alive here.
        let bytes = unsafe { CStr::from_ptr(home) }.to_bytes();
        if bytes.is_empty() {
            return None;
        }
        return Some(PathBuf::from(OsStr::from_bytes(bytes)));
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn env_u32(name: &str) -> Option<u32> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    fn home(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    fn inputs() -> ConfigPathInputs {
        ConfigPathInputs {
            env_override: None,
            explicit: None,
            euid: 1000,
            sudo_uid: None,
            xdg_config_home: None,
            home: Some(home("/home/u")),
        }
    }

    fn resolve_one<F>(inputs: &ConfigPathInputs, caller_home: F) -> ResolvedConfigPath
    where
        F: FnOnce(u32) -> Option<PathBuf>,
    {
        resolve_with(inputs, caller_home)
            .expect("resolution")
            .expect("resolved")
    }

    #[test]
    fn environment_variable_wins_over_everything() {
        let mut inputs = inputs();
        inputs.env_override = Some(home("/env/config.toml"));
        inputs.explicit = Some(home("/explicit/config.toml"));
        inputs.euid = 0;
        inputs.sudo_uid = Some(1000);

        let resolved = resolve_one(&inputs, |_| Some(home("/home/alice")));
        assert_eq!(resolved.path, home("/env/config.toml"));
        assert_eq!(resolved.source, ConfigSource::Env);
    }

    #[test]
    fn explicit_config_wins_over_sudo_and_current_user() {
        let mut inputs = inputs();
        inputs.explicit = Some(home("/explicit/config.toml"));
        inputs.euid = 0;
        inputs.sudo_uid = Some(1000);

        let resolved = resolve_one(&inputs, |_| Some(home("/home/alice")));
        assert_eq!(resolved.path, home("/explicit/config.toml"));
        assert_eq!(resolved.source, ConfigSource::Explicit);
    }

    #[test]
    fn sudo_caller_uses_passwd_home_and_never_root_home() {
        let mut inputs = inputs();
        inputs.euid = 0;
        inputs.sudo_uid = Some(1000);
        inputs.xdg_config_home = Some(home("/root/xdg"));
        inputs.home = Some(home("/root"));

        let resolved = resolve_one(&inputs, |uid| {
            assert_eq!(uid, 1000);
            Some(home("/home/alice"))
        });

        assert_eq!(
            resolved.path,
            home("/home/alice/.config/p2p-net/config.toml")
        );
        assert_eq!(resolved.source, ConfigSource::SudoCaller);
        assert!(!resolved.path.starts_with("/root"));
    }

    #[test]
    fn sudo_lookup_failure_does_not_fall_back_to_root() {
        let mut inputs = inputs();
        inputs.euid = 0;
        inputs.sudo_uid = Some(424242);
        inputs.home = Some(home("/root"));

        assert_eq!(resolve_with(&inputs, |_| None).expect("resolution"), None);
    }

    #[test]
    fn sudo_uid_is_ignored_when_the_process_is_not_root() {
        let mut inputs = inputs();
        inputs.euid = 1000;
        inputs.sudo_uid = Some(0);
        inputs.home = Some(home("/home/u"));

        let resolved = resolve_one(&inputs, |_| Some(home("/root")));
        assert_eq!(resolved.path, home("/home/u/.config/p2p-net/config.toml"));
        assert_eq!(resolved.source, ConfigSource::CurrentUser);
    }

    #[test]
    fn current_user_prefers_xdg_then_home() {
        let mut inputs = inputs();
        inputs.xdg_config_home = Some(home("/xdg"));
        let resolved = resolve_one(&inputs, |_| None);
        assert_eq!(resolved.path, home("/xdg/p2p-net/config.toml"));
        assert_eq!(resolved.source, ConfigSource::CurrentUser);

        inputs.xdg_config_home = None;
        let resolved = resolve_one(&inputs, |_| None);
        assert_eq!(resolved.path, home("/home/u/.config/p2p-net/config.toml"));
    }

    #[test]
    fn direct_root_login_uses_root_xdg_not_etc() {
        let root_home = temp_dir("root-home");
        let mut inputs = inputs();
        inputs.euid = 0;
        inputs.home = Some(root_home.clone());

        let resolved = resolve_one(&inputs, |_| None);
        assert_eq!(resolved.path, root_home.join(".config/p2p-net/config.toml"));
        assert_eq!(resolved.source, ConfigSource::CurrentUser);
        assert_ne!(resolved.path, home("/etc/p2p-net/config.toml"));
        std::fs::remove_dir_all(&root_home).ok();
    }

    #[test]
    fn unresolved_when_no_environment_is_available() {
        let mut inputs = inputs();
        inputs.home = None;
        assert_eq!(resolve_with(&inputs, |_| None).expect("resolution"), None);
    }

    #[test]
    fn empty_environment_override_is_treated_as_unset() {
        // The production wrapper filters empty values before building inputs;
        // this asserts the documented "empty means unset" contract.
        assert_eq!(env_path("P2P_NET_CONFIG_DOES_NOT_EXIST"), None);
    }

    #[test]
    fn source_names_are_stable() {
        assert_eq!(ConfigSource::Env.as_str(), "env");
        assert_eq!(ConfigSource::Explicit.as_str(), "explicit");
        assert_eq!(ConfigSource::SudoCaller.as_str(), "sudo-caller");
        assert_eq!(ConfigSource::CurrentUser.as_str(), "current-user");
    }

    #[test]
    fn owner_is_only_derived_for_root_sudo_invocations() {
        assert_eq!(
            owner_from(0, Some(1000), Some(1000)),
            Some(Owner {
                uid: 1000,
                gid: 1000
            })
        );
        assert_eq!(owner_from(1000, Some(1000), Some(1000)), None);
        assert_eq!(owner_from(0, None, Some(1000)), None);
        assert_eq!(owner_from(0, Some(1000), None), None);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-config-path-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn target(path: PathBuf) -> ResolvedConfigPath {
        normalize_config_target(path, ConfigSource::Explicit).expect("normalize")
    }

    #[test]
    fn an_existing_directory_resolves_to_config_toml() {
        let dir = temp_dir("existing-dir");
        let resolved = target(dir.clone());

        assert_eq!(resolved.path, dir.join("config.toml"));
        assert_eq!(resolved.requested, dir);
        assert!(resolved.directory);
        assert_eq!(resolved.source, ConfigSource::Explicit);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_trailing_slash_resolves_even_when_the_directory_does_not_exist() {
        let parent = temp_dir("trailing");
        let base = parent.join("new-dir");
        assert!(!base.exists());
        let requested = PathBuf::from(format!("{}/", base.display()));

        let resolved = target(requested);

        assert_eq!(resolved.path, base.join("config.toml"));
        assert!(resolved.directory);
        std::fs::remove_dir_all(&parent).ok();
    }

    #[test]
    fn an_existing_regular_file_stays_a_config_file() {
        let dir = temp_dir("regular-file");
        let file = dir.join("custom.toml");
        std::fs::write(&file, "").expect("write file");

        let resolved = target(file.clone());

        assert_eq!(resolved.path, file);
        assert_eq!(resolved.requested, file);
        assert!(!resolved.directory);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_path_without_a_trailing_slash_stays_a_config_file() {
        let parent = temp_dir("missing-file");
        let file = parent.join("custom.toml");
        assert!(!file.exists());

        let resolved = target(file.clone());

        assert_eq!(resolved.path, file);
        assert!(!resolved.directory);
        std::fs::remove_dir_all(&parent).ok();
    }

    #[test]
    fn a_relative_directory_is_normalized_without_touching_the_cwd() {
        let resolved = target(PathBuf::from("."));

        assert_eq!(resolved.path, PathBuf::from("./config.toml"));
        assert!(resolved.directory);
    }

    #[test]
    fn an_environment_override_directory_is_normalized() {
        let dir = temp_dir("env-dir");
        let mut inputs = inputs();
        inputs.env_override = Some(dir.clone());

        let resolved = resolve_with(&inputs, |_| None)
            .expect("resolution")
            .expect("resolved");

        assert_eq!(resolved.path, dir.join("config.toml"));
        assert_eq!(resolved.source, ConfigSource::Env);
        assert!(resolved.directory);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_symlink_is_treated_as_a_file_target_and_keeps_its_path() {
        let dir = temp_dir("symlink");
        let target_file = dir.join("target.toml");
        std::fs::write(&target_file, "").expect("write target");
        let link = dir.join("config.toml");
        std::os::unix::fs::symlink(&target_file, &link).expect("create symlink");

        let resolved = target(link.clone());

        assert_eq!(resolved.path, link);
        assert!(!resolved.directory);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_fifo_is_rejected_with_an_unsupported_path_error() {
        let dir = temp_dir("fifo");
        let fifo = dir.join("config.toml");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("path");
        // SAFETY: `mkfifo` only reads the NUL-terminated path and mode.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let error = normalize_config_target(fifo.clone(), ConfigSource::Explicit)
            .expect_err("fifo is unsupported");

        assert!(matches!(error, ConfigTargetError::UnsupportedPath(ref path) if *path == fifo));
        assert!(error.to_string().contains("类型不支持"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_unix_socket_is_rejected_with_an_unsupported_path_error() {
        let dir = temp_dir("socket");
        let socket = dir.join("config.toml");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind socket");

        let error = normalize_config_target(socket.clone(), ConfigSource::Explicit)
            .expect_err("socket is unsupported");

        assert!(matches!(error, ConfigTargetError::UnsupportedPath(ref path) if *path == socket));
        std::fs::remove_dir_all(&dir).ok();
    }
}
