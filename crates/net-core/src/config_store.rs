//! Atomic, permission-tight configuration and secret-file writes (ticket 018).
//!
//! Configuration files must be written with mode 0600 through a same-directory
//! temporary file followed by `rename`, so a crash never leaves a half-written
//! file. A newly created `p2p-net` directory is 0700; an existing parent
//! directory (for example a shared `/tmp`) is never chmod'd.
//!
//! When a root process writes a caller's file after `sudo`, the caller's
//! `(uid, gid)` is applied to the temporary file before the rename and to any
//! directory this process creates, so the caller keeps ownership.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::{
    load_config, read_config_file, render_config, render_config_file, NetworkConfig, PeerConfig,
    PeerSection, VirtualIp,
};
use crate::error::ConfigError;

/// File mode for configuration and secret files.
pub const SECRET_FILE_MODE: u32 = 0o600;
/// Directory mode for a newly created `p2p-net` directory.
pub const CONFIG_DIR_MODE: u32 = 0o700;

/// Ownership of a file or directory, applied when a root process writes on
/// behalf of a `sudo` caller (SPEC §8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    /// Caller user id.
    pub uid: u32,
    /// Caller group id.
    pub gid: u32,
}

/// Write `config` to `path` atomically, then re-read and compare it.
///
/// The rendered TOML is written with mode 0600 to a temporary file in the same
/// directory, verified *before* the rename, and then renamed into place. A
/// symlink at `path` is rejected instead of followed. Verifying the temporary
/// file means a serializer bug can never replace a good config with one the
/// engine would reject unknown.
pub fn write_config_atomic(
    path: &Path,
    config: &NetworkConfig,
    owner: Option<Owner>,
) -> Result<(), ConfigError> {
    config.validate()?;
    let text = render_config(config)?;
    write_network_config_verified(
        path,
        &text,
        config,
        owner,
        WriteMode::Replace,
        load_config,
        "generated config",
    )
}

/// Write a brand-new configuration without ever replacing an existing entry.
///
/// `config init` uses this: the temporary file is created with `O_EXCL` and
/// linked into place (`link(2)` fails with `EEXIST` if anything exists), so a
/// concurrent `config init` or an engine write-back cannot be silently
/// overwritten after the last "does it exist?" check. The file is still
/// validated through a same-directory temporary file before the link.
pub fn write_config_atomic_new(
    path: &Path,
    config: &NetworkConfig,
    owner: Option<Owner>,
) -> Result<(), ConfigError> {
    config.validate()?;
    let text = render_config(config)?;
    write_network_config_verified(
        path,
        &text,
        config,
        owner,
        WriteMode::CreateNew,
        load_config,
        "generated config",
    )
}

pub fn create_local_network(path: &Path, config: &NetworkConfig) -> Result<(), ConfigError> {
    write_local_network(path, config, true)
}

pub fn join_local_network(path: &Path, config: &NetworkConfig) -> Result<(), ConfigError> {
    write_local_network(path, config, false)
}

fn write_local_network(
    path: &Path,
    config: &NetworkConfig,
    created_here: bool,
) -> Result<(), ConfigError> {
    let mut file = crate::config::ConfigFile::from(config.clone());
    file.local.created_here = Some(created_here);
    write_local_file(path, file, WriteMode::CreateNew)
}

pub fn update_local_settings(path: &Path, name: &str, note: &str) -> Result<(), ConfigError> {
    let mut file = read_config_file(path)?;
    if file.network.name != name && file.local.created_here != Some(true) {
        return Err(ConfigError::Io("只有本机创建的网络可改名".into()));
    }
    file.network.name = name.to_owned();
    file.local.personal_note = note.to_owned();
    write_local_file(path, file, WriteMode::Replace)
}

fn write_local_file(
    path: &Path,
    file: crate::config::ConfigFile,
    mode: WriteMode,
) -> Result<(), ConfigError> {
    let text = render_config_file(&file)?;
    let expected = file.into_network_config()?;
    write_network_config_verified(
        path,
        &text,
        &expected,
        None,
        mode,
        read_file_network,
        "local settings",
    )
}

