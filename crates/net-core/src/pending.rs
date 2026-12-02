//! One-shot pending actions left by `p2p-net config init` (ticket 018/019).
//!
//! A pending action is **not** configuration content. The creator role writes
//! an empty `pending-create` marker; the joining role writes the pasted INVITE
//! to `pending-join.txt` with mode 0600. Both live in the same directory as the
//! configuration, are consumed at most once, and never appear in logs or in
//! `config show`.
//!
//! Ticket 018 exposes the read/delete primitives for the interactive startup
//! flow; ticket 019 owns actually consuming them when `sudo p2p-net` starts.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config_store::{write_secret_file, Owner};
use crate::error::ConfigError;

/// Empty marker written by the creator role.
pub const PENDING_CREATE_FILE: &str = "pending-create";
/// Pending INVITE written by the joining role.
pub const PENDING_JOIN_FILE: &str = "pending-join.txt";
/// Upper bound for a pending file; a real INVITE envelope is a few KiB.
pub const MAX_PENDING_BYTES: u64 = 64 * 1024;

/// Which kind of pending action a file represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingKind {
    /// Creator role: generate an INVITE on next engine start.
    CreateInvite,
    /// Joining role: automatically join with the stored INVITE.
    JoinInvite,
}

/// A pending action read back from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingAction {
    /// Generate an INVITE on the next engine start.
    CreateInvite,
    /// Automatically join with this INVITE.
    JoinInvite(String),
}

/// Both possible pending paths for a configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPaths {
    /// Creator marker path.
    pub create: PathBuf,
    /// Joining INVITE path.
    pub join: PathBuf,
}

/// Pending paths that sit next to `config_path`.
pub fn pending_paths(config_path: &Path) -> PendingPaths {
    let dir = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    PendingPaths {
        create: dir.join(PENDING_CREATE_FILE),
        join: dir.join(PENDING_JOIN_FILE),
    }
}

/// The active pending file, if any.
///
/// The joining INVITE takes precedence over the creator marker; both should not
/// exist at once because `config init` refuses to overwrite a configuration.
/// Symlinks are ignored so a pending file can never be read through one.
pub fn active_pending(config_path: &Path) -> Option<(PendingKind, PathBuf)> {
    let paths = pending_paths(config_path);
    let candidates = [
        (PendingKind::JoinInvite, paths.join),
        (PendingKind::CreateInvite, paths.create),
    ];
    candidates.into_iter().find(|(_, path)| {
        fs::symlink_metadata(path)
            .map(|metadata| metadata.file_type().is_file())
            .unwrap_or(false)
    })
}

/// Read the active pending action without removing it.
///
/// The INVITE content is returned to the caller and must never be logged.
pub fn read_pending(config_path: &Path) -> Result<Option<PendingAction>, ConfigError> {
    let Some((kind, path)) = active_pending(config_path) else {
        return Ok(None);
    };
    match kind {
        PendingKind::CreateInvite => Ok(Some(PendingAction::CreateInvite)),
        PendingKind::JoinInvite => {
            let metadata = fs::metadata(&path)
                .map_err(|error| ConfigError::Io(format!("read {}: {error}", path.display())))?;
            if metadata.len() > MAX_PENDING_BYTES {
                return Err(ConfigError::Parse(format!(
                    "pending join file {} exceeds {} bytes",
                    path.display(),
                    MAX_PENDING_BYTES
                )));
            }
            let bytes = fs::read(&path)
                .map_err(|error| ConfigError::Io(format!("read {}: {error}", path.display())))?;
            if bytes.len() as u64 > MAX_PENDING_BYTES {
                return Err(ConfigError::Parse(format!(
                    "pending join file {} exceeds {} bytes",
                    path.display(),
                    MAX_PENDING_BYTES
                )));
            }
            let text = String::from_utf8(bytes).map_err(|error| {
                ConfigError::Parse(format!(
                    "pending join file {} is not UTF-8: {error}",
                    path.display()
                ))
            })?;
            let invite = text.trim();
            if invite.is_empty() {
                return Err(ConfigError::Parse(format!(
                    "pending join file {} is empty",
                    path.display()
                )));
            }
            Ok(Some(PendingAction::JoinInvite(invite.to_string())))
        }
    }
}

