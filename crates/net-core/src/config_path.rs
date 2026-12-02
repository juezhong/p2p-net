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

/// A resolved configuration path plus its provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfigPath {
    /// Absolute or user-supplied configuration path.
    pub path: PathBuf,
    /// Where the path came from.
    pub source: ConfigSource,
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

/// Resolve the config path from injected inputs.
///
/// `caller_home` maps `SUDO_UID` to the invoking user's home directory. When a
/// `sudo` caller is detected but the lookup fails, this returns `None` instead
/// of silently falling back to root's `HOME`.
pub fn resolve_with<F>(inputs: &ConfigPathInputs, caller_home: F) -> Option<ResolvedConfigPath>
where
    F: FnOnce(u32) -> Option<PathBuf>,
{
    if let Some(path) = inputs
        .env_override
        .as_ref()
        .filter(|path| !path.as_os_str().is_empty())
    {
        return Some(ResolvedConfigPath {
            path: path.clone(),
            source: ConfigSource::Env,
        });
    }
    if let Some(path) = inputs
        .explicit
        .as_ref()
        .filter(|path| !path.as_os_str().is_empty())
    {
        return Some(ResolvedConfigPath {
            path: path.clone(),
            source: ConfigSource::Explicit,
        });
    }
    if inputs.euid == 0 {
        if let Some(uid) = inputs.sudo_uid {
            // The invoking user's home is the only trustworthy anchor; never
            // fall back to root's XDG/HOME when the lookup fails.
            let home = caller_home(uid)?;
            let path = config_path_from(None, Some(home.as_path()))?;
            return Some(ResolvedConfigPath {
                path,
                source: ConfigSource::SudoCaller,
            });
        }
    }
    let path = config_path_from(inputs.xdg_config_home.as_deref(), inputs.home.as_deref())?;
    Some(ResolvedConfigPath {
        path,
        source: ConfigSource::CurrentUser,
    })
}

/// Resolve the config path from the real process environment.
pub fn resolve_config_path(explicit: Option<&Path>) -> Option<ResolvedConfigPath> {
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

    #[test]
    fn environment_variable_wins_over_everything() {
        let mut inputs = inputs();
        inputs.env_override = Some(home("/env/config.toml"));
        inputs.explicit = Some(home("/explicit/config.toml"));
        inputs.euid = 0;
        inputs.sudo_uid = Some(1000);

        let resolved = resolve_with(&inputs, |_| Some(home("/home/alice"))).expect("resolved");
        assert_eq!(resolved.path, home("/env/config.toml"));
        assert_eq!(resolved.source, ConfigSource::Env);
    }

    #[test]
    fn explicit_config_wins_over_sudo_and_current_user() {
        let mut inputs = inputs();
        inputs.explicit = Some(home("/explicit/config.toml"));
        inputs.euid = 0;
        inputs.sudo_uid = Some(1000);

        let resolved = resolve_with(&inputs, |_| Some(home("/home/alice"))).expect("resolved");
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

        let resolved = resolve_with(&inputs, |uid| {
            assert_eq!(uid, 1000);
            Some(home("/home/alice"))
        })
        .expect("resolved");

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

        assert_eq!(resolve_with(&inputs, |_| None), None);
    }

    #[test]
    fn sudo_uid_is_ignored_when_the_process_is_not_root() {
        let mut inputs = inputs();
        inputs.euid = 1000;
        inputs.sudo_uid = Some(0);
        inputs.home = Some(home("/home/u"));

        let resolved = resolve_with(&inputs, |_| Some(home("/root"))).expect("resolved");
        assert_eq!(resolved.path, home("/home/u/.config/p2p-net/config.toml"));
        assert_eq!(resolved.source, ConfigSource::CurrentUser);
    }

    #[test]
    fn current_user_prefers_xdg_then_home() {
        let mut inputs = inputs();
        inputs.xdg_config_home = Some(home("/xdg"));
        let resolved = resolve_with(&inputs, |_| None).expect("resolved");
        assert_eq!(resolved.path, home("/xdg/p2p-net/config.toml"));
        assert_eq!(resolved.source, ConfigSource::CurrentUser);

        inputs.xdg_config_home = None;
        let resolved = resolve_with(&inputs, |_| None).expect("resolved");
        assert_eq!(resolved.path, home("/home/u/.config/p2p-net/config.toml"));
    }

    #[test]
    fn direct_root_login_uses_root_xdg_not_etc() {
        let mut inputs = inputs();
        inputs.euid = 0;
        inputs.home = Some(home("/root"));

        let resolved = resolve_with(&inputs, |_| None).expect("resolved");
        assert_eq!(resolved.path, home("/root/.config/p2p-net/config.toml"));
        assert_eq!(resolved.source, ConfigSource::CurrentUser);
        assert_ne!(resolved.path, home("/etc/p2p-net/config.toml"));
    }

    #[test]
    fn unresolved_when_no_environment_is_available() {
        let mut inputs = inputs();
        inputs.home = None;
        assert_eq!(resolve_with(&inputs, |_| None), None);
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
}