/// Replace only `[[peers]]` in an existing configuration file.
///
/// The actor registers peers at runtime; rewriting the whole runtime
/// [`NetworkConfig`] would (a) drop the handwritten `[log]` section and (b)
/// persist `--virtual-ip/--tun-name/--mtu` overrides (SPEC §8.2). This reads
/// the current TOML, keeps `[network]`/`[tun]`/`[log]` and the file's network
/// values, swaps the peer table, validates the result and writes it
/// atomically. A missing or invalid file is reported without writing anything.
pub fn write_peers_atomic(
    path: &Path,
    peers: &[PeerConfig],
    owner: Option<Owner>,
) -> Result<(), ConfigError> {
    let mut file = read_config_file(path)?;
    file.peers = peers
        .iter()
        .map(|peer| PeerSection {
            ip: peer.virtual_ip,
            label: peer.label.clone(),
        })
        .collect();
    // Validate against the file's own network values, not the runtime
    // overrides, so an override cannot make an invalid peer set look valid.
    let expected = file.clone().into_network_config()?;
    let text = render_config_file(&file)?;
    write_network_config_verified(
        path,
        &text,
        &expected,
        owner,
        WriteMode::Replace,
        read_file_network,
        "peer write-back",
    )
}

/// Replace only `[network].virtual_ip` in an existing configuration file.
///
/// `config set-address` uses this so a handwritten `[log]` section and the
/// file's other network values survive the correction. The new address is
/// validated against the peer table before anything is written.
pub fn write_virtual_ip_atomic(
    path: &Path,
    virtual_ip: VirtualIp,
    owner: Option<Owner>,
) -> Result<(), ConfigError> {
    let mut file = read_config_file(path)?;
    file.network.virtual_ip = virtual_ip;
    let expected = file.clone().into_network_config()?;
    let text = render_config_file(&file)?;
    write_network_config_verified(
        path,
        &text,
        &expected,
        owner,
        WriteMode::Replace,
        read_file_network,
        "address write-back",
    )
}

/// Write arbitrary secret bytes (a config or a secret file) atomically.
///
/// The target file is 0600; a missing parent directory is created with mode
/// 0700 and, when `owner` is set, chowned to the caller. An existing parent is
/// left untouched.
pub fn write_secret_file(
    path: &Path,
    contents: &[u8],
    owner: Option<Owner>,
) -> Result<(), ConfigError> {
    write_secret_file_inner(path, contents, owner, WriteMode::Replace, None)
}

pub(crate) fn create_secret_file(path: &Path, contents: &[u8]) -> Result<(), ConfigError> {
    write_secret_file_inner(path, contents, None, WriteMode::CreateNew, None)
}

/// Reader used by [`write_network_config_verified`] to validate a file.
type ConfigReader = fn(&Path) -> Result<NetworkConfig, ConfigError>;

/// Read a raw config file and validate it as a runtime configuration.
fn read_file_network(path: &Path) -> Result<NetworkConfig, ConfigError> {
    read_config_file(path)?.into_network_config()
}

/// Write one generated config file, verify the temporary file, then re-read
/// the renamed file and compare it with `expected`.
///
/// The shared helper keeps the write→verify→rename→read-back sequence in one
/// place. The read-back after the rename is defense in depth: if it fails the
/// caller must treat the write as failed and reconcile memory from disk, since
/// the rename may already have replaced the file.
fn write_network_config_verified(
    path: &Path,
    text: &str,
    expected: &NetworkConfig,
    owner: Option<Owner>,
    mode: WriteMode,
    read: ConfigReader,
    label: &str,
) -> Result<(), ConfigError> {
    let verify_expected = expected.clone();
    let verify = move |temp: &Path| -> Result<(), ConfigError> {
        if read(temp)? != verify_expected {
            return Err(ConfigError::Io(format!(
                "{label} did not roundtrip through TOML"
            )));
        }
        Ok(())
    };
    write_secret_file_inner(path, text.as_bytes(), owner, mode, Some(&verify))?;
    if readback_failure_injected() {
        return Err(ConfigError::Io(format!("{label} read-back failed")));
    }
    if read(path)? != *expected {
        return Err(ConfigError::Io(format!(
            "{label} did not roundtrip through TOML"
        )));
    }
    Ok(())
}