/// Remove every pending file. Missing files are not an error.
pub fn clear_pending(config_path: &Path) -> Result<(), ConfigError> {
    let paths = pending_paths(config_path);
    for path in [paths.create, paths.join] {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(ConfigError::Io(format!(
                    "remove pending file {}: {error}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

/// Read the active pending action and remove it, consuming it exactly once.
pub fn take_pending(config_path: &Path) -> Result<Option<PendingAction>, ConfigError> {
    let action = read_pending(config_path)?;
    if action.is_some() {
        clear_pending(config_path)?;
    }
    Ok(action)
}

/// Write the creator marker and return its path.
pub fn write_pending_create(
    config_path: &Path,
    owner: Option<Owner>,
) -> Result<PathBuf, ConfigError> {
    let path = pending_paths(config_path).create;
    write_secret_file(&path, b"", owner)?;
    Ok(path)
}

/// Write the pending INVITE with mode 0600 and return its path.
pub fn write_pending_join(
    config_path: &Path,
    invite: &str,
    owner: Option<Owner>,
) -> Result<PathBuf, ConfigError> {
    let path = pending_paths(config_path).join;
    write_secret_file(&path, invite.trim().as_bytes(), owner)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn unique_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-pending-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn config_path(dir: &Path) -> PathBuf {
        dir.join("p2p-net").join("config.toml")
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[test]
    fn pending_paths_live_next_to_the_configuration() {
        let dir = unique_dir("paths");
        let paths = pending_paths(&config_path(&dir));
        assert_eq!(paths.create, dir.join("p2p-net").join(PENDING_CREATE_FILE));
        assert_eq!(paths.join, dir.join("p2p-net").join(PENDING_JOIN_FILE));
        assert_eq!(active_pending(&config_path(&dir)), None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn creator_marker_roundtrips_with_0600_and_0700_directory() {
        let dir = unique_dir("create");
        let path = config_path(&dir);

        let marker = write_pending_create(&path, None).expect("write marker");

        assert_eq!(marker, dir.join("p2p-net").join(PENDING_CREATE_FILE));
        assert_eq!(mode(&marker), 0o600);
        assert_eq!(mode(&dir.join("p2p-net")), 0o700);
        assert_eq!(
            active_pending(&path),
            Some((PendingKind::CreateInvite, marker))
        );
        assert_eq!(
            read_pending(&path).expect("read"),
            Some(PendingAction::CreateInvite)
        );

        clear_pending(&path).expect("clear");
        assert_eq!(read_pending(&path).expect("read after clear"), None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joining_invite_roundtrips_and_is_trimmed() {
        let dir = unique_dir("join");
        let path = config_path(&dir);

        let pending = write_pending_join(&path, "  p2pnet1:abc  \n", None).expect("write join");

        assert_eq!(mode(&pending), 0o600);
        assert_eq!(
            read_pending(&path).expect("read"),
            Some(PendingAction::JoinInvite("p2pnet1:abc".to_string()))
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn take_pending_consumes_exactly_once() {
        let dir = unique_dir("take");
        let path = config_path(&dir);
        write_pending_join(&path, "p2pnet1:abc", None).expect("write join");

        assert_eq!(
            take_pending(&path).expect("take"),
            Some(PendingAction::JoinInvite("p2pnet1:abc".to_string()))
        );
        assert_eq!(take_pending(&path).expect("take again"), None);
        assert_eq!(read_pending(&path).expect("read"), None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joining_file_takes_precedence_over_the_creator_marker() {
        let dir = unique_dir("precedence");
        let path = config_path(&dir);
        write_pending_create(&path, None).expect("write marker");
        write_pending_join(&path, "p2pnet1:abc", None).expect("write join");

        assert_eq!(
            read_pending(&path).expect("read"),
            Some(PendingAction::JoinInvite("p2pnet1:abc".to_string()))
        );
        clear_pending(&path).expect("clear");
        assert_eq!(active_pending(&path), None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clear_pending_tolerates_missing_files() {
        let dir = unique_dir("clear-missing");
        assert_eq!(clear_pending(&config_path(&dir)), Ok(()));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn symlinked_pending_file_is_ignored_and_not_read() {
        let dir = unique_dir("symlink");
        let path = config_path(&dir);
        let target = dir.join("secret.txt");
        fs::write(&target, "p2pnet1:secret").expect("write target");
        std::os::unix::fs::symlink(&target, dir.join(PENDING_JOIN_FILE)).expect("create symlink");

        assert_eq!(active_pending(&path), None);
        assert_eq!(read_pending(&path).expect("read"), None);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn oversized_pending_file_is_rejected() {
        let dir = unique_dir("oversized");
        let path = config_path(&dir);
        let pending = write_pending_join(&path, "small", None).expect("write");
        fs::write(&pending, vec![b'a'; MAX_PENDING_BYTES as usize + 1]).expect("oversize");

        let error = read_pending(&path).expect_err("oversized file rejected");
        assert!(matches!(error, ConfigError::Parse(_)), "{error:?}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn empty_joining_invite_is_rejected() {
        let dir = unique_dir("empty");
        let path = config_path(&dir);
        write_pending_join(&path, "   \n", None).expect("write empty");

        let error = read_pending(&path).expect_err("empty join rejected");
        assert!(matches!(error, ConfigError::Parse(_)), "{error:?}");
        fs::remove_dir_all(&dir).ok();
    }
}
