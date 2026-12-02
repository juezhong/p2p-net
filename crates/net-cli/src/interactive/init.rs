//! Config path selection and first-run generation (ticket 013).
//!
//! The role-to-config policy lives in `net-core::config_init`; this module only
//! maps user input to an [`InitRole`], writes the generated TOML with tight
//! permissions and keeps a pasted INVITE in memory for the current run.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use net_core::config::{config_path_from, load_config, render_config, NetworkConfig};
use net_core::config_init::{
    config_for_creator, config_for_invite, ConfigInitError, InitRole, DEFAULT_CREATOR_IP,
    DEFAULT_JOINER_IP,
};
use net_core::sys::effective_uid;

use super::{prompt, Fatal};

const CONFIG_ENV: &str = "P2P_NET_CONFIG";
const ROOT_CONFIG_PATH: &str = "/etc/p2p-net/config.toml";

/// Resolve the config path from explicit inputs. `P2P_NET_CONFIG` always wins;
/// root defaults to `/etc/p2p-net/config.toml`, other users to the XDG path.
fn select_config_path(
    override_path: Option<&Path>,
    euid: u32,
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(path) = override_path {
        return Ok(path.to_path_buf());
    }
    if euid == 0 {
        return Ok(PathBuf::from(ROOT_CONFIG_PATH));
    }
    config_path_from(xdg_config_home, home).ok_or_else(|| {
        format!("无法确定配置路径：请设置 {CONFIG_ENV}，或同时设置 XDG_CONFIG_HOME/HOME")
    })
}