/// Whether the final rename/link may replace an existing target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteMode {
    /// Replace the target atomically (`rename`).
    Replace,
    /// Create the target only if absent (`link`, which is atomic).
    CreateNew,
}

// Tracks a read-back failure injected by a test (see `inject_readback_failure`).
#[cfg(test)]
thread_local! {
    static READBACK_FAILURES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Make the next atomic write report a post-rename read-back failure.
///
/// Tests use this to exercise the "rename succeeded, read-back failed" state
/// without a real I/O fault.
#[cfg(test)]
pub(crate) fn inject_readback_failure() {
    READBACK_FAILURES.with(|failures| failures.set(failures.get().saturating_add(1)));
}

/// Whether a test-injected post-rename read-back failure is pending.
///
/// Shared with the reservation store so both atomic writers exercise the same
/// "rename succeeded, verification failed" state.
pub(crate) fn readback_failure_injected() -> bool {
    #[cfg(test)]
    {
        READBACK_FAILURES.with(|failures| {
            let remaining = failures.get();
            if remaining == 0 {
                false
            } else {
                failures.set(remaining - 1);
                true
            }
        })
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Validates the temporary file before it is linked or renamed into place.
type TempVerifier<'a> = &'a dyn Fn(&Path) -> Result<(), ConfigError>;

fn write_secret_file_inner(
    path: &Path,
    contents: &[u8],
    owner: Option<Owner>,
    mode: WriteMode,
    verify: Option<TempVerifier<'_>>,
) -> Result<(), ConfigError> {
    ensure_parent_dir(path, owner)?;
    let temp = write_temp_file(path, contents, owner)?;
    if let Some(verify) = verify {
        if let Err(error) = verify(&temp) {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
    }
    match mode {
        WriteMode::Replace => match fs::rename(&temp, path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temp);
                Err(ConfigError::Io(format!(
                    "rename {} to {} failed: {error}",
                    temp.display(),
                    path.display()
                )))
            }
        },
        WriteMode::CreateNew => match fs::hard_link(&temp, path) {
            Ok(()) => {
                let _ = fs::remove_file(&temp);
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&temp);
                Err(ConfigError::Io(format!(
                    "refusing to overwrite existing {}",
                    path.display()
                )))
            }
            Err(error) => {
                let _ = fs::remove_file(&temp);
                Err(ConfigError::Io(format!(
                    "link {} to {} failed: {error}",
                    temp.display(),
                    path.display()
                )))
            }
        },
    }
}

fn ensure_parent_dir(path: &Path, owner: Option<Owner>) -> Result<(), ConfigError> {
    let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(());
    };
    if parent.exists() {
        return Ok(());
    }
    // Record every directory that does not exist yet, so a root `sudo` write
    // can hand all of them to the caller. Only the immediate `p2p-net`
    // directory gets mode 0700; existing ancestors are never chmod'd.
    let mut created = Vec::new();
    let mut current = Some(parent);
    while let Some(dir) = current {
        if dir.as_os_str().is_empty() || dir.exists() {
            break;
        }
        created.push(dir.to_path_buf());
        current = dir.parent();
    }
    fs::create_dir_all(parent).map_err(|error| {
        ConfigError::Io(format!(
            "create config directory {}: {error}",
            parent.display()
        ))
    })?;
    set_dir_mode(parent).map_err(|error| {
        ConfigError::Io(format!(
            "set mode {:o} on {}: {error}",
            CONFIG_DIR_MODE,
            parent.display()
        ))
    })?;
    if let Some(owner) = owner {
        for dir in &created {
            apply_owner_to_path(dir, owner)?;
        }
    }
    Ok(())
}

