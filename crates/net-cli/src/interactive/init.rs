//! Config loading and atomic persistence for the interactive CLI.
//!
//! Path resolution lives in `net_core::config_path` and role selection lives in
//! `crate::config_cmd` (ticket 018). This module keeps only the operations the
//! interactive startup needs and delegates every disk write to
//! `net_core::config_store`, so there is exactly one atomic write path.

use std::path::Path;

use net_core::config::{load_config, NetworkConfig};
use net_core::config_store::{write_config_atomic_new, Owner};

/// Load and validate a configuration, rendering the error in Chinese.
pub(crate) fn load_valid_config(path: &Path) -> Result<NetworkConfig, String> {
    let config = load_config(path).map_err(|error| format!("配置错误: {error}"))?;
    config
        .validate()
        .map_err(|error| format!("配置错误: {error}"))?;
    Ok(config)
}

/// Render and create a generated config through the shared atomic writer
/// (same-directory temporary file, validated before an atomic no-replace
/// link, mode 0600, optional owner). A config created concurrently by another
/// `config init` or an engine write-back is never overwritten.
pub(crate) fn persist_config(
    path: &Path,
    config: &NetworkConfig,
    owner: Option<Owner>,
) -> Result<(), String> {
    write_config_atomic_new(path, config, owner)
        .map_err(|error| format!("写入配置 {} 失败: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::PeerConfig;
    use net_core::config_init::config_for_creator;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn file_mode(path: &Path) -> u32 {
        fs::metadata(path)
            .expect("path metadata")
            .permissions()
            .mode()
            & 0o777
    }

    /// A unique temporary directory removed on drop. Tests never touch `/etc`.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQUENCE: AtomicU32 = AtomicU32::new(0);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "p2p-net-018-{tag}-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn self_peer_config() -> NetworkConfig {
        let mut config = config_for_creator();
        config.peers = vec![PeerConfig {
            virtual_ip: config.virtual_ip,
            label: None,
        }];
        config
    }

    #[test]
    fn persist_config_writes_0600_file_in_0700_directory_and_roundtrips() {
        let dir = TempDir::new("perms");
        let parent = dir.0.join("p2p-net");
        let path = parent.join("config.toml");
        let config = config_for_creator();

        persist_config(&path, &config, None).expect("persist generated config");

        assert_eq!(file_mode(&path), 0o600, "config file must be 0600");
        assert_eq!(file_mode(&parent), 0o700, "config dir must be 0700");
        assert_eq!(
            load_config(&path).expect("reload generated config"),
            config,
            "saved config must roundtrip"
        );
    }

    #[test]
    fn persist_config_leaves_an_existing_parent_alone() {
        let dir = TempDir::new("existing");
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).expect("base mode");
        let path = dir.0.join("config.toml");

        persist_config(&path, &config_for_creator(), None).expect("write config");

        assert_eq!(file_mode(&path), 0o600, "a new file is created with 0600");
        assert_eq!(
            file_mode(&dir.0),
            0o755,
            "an existing shared parent (e.g. /tmp) must not be chmod'd"
        );
    }

    #[test]
    fn persist_config_reports_the_specific_field_when_the_config_is_invalid() {
        let dir = TempDir::new("invalid");
        let path = dir.0.join("config.toml");

        let err = persist_config(&path, &self_peer_config(), None).unwrap_err();
        assert!(
            err.contains("local virtual IP") && err.contains("10.77.0.1"),
            "error must name the failing rule: {err}"
        );
        assert!(!path.exists(), "invalid config must not be written");
    }
}
