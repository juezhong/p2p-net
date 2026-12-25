//! GUI-facing network identity service (ticket 14 / SPEC §18.14.1).
//!
//! This is the Tauri-independent boundary between the Windows GUI and the
//! `net-core` network-identity config layer. It reuses `NetworkStore` for all
//! persistence and adds exactly what the UI needs on top: a serializable
//! summary (network id, editable name, creator id and creator device name),
//! display-name validation with stable UI error codes, and a fail-closed
//! "upgrade required" error when a record was written by a newer version.
//!
//! The identity store lives under `<data>/networks/` and never touches the
//! legacy `config.toml`/`reservations.toml` files.

use std::path::{Path, PathBuf};

use net_core::error::{ConfigError, UiError};
use net_core::network_identity::{NetworkIdentity, NetworkStore};

/// Record version this GUI understands. Mirrors the config layer's version.
const SUPPORTED_VERSION: u8 = 1;

/// Stable, serializable view of one network identity for the frontend.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NetworkSummary {
    /// Stable 128-bit network identifier (32 lowercase hex chars).
    pub id: String,
    /// Editable network display name.
    pub name: String,
    /// Stable 128-bit creator identifier; display-only, never an authority.
    pub creator_id: String,
    /// Editable creator device display name.
    pub creator_device: String,
}

/// Service that wraps the `net-core` [`NetworkStore`].
pub struct NetworkIdentityService {
    store: NetworkStore,
    dir: PathBuf,
}

impl NetworkIdentityService {
    /// Build the service for a data directory.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            store: NetworkStore::new(data_dir),
            dir: data_dir.join("networks"),
        }
    }

    /// Create a new network identity with default editable names.
    pub fn create(&self) -> Result<NetworkSummary, UiError> {
        self.store
            .create()
            .map(summarize)
            .map_err(create_error)
    }

    /// Rename a network's display name and creator device name.
    pub fn rename(&self, id: &str, name: &str, device: &str) -> Result<NetworkSummary, UiError> {
        let name = crate::app::validate_network_name(name)?;
        let device = validate_device_name(device)?;
        self.store
            .rename(id, &name, &device)
            .map(summarize)
            .map_err(|error| self.load_error(id, error))
    }

    /// Load one network identity by id.
    pub fn load(&self, id: &str) -> Result<NetworkSummary, UiError> {
        self.store
            .load(id)
            .map(summarize)
            .map_err(|error| self.load_error(id, error))
    }

    /// Enumerate every network identity, sorted by id.
    pub fn list(&self) -> Result<Vec<NetworkSummary>, UiError> {
        self.store
            .list()
            .map(|networks| networks.into_iter().map(summarize).collect())
            .map_err(|error| {
                self.list_upgrade_error()
                    .unwrap_or_else(|| load_error(error))
            })
    }

    fn load_error(&self, id: &str, error: ConfigError) -> UiError {
        self.upgrade_error(id).unwrap_or_else(|| load_error(error))
    }

    /// A record whose version is newer than this GUI understands.
    fn upgrade_error(&self, id: &str) -> Option<UiError> {
        let version = self.record_version(id)?;
        (version > SUPPORTED_VERSION).then(|| {
            UiError::new(
                "network.upgrade_required",
                "config",
                "该网络由更高版本创建，请升级 p2p-net 后再操作",
                Some(id.to_string()),
            )
        })
    }

    /// Refine a failed `list()` into an upgrade prompt when any record is from
    /// a newer version.
    fn list_upgrade_error(&self) -> Option<UiError> {
        let entries = std::fs::read_dir(&self.dir).ok()?;
        for entry in entries.flatten() {
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
            {
                if let Some(error) = self.upgrade_error(id) {
                    return Some(error);
                }
            }
        }
        None
    }

    /// Read the `version` field of a record without deserializing the whole
    /// identity (so the store stays the single source of truth for parsing).
    fn record_version(&self, id: &str) -> Option<u8> {
        if !is_valid_id(id) {
            return None;
        }
        let bytes = std::fs::read(self.dir.join(format!("{id}.json"))).ok()?;
        #[derive(serde::Deserialize)]
        struct VersionProbe {
            version: Option<u8>,
        }
        serde_json::from_slice::<VersionProbe>(&bytes).ok()?.version
    }
}