pub(super) fn config_path() -> Result<PathBuf, Fatal> {
    let override_path = std::env::var_os(CONFIG_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    select_config_path(
        override_path.as_deref(),
        effective_uid(),
        xdg.as_deref(),
        home.as_deref(),
    )
    .map_err(Fatal::from)
}

pub(super) fn load_valid_config(path: &Path) -> Result<NetworkConfig, String> {
    let config = load_config(path).map_err(|error| format!("配置错误: {error}"))?;
    config
        .validate()
        .map_err(|error| format!("配置错误: {error}"))?;
    Ok(config)
}

/// Ensure a valid config exists. Returns an INVITE to join automatically when
/// the user chose the joining role. The INVITE is kept in memory only; SPEC
/// §9.1 forbids writing pairing text to disk.
pub(super) fn ensure_config(path: &Path) -> Result<Option<String>, String> {
    if path.exists() {
        load_valid_config(path)?;
        return Ok(None);
    }

    println!("未找到配置文件：{}", path.display());
    println!("请选择这台机器的角色：");
    println!("  1) 创建邀请（本机 {DEFAULT_CREATOR_IP}，对方 {DEFAULT_JOINER_IP}）");
    println!("  2) 加入邀请（粘贴对方的 INVITE，本机自动分配地址）");
    let choice = prompt("选择 [1/2]: ")?;

    let (config, pending) = match parse_init_role(&choice)? {
        InitRole::Creator => (config_for_creator(), None),
        InitRole::Joiner => {
            let invite = prompt("粘贴对方的 INVITE（整段粘贴后回车）: ")?;
            let config = config_for_invite(&invite).map_err(init_error_text)?;
            (config, Some(invite))
        }
    };
    let peers = config
        .peers
        .iter()
        .map(|peer| peer.virtual_ip.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    println!("本机虚拟 IP {}，peer {peers}", config.virtual_ip);

    persist_config(path, &config)?;
    println!("已写入配置：{}", path.display());
    Ok(pending)
}

/// Map the first-run prompt answer to a role.
fn parse_init_role(choice: &str) -> Result<InitRole, String> {
    match choice.trim() {
        "1" => Ok(InitRole::Creator),
        "2" => Ok(InitRole::Joiner),
        _ => Err("请选择 1 或 2".to_string()),
    }
}

/// Render a `net-core` init error into the CLI's existing Chinese messages.
fn init_error_text(error: ConfigInitError) -> String {
    match error {
        ConfigInitError::InvalidInvite(error) => format!("邀请码无效: {error}"),
        ConfigInitError::InvalidConfig(error) => format!("配置错误: {error}"),
    }
}

/// Render, write and re-validate a generated config.
///
/// The file is created with mode 0600, and a missing parent directory with
/// mode 0700. An existing parent is left untouched: it may be `/tmp` or a
/// shared XDG directory whose permissions are not ours to change.
fn persist_config(path: &Path, config: &NetworkConfig) -> Result<(), String> {
    let text = render_config(config).map_err(|error| format!("生成配置失败: {error}"))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|error| format!("创建配置目录 {} 失败: {error}", parent.display()))?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("设置配置目录权限失败: {error}"))?;
        }
    }

    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("写入配置 {} 失败: {error}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|error| format!("写入配置 {} 失败: {error}", path.display()))?;
    drop(file);
    // `mode` only applies when the file is created; correct a pre-existing one.
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("设置配置权限失败: {error}"))?;

    // Validate after saving: a serializer bug must not start the engine on a
    // config it would reject. The error text names the offending field/rule.
    let reloaded = load_config(path).map_err(|error| format!("生成的配置校验失败: {error}"))?;
    if reloaded != *config {
        return Err("生成的配置回读不一致（序列化未被完整保留）".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::PeerConfig;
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
                "p2p-net-013-{tag}-{}-{}",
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
    fn config_override_wins_for_root_and_user() {
        let override_path = Path::new("/tmp/custom/config.toml");
        assert_eq!(
            select_config_path(Some(override_path), 0, None, None).unwrap(),
            override_path
        );
        assert_eq!(
            select_config_path(
                Some(override_path),
                1000,
                Some(Path::new("/xdg")),
                Some(Path::new("/home/u"))
            )
            .unwrap(),
            override_path
        );
    }

    #[test]
    fn root_config_path_is_etc_even_with_xdg_set() {
        assert_eq!(
            select_config_path(None, 0, None, None).unwrap(),
            PathBuf::from(ROOT_CONFIG_PATH)
        );
        assert_eq!(
            select_config_path(None, 0, Some(Path::new("/xdg")), Some(Path::new("/home/u")))
                .unwrap(),
            PathBuf::from("/etc/p2p-net/config.toml")
        );
    }

    #[test]
    fn user_config_path_prefers_xdg_then_home() {
        assert_eq!(
            select_config_path(
                None,
                1000,
                Some(Path::new("/xdg")),
                Some(Path::new("/home/u"))
            )
            .unwrap(),
            PathBuf::from("/xdg/p2p-net/config.toml")
        );
        assert_eq!(
            select_config_path(None, 1000, None, Some(Path::new("/home/u"))).unwrap(),
            PathBuf::from("/home/u/.config/p2p-net/config.toml")
        );
        assert!(select_config_path(None, 1000, None, None).is_err());
    }

    #[test]
    fn first_run_prompt_maps_to_init_roles() {
        assert_eq!(parse_init_role("1").unwrap(), InitRole::Creator);
        assert_eq!(parse_init_role(" 2 ").unwrap(), InitRole::Joiner);
        for invalid in ["", "3", "creator"] {
            let error = parse_init_role(invalid).unwrap_err();
            assert_eq!(error, "请选择 1 或 2");
        }
    }

    #[test]
    fn persist_config_writes_0600_file_in_0700_directory_and_roundtrips() {
        let dir = TempDir::new("perms");
        let parent = dir.0.join("p2p-net");
        let path = parent.join("config.toml");
        let config = config_for_creator();

        persist_config(&path, &config).expect("persist generated config");

        assert_eq!(file_mode(&path), 0o600, "config file must be 0600");
        assert_eq!(file_mode(&parent), 0o700, "config dir must be 0700");
        assert_eq!(
            load_config(&path).expect("reload generated config"),
            config,
            "saved config must roundtrip"
        );
    }

    #[test]
    fn persist_config_fixes_an_existing_file_but_leaves_an_existing_parent_alone() {
        let dir = TempDir::new("existing");
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).expect("base mode");
        let path = dir.0.join("config.toml");
        fs::write(&path, "stale").expect("pre-existing file");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("stale mode");

        persist_config(&path, &config_for_creator()).expect("overwrite generated config");

        assert_eq!(
            file_mode(&path),
            0o600,
            "existing file is corrected to 0600"
        );
        assert_eq!(
            file_mode(&dir.0),
            0o755,
            "an existing shared parent (e.g. /tmp) must not be chmod'd"
        );
    }

    #[test]
    fn persist_config_reports_the_specific_field_when_the_saved_config_is_invalid() {
        let dir = TempDir::new("invalid");
        let path = dir.0.join("config.toml");

        let err = persist_config(&path, &self_peer_config()).unwrap_err();
        assert!(
            err.contains("local virtual IP") && err.contains("10.77.0.1"),
            "error must name the failing rule: {err}"
        );
    }
}