fn write_temp_file(
    path: &Path,
    contents: &[u8],
    owner: Option<Owner>,
) -> Result<PathBuf, ConfigError> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() {
            return Err(ConfigError::UnsafePath(format!(
                "refusing to overwrite symlink {}",
                path.display()
            )));
        }
    }

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| ConfigError::Io(format!("invalid file path {}", path.display())))?;

    let mut sequence = 0u32;
    loop {
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(file_name);
        temp_name.push(format!(".tmp.{}.{}", std::process::id(), sequence));
        let temp = parent.join(temp_name);
        match create_temp_file(&temp) {
            Ok(mut file) => {
                let result: std::io::Result<()> = (|| {
                    set_file_mode(&temp)?;
                    if let Some(owner) = owner {
                        apply_owner_to_file(&file, owner)?;
                    }
                    file.write_all(contents)?;
                    file.sync_all()?;
                    Ok(())
                })();
                if let Err(error) = result {
                    let _ = fs::remove_file(&temp);
                    return Err(ConfigError::Io(format!(
                        "write {}: {error}",
                        temp.display()
                    )));
                }
                return Ok(temp);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                sequence = sequence.saturating_add(1);
                if sequence > 64 {
                    return Err(ConfigError::Io(format!(
                        "could not create a temporary file next to {}",
                        path.display()
                    )));
                }
            }
            Err(error) => {
                return Err(ConfigError::Io(format!(
                    "create temporary file next to {}: {error}",
                    path.display()
                )));
            }
        }
    }
}

/// Create the temporary file, applying mode 0600 at creation on Unix.
///
/// Windows has no Unix mode bits; ACL hardening is a later ticket (SPEC
/// §18.6.3), so the file is created with the platform default there.
fn create_temp_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(SECRET_FILE_MODE);
    }
    options.open(path)
}

/// Apply the file mode used by every secret/config file.
#[cfg(unix)]
fn set_file_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(SECRET_FILE_MODE))
}

/// Windows has no Unix mode bits; ACL hardening is a later ticket (SPEC
/// §18.6.3). Keeping this a no-op preserves the cross-platform call shape.
#[cfg(windows)]
fn set_file_mode(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Apply mode 0700 to a newly created configuration directory.
#[cfg(unix)]
fn set_dir_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(CONFIG_DIR_MODE))
}

/// Windows has no Unix mode bits; ACL hardening is a later ticket (SPEC
/// §18.6.3). Keeping this a no-op preserves the cross-platform call shape.
#[cfg(windows)]
fn set_dir_mode(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Apply the `sudo` caller's `(uid, gid)` to the temporary file before rename.
#[cfg(unix)]
fn apply_owner_to_file(file: &fs::File, owner: Owner) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `fchown` only reads the file descriptor and scalar ids; it has no
    // other preconditions and does not access Rust memory.
    let rc = unsafe { libc::fchown(file.as_raw_fd(), owner.uid, owner.gid) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Windows ownership is an ACL concern, not `uid`/`gid`; hardening is a later
/// ticket (SPEC §18.6.3). The embedded Windows writer passes `None`, so this
/// branch is only a compile-time shape, never a silent claim that a Unix
/// ownership change happened.
#[cfg(windows)]
fn apply_owner_to_file(_file: &fs::File, _owner: Owner) -> std::io::Result<()> {
    Ok(())
}

/// Hand a directory created on behalf of a `sudo` caller to that caller.
#[cfg(unix)]
fn apply_owner_to_path(path: &Path, owner: Owner) -> Result<(), ConfigError> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|error| {
        ConfigError::Io(format!(
            "path {} contains a NUL byte: {error}",
            path.display()
        ))
    })?;
    // SAFETY: `chown` reads a NUL-terminated path and scalar ids only.
    let rc = unsafe { libc::chown(c_path.as_ptr(), owner.uid, owner.gid) };
    if rc == 0 {
        Ok(())
    } else {
        Err(ConfigError::Io(format!(
            "chown {} to {}:{} failed: {}",
            path.display(),
            owner.uid,
            owner.gid,
            std::io::Error::last_os_error()
        )))
    }
}