fn summarize(network: NetworkIdentity) -> NetworkSummary {
    NetworkSummary {
        id: network.id().to_string(),
        name: network.name().to_string(),
        creator_id: network.creator_id().to_string(),
        creator_device: network.creator_device().to_string(),
    }
}

fn is_valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validate a required device display name (the identity record never stores an
/// empty device name; the default is "我的电脑").
pub fn validate_device_name(raw: &str) -> Result<String, UiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(UiError::new(
            "config.invalid_device_name",
            "config",
            "设备名不能为空",
            None,
        ));
    }
    if trimmed.chars().count() > net_core::sys::MAX_DISPLAY_NAME_CHARS {
        return Err(UiError::new(
            "config.invalid_device_name",
            "config",
            "设备名最多 64 个字符",
            None,
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(UiError::new(
            "config.invalid_device_name",
            "config",
            "设备名不能包含控制字符",
            None,
        ));
    }
    Ok(trimmed.to_string())
}

fn create_error(error: ConfigError) -> UiError {
    UiError::new(
        "network.invalid",
        "config",
        "无法创建网络身份记录",
        Some(error.to_string()),
    )
}

fn load_error(error: ConfigError) -> UiError {
    UiError::new(
        "network.invalid",
        "config",
        "网络身份记录无效，无法读取或操作",
        Some(error.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-gui-identity-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn record_path(dir: &Path, id: &str) -> PathBuf {
        dir.join("networks").join(format!("{id}.json"))
    }

    #[test]
    fn same_name_networks_are_independent_and_rename_preserves_ids() {
        let dir = temp_dir("same-name");
        let service = NetworkIdentityService::new(&dir);
        let first = service.create().expect("first");
        let second = service.create().expect("second");

        assert_ne!(first.id, second.id, "network ids are independent");
        assert_ne!(first.creator_id, second.creator_id, "creators are unique");
        assert!(first.id.len() == 32 && first.creator_id.len() == 32);
        assert!(!first.name.is_empty());
        assert!(!first.creator_device.is_empty());

        service
            .rename(&first.id, "周末", "游戏电脑")
            .expect("rename first");
        service
            .rename(&second.id, "周末", "游戏电脑")
            .expect("rename second");

        for original in [&first, &second] {
            let saved = service.load(&original.id).expect("load");
            assert_eq!(saved.name, "周末");
            assert_eq!(saved.creator_device, "游戏电脑");
            assert_eq!(saved.creator_id, original.creator_id, "creator id stable");
        }
        let list = service.list().expect("list");
        assert_eq!(list.len(), 2);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn rename_persists_across_reopen_and_preserves_ids() {
        let dir = temp_dir("reopen");
        let network = {
            let service = NetworkIdentityService::new(&dir);
            let network = service.create().expect("create");
            service
                .rename(&network.id, "新网络", "台式机")
                .expect("rename");
            network
        };

        let reopened = NetworkIdentityService::new(&dir);
        let saved = reopened.load(&network.id).expect("reload");
        assert_eq!(saved.id, network.id);
        assert_eq!(saved.creator_id, network.creator_id);
        assert_eq!(saved.name, "新网络");
        assert_eq!(saved.creator_device, "台式机");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn legacy_files_are_never_read_or_modified() {
        let dir = temp_dir("legacy");
        fs::write(dir.join("config.toml"), b"\xff\xfe").expect("legacy config");
        fs::write(dir.join("reservations.toml"), b"\xfd").expect("legacy reservations");
        let service = NetworkIdentityService::new(&dir);

        let network = service.create().expect("create");
        service.rename(&network.id, "新网", "电脑").expect("rename");
        assert_eq!(service.list().expect("list").len(), 1);

        assert_eq!(
            fs::read(dir.join("config.toml")).expect("read config"),
            b"\xff\xfe"
        );
        assert_eq!(
            fs::read(dir.join("reservations.toml")).expect("read reservations"),
            b"\xfd"
        );
        let mut entries: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            vec!["config.toml", "networks", "reservations.toml"]
        );
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_legacy_files_do_not_block_identity_operations() {
        use std::os::unix::fs::PermissionsExt;
        if net_core::sys::effective_uid() == 0 {
            eprintln!("skipping unreadable-file test: running as root");
            return;
        }
        let dir = temp_dir("unreadable");
        fs::write(dir.join("config.toml"), b"secret").expect("legacy config");
        fs::write(dir.join("reservations.toml"), b"secret").expect("legacy reservations");
        fs::set_permissions(dir.join("config.toml"), fs::Permissions::from_mode(0o000))
            .expect("chmod config");
        fs::set_permissions(
            dir.join("reservations.toml"),
            fs::Permissions::from_mode(0o000),
        )
        .expect("chmod reservations");

        let service = NetworkIdentityService::new(&dir);
        let network = service.create().expect("create");
        service.rename(&network.id, "新网", "电脑").expect("rename");
        assert_eq!(service.list().expect("list").len(), 1);

        // Restore permissions so the temp dir can be removed.
        fs::set_permissions(dir.join("config.toml"), fs::Permissions::from_mode(0o600)).ok();
        fs::set_permissions(
            dir.join("reservations.toml"),
            fs::Permissions::from_mode(0o600),
        )
        .ok();
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn version_unsupported_record_fails_closed_with_upgrade_prompt() {
        let dir = temp_dir("upgrade");
        let service = NetworkIdentityService::new(&dir);
        let network = service.create().expect("create");
        let path = record_path(&dir, &network.id);
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read record")).expect("json");
        value["version"] = serde_json::json!(2);
        let bytes = serde_json::to_vec(&value).expect("encode");
        fs::write(&path, &bytes).expect("rewrite record");

        for error in [
            service.load(&network.id).expect_err("load"),
            service
                .rename(&network.id, "新网", "电脑")
                .expect_err("rename"),
            service.list().expect_err("list"),
        ] {
            assert_eq!(error.code, "network.upgrade_required");
            assert!(error.message_zh.contains("升级"), "{}", error.message_zh);
        }
        assert_eq!(
            fs::read(&path).expect("read record"),
            bytes,
            "never auto-repaired"
        );
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn corrupt_or_missing_records_fail_closed_without_falling_back() {
        let dir = temp_dir("corrupt");
        let service = NetworkIdentityService::new(&dir);
        let network = service.create().expect("create");
        let path = record_path(&dir, &network.id);
        fs::write(&path, b"not json").expect("corrupt record");
        let error = service.load(&network.id).expect_err("load corrupt");
        assert_eq!(error.code, "network.invalid");
        assert!(service.list().is_err());

        let missing = "0".repeat(32);
        assert_eq!(
            service.load(&missing).expect_err("missing").code,
            "network.invalid"
        );
        assert!(
            !dir.join("config.toml").exists(),
            "identity failures never fall back to the legacy config flow"
        );
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn invalid_names_are_rejected_without_modifying_the_record() {
        let dir = temp_dir("names");
        let service = NetworkIdentityService::new(&dir);
        let network = service.create().expect("create");
        let path = record_path(&dir, &network.id);
        let before = fs::read(&path).expect("read record");

        for name in ["", "   ", "bad\nname"] {
            let error = service.rename(&network.id, name, "电脑").expect_err(name);
            assert_eq!(error.code, "config.invalid_network_name", "{name:?}");
        }
        for device in ["", "   ", "bad\nname"] {
            let error = service
                .rename(&network.id, "新网", device)
                .expect_err(device);
            assert_eq!(error.code, "config.invalid_device_name", "{device:?}");
        }
        assert_eq!(fs::read(&path).expect("read record"), before);
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