/// Windows ownership is an ACL concern (SPEC §18.6.3); see
/// [`apply_owner_to_file`].
#[cfg(windows)]
fn apply_owner_to_path(_path: &Path, _owner: Owner) -> Result<(), ConfigError> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::config::PeerConfig;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn unique_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-store-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    fn config() -> NetworkConfig {
        NetworkConfig {
            name: "p2p".to_string(),
            virtual_ip: "10.77.0.1".parse().unwrap(),
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2pnet0".to_string(),
            peers: vec![PeerConfig {
                virtual_ip: "10.77.0.2".parse().unwrap(),
                label: None,
            }],
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn writes_config_with_0600_in_new_0700_directory_and_roundtrips() {
        let base = unique_dir("config");
        let path = base.join("p2p-net").join("config.toml");

        write_config_atomic(&path, &config(), None).expect("write config");

        assert_eq!(mode(&path), SECRET_FILE_MODE);
        assert_eq!(mode(&base.join("p2p-net")), CONFIG_DIR_MODE);
        assert_eq!(load_config(&path).expect("reload"), config());
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn write_peers_atomic_preserves_the_log_section_and_file_network_values() {
        let base = unique_dir("peers-preserve");
        let path = base.join("config.toml");
        // The runtime may have `--virtual-ip/--tun-name/--mtu` overrides; the
        // file keeps the handwritten values and the `[log]` section.
        std::fs::write(
            &path,
            r#"
[network]
name = "handwritten"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1000

[tun]
name = "handtun0"

[[peers]]
ip = "10.77.0.2"
label = "desktop"

[log]
level = "debug"
"#,
        )
        .expect("seed config");

        let peers = vec![
            PeerConfig {
                virtual_ip: "10.77.0.2".parse().unwrap(),
                label: Some("desktop".to_string()),
            },
            PeerConfig {
                virtual_ip: "10.77.0.3".parse().unwrap(),
                label: None,
            },
        ];
        write_peers_atomic(&path, &peers, None).expect("replace peers");

        let file = crate::config::read_config_file(&path).expect("reload raw config");
        assert_eq!(file.network.virtual_ip, "10.77.0.1".parse().unwrap());
        assert_eq!(file.network.mtu, 1000);
        assert_eq!(file.tun.name, "handtun0");
        assert_eq!(
            file.log.as_ref().map(|log| log.level.as_str()),
            Some("debug"),
            "the [log] section must survive a runtime peer write-back"
        );
        assert_eq!(file.peers.len(), 2);
        assert_eq!(file.peers[1].ip, "10.77.0.3".parse().unwrap());
        assert_eq!(mode(&path), SECRET_FILE_MODE);
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn write_peers_atomic_rejects_peers_the_file_network_would_reject() {
        let base = unique_dir("peers-invalid");
        let path = base.join("config.toml");
        std::fs::write(
            &path,
            r#"
[network]
name = "handwritten"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[log]
level = "info"
"#,
        )
        .expect("seed config");
        let before = std::fs::read(&path).expect("read seed");
        let peers = vec![PeerConfig {
            virtual_ip: "10.77.0.1".parse().unwrap(),
            label: None,
        }];

        let error = write_peers_atomic(&path, &peers, None).expect_err("self peer is invalid");

        assert!(matches!(error, ConfigError::PeerIsSelf(_)), "{error:?}");
        assert_eq!(std::fs::read(&path).expect("read after failure"), before);
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn existing_parent_directory_keeps_its_mode() {
        let base = unique_dir("existing-parent");
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).expect("base mode");
        let path = base.join("config.toml");

        write_secret_file(&path, b"contents", None).expect("write");

        assert_eq!(mode(&base), 0o755, "shared parent must not be chmod'd");
        assert_eq!(mode(&path), SECRET_FILE_MODE);
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn rejects_a_symlink_target_without_touching_its_destination() {
        let base = unique_dir("symlink");
        let target = base.join("victim.txt");
        fs::write(&target, b"original").expect("write target");
        let link = base.join("config.toml");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        let error = write_secret_file(&link, b"replacement", None).expect_err("symlink rejected");

        assert!(matches!(error, ConfigError::UnsafePath(_)), "{error:?}");
        assert_eq!(fs::read(&target).expect("read target"), b"original");
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn removes_the_temporary_file_when_rename_fails() {
        let base = unique_dir("rename-fail");
        // A directory at the target path makes `rename(file, dir)` fail after
        // the temporary file was created.
        let path = base.join("config.toml");
        fs::create_dir(&path).expect("target directory");

        write_secret_file(&path, b"contents", None).expect_err("rename onto a directory fails");

        assert_eq!(
            entries(&base),
            vec!["config.toml".to_string()],
            "no temporary file may be left behind"
        );
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn invalid_config_is_rejected_before_any_file_is_replaced() {
        let base = unique_dir("invalid-config");
        let path = base.join("config.toml");
        let mut invalid = config();
        invalid.virtual_ip = "10.77.0.2".parse().unwrap();
        invalid.peers = vec![PeerConfig {
            virtual_ip: "10.77.0.2".parse().unwrap(),
            label: None,
        }];

        let error = write_config_atomic(&path, &invalid, None).expect_err("invalid config");
        assert!(matches!(error, ConfigError::PeerIsSelf(_)), "{error:?}");
        assert!(!path.exists(), "nothing may be written");
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn applies_owner_to_file_and_new_directory() {
        let base = unique_dir("owner");
        let path = base.join("p2p-net").join("config.toml");
        let owner = Owner {
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        };

        write_config_atomic(&path, &config(), Some(owner)).expect("write with owner");

        let file = fs::metadata(&path).expect("file metadata");
        assert_eq!((file.uid(), file.gid()), (owner.uid, owner.gid));
        let dir = fs::metadata(base.join("p2p-net")).expect("dir metadata");
        assert_eq!((dir.uid(), dir.gid()), (owner.uid, owner.gid));
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn missing_ancestors_are_created_and_owned_by_the_caller() {
        let base = unique_dir("ancestors");
        let path = base
            .join("home")
            .join(".config")
            .join("p2p-net")
            .join("config.toml");
        let owner = Owner {
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        };

        write_config_atomic(&path, &config(), Some(owner)).expect("write with owner");

        let p2p_net = base.join("home").join(".config").join("p2p-net");
        assert_eq!(mode(&p2p_net), CONFIG_DIR_MODE);
        for dir in [base.join("home"), base.join("home").join(".config")] {
            let metadata = fs::metadata(&dir).expect("ancestor metadata");
            assert_eq!(
                (metadata.uid(), metadata.gid()),
                (owner.uid, owner.gid),
                "{} must belong to the caller",
                dir.display()
            );
        }
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn write_config_atomic_new_refuses_to_replace_an_existing_config() {
        let base = unique_dir("create-new-existing");
        let path = base.join("config.toml");
        let existing = config();
        write_config_atomic(&path, &existing, None).expect("seed config");
        let before = std::fs::read(&path).expect("read seed");

        let mut replacement = config();
        replacement.name = "replacement".to_string();
        let error =
            write_config_atomic_new(&path, &replacement, None).expect_err("must not overwrite");

        assert!(matches!(error, ConfigError::Io(_)), "{error:?}");
        assert_eq!(std::fs::read(&path).expect("read after"), before);
        assert_eq!(load_config(&path).expect("reload"), existing);
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn concurrent_new_config_writes_create_exactly_one_valid_config() {
        use std::sync::{Arc, Barrier};

        let base = unique_dir("create-new-concurrent");
        let path = base.join("config.toml");
        let barrier = Arc::new(Barrier::new(2));

        let mut left = config();
        left.name = "left".to_string();
        let mut right = config();
        right.name = "right".to_string();

        let run = |config: NetworkConfig| {
            let path = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                write_config_atomic_new(&path, &config, None)
            })
        };
        let left = run(left);
        let right = run(right);
        let left = left.join().expect("left thread");
        let right = right.join().expect("right thread");

        assert!(
            left.is_ok() ^ right.is_ok(),
            "exactly one concurrent config init may win: left={left:?} right={right:?}"
        );
        let saved = load_config(&path).expect("exactly one valid config");
        assert!(
            saved.name == "left" || saved.name == "right",
            "the winner must be written intact: {saved:?}"
        );
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn readback_failure_is_reported_as_a_persistence_failure_on_new_disk_content() {
        let base = unique_dir("readback-fail");
        let path = base.join("config.toml");
        let peers = vec![PeerConfig {
            virtual_ip: "10.77.0.2".parse().unwrap(),
            label: None,
        }];
        // Seed a config whose peer table is empty.
        let mut seed = config();
        seed.peers.clear();
        write_config_atomic(&path, &seed, None).expect("seed config");

        inject_readback_failure();
        let error = write_peers_atomic(&path, &peers, None).expect_err("injected read-back fails");

        assert!(matches!(error, ConfigError::Io(_)), "{error:?}");
        // The rename already happened, so disk has the new content. The actor
        // must reconcile its memory from disk rather than keep the old config.
        let on_disk = load_config(&path).expect("disk stays readable");
        assert_eq!(on_disk.peers.len(), 1);
        assert_eq!(on_disk.peers[0].virtual_ip, "10.77.0.2".parse().unwrap());
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn virtual_ip_readback_failure_is_reported_as_a_persistence_failure() {
        let base = unique_dir("vip-readback-fail");
        let path = base.join("config.toml");
        write_config_atomic(&path, &config(), None).expect("seed config");
        let new_ip: VirtualIp = "10.77.0.9".parse().unwrap();

        inject_readback_failure();
        let error =
            write_virtual_ip_atomic(&path, new_ip, None).expect_err("injected read-back fails");

        assert!(matches!(error, ConfigError::Io(_)), "{error:?}");
        // The rename already happened; the caller must treat this as a failed
        // write while the disk (not the old in-memory value) is authoritative.
        assert_eq!(
            load_config(&path).expect("disk stays readable").virtual_ip,
            new_ip
        );
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn write_config_atomic_new_roundtrips_and_sets_permissions() {
        let base = unique_dir("create-new-ok");
        let path = base.join("p2p-net").join("config.toml");

        write_config_atomic_new(&path, &config(), None).expect("write new config");

        assert_eq!(mode(&path), SECRET_FILE_MODE);
        assert_eq!(mode(&base.join("p2p-net")), CONFIG_DIR_MODE);
        assert_eq!(load_config(&path).expect("reload"), config());
        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn chown_failure_is_reported_and_the_temporary_file_is_cleaned_up() {
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("SKIP chown_failure_is_reported_and_the_temporary_file_is_cleaned_up: running as root");
            return;
        }
        let base = unique_dir("chown-fail");
        let path = base.join("config.toml");
        // A non-root process cannot chown to uid 0.
        let owner = Owner { uid: 0, gid: 0 };

        let error = write_secret_file(&path, b"contents", Some(owner)).expect_err("chown fails");

        assert!(matches!(error, ConfigError::Io(_)), "{error:?}");
        assert!(!path.exists());
        assert_eq!(entries(&base), Vec::<String>::new(), "temp file cleaned up");
        fs::remove_dir_all(&base).ok();
    }
}
