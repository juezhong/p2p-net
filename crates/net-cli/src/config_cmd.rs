//! `p2p-net config init|path|show|check|set-address` (ticket 018/026, SPEC §11.2).
//!
//! `config init` is the single role-selection point and runs without root. It
//! writes only the generated 0600 configuration: the inviter registers its
//! `10.77.0.1` address, and the joiner registers the address the inviter gave
//! it. No INVITE is pasted or stored here, and no `pending-*` file exists any
//! more (ticket 026). `config path` shows the resolved absolute path and its
//! source; `config show` prints only configuration content. `config set-address`
//! corrects the local address while the peer table is still empty.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use net_core::config::{load_config, VirtualIp};
use net_core::config_init::{
    config_for_creator, config_for_joiner_address, ConfigInitError, InitRole,
};
use net_core::config_path::{resolve_config_target, sudo_owner, ResolvedConfigPath};
use net_core::config_store::{write_virtual_ip_atomic, Owner};

use crate::labels::config_source_zh;

/// Guidance shown when no caller config exists (SPEC §11.1).
pub const NEXT_STEP: &str = "先以普通用户运行 `p2p-net config init`，再运行 `sudo p2p-net`。";
/// Prompt for the address the inviter handed to a joiner.
pub const JOIN_ADDRESS_PROMPT: &str = "输入邀请方给你的地址（例如 10.77.0.2）: ";
/// Exit code for usage/config errors (SPEC §10.1).
const EXIT_USAGE: u8 = 2;

/// Execute `p2p-net config init`.
///
/// `--address ADDR` is the non-interactive joiner path: it registers `ADDR`
/// (validated as `.2`–`.254` in `10.77.0.0/24`) without prompting for a role.
pub fn init(explicit: Option<&Path>, address: Option<VirtualIp>) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config init: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if let Some(line) = directory_diagnostic(&resolved) {
        println!("{line}");
    }
    if entry_exists(&resolved.path) {
        eprintln!(
            "config init: 配置已存在：{}（拒绝静默覆盖）",
            absolute_path(&resolved.path).display()
        );
        return ExitCode::from(EXIT_USAGE);
    }

    println!(
        "将写入配置：{}（来源: {}）",
        absolute_path(&resolved.path).display(),
        config_source_zh(resolved.source)
    );

    let (role, address) = match address {
        Some(address) => (InitRole::Joiner, Some(address)),
        None => {
            println!("请选择这台机器的角色：");
            println!("  1) 邀请方：创建网络并邀请其他机器（本机 10.77.0.1）");
            println!("  2) 加入方：接受邀请（输入邀请方给你的地址，例如 10.77.0.2）");
            let choice = match prompt("选择 [1/2]: ") {
                Ok(choice) => choice,
                Err(error) => {
                    eprintln!("config init: {error}");
                    return ExitCode::from(EXIT_USAGE);
                }
            };
            let role = match parse_init_role(&choice) {
                Ok(role) => role,
                Err(error) => {
                    eprintln!("config init: {error}");
                    return ExitCode::from(EXIT_USAGE);
                }
            };
            let address = if role == InitRole::Joiner {
                match prompt(JOIN_ADDRESS_PROMPT).map(|text| text.parse::<VirtualIp>()) {
                    Ok(Ok(address)) => Some(address),
                    Ok(Err(error)) => {
                        eprintln!("config init: 地址无效: {error}");
                        return ExitCode::from(EXIT_USAGE);
                    }
                    Err(error) => {
                        eprintln!("config init: {error}");
                        return ExitCode::from(EXIT_USAGE);
                    }
                }
            } else {
                None
            };
            (role, address)
        }
    };

    match init_at(&resolved.path, role, address, sudo_owner()) {
        Ok(config_path) => {
            println!("已写入配置：{}", absolute_path(&config_path).display());
            match role {
                InitRole::Creator => {
                    println!(
                        "下一步：运行 `sudo p2p-net` 启动引擎，在菜单用 `invite` 生成邀请并分配地址。"
                    );
                }
                InitRole::Joiner => {
                    println!(
                        "下一步：运行 `sudo p2p-net` 启动引擎，在菜单用 `join` 粘贴一次 INVITE；成功后地址簿会从 INVITE 导入。"
                    );
                }
            }
            if explicit.is_some() {
                println!(
                    "自定义路径启动：`sudo p2p-net --config {}`",
                    absolute_path(&config_path).display()
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config init: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Execute `p2p-net config set-address ADDR`.
///
/// Only allowed before this node has joined: once any peer is configured the
/// address is part of the network's settled roster and must not change.
pub fn set_address(explicit: Option<&Path>, address: VirtualIp) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config set-address: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match set_address_at(&resolved.path, address, sudo_owner()) {
        Ok(()) => {
            println!("已更新本机地址：{address}（地址簿仍为空）");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config set-address: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Execute `p2p-net config path`.
pub fn path(explicit: Option<&Path>) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config path: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let (directory, file) = path_lines(&resolved);
    println!("{directory}");
    println!("{file}");
    if !entry_exists(&resolved.path) {
        println!("状态: 尚未创建");
        println!("下一步: {NEXT_STEP}");
    }
    println!("提示：迁移时只需移动 config.toml，再用 --config 指向新路径。");
    ExitCode::SUCCESS
}

/// Execute `p2p-net config show`.
pub fn show(explicit: Option<&Path>) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config show: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match show_text(&resolved.path) {
        Ok(text) => {
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config show: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Execute `p2p-net config check [--config PATH]`.
pub fn check(explicit: Option<&Path>) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match load_config(&resolved.path) {
        Ok(config) => {
            println!(
                "配置有效：{}（{} 个 peer）",
                config.name,
                config.peers.len()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Map the init prompt answer (`1`/`2`) to a role.
pub(crate) fn parse_init_role(choice: &str) -> Result<InitRole, String> {
    match choice.trim() {
        "1" => Ok(InitRole::Creator),
        "2" => Ok(InitRole::Joiner),
        _ => Err("请选择 1 或 2".to_string()),
    }
}

/// Write the configuration for `role` and return its path.
///
/// The inviter always registers `10.77.0.1`; the joiner must supply the
/// address the inviter handed out. The writer refuses to overwrite an existing
/// configuration entry (including a symlink or broken symlink).
pub(crate) fn init_at(
    path: &Path,
    role: InitRole,
    address: Option<VirtualIp>,
    owner: Option<Owner>,
) -> Result<PathBuf, String> {
    if entry_exists(path) {
        return Err(format!(
            "配置已存在：{}（拒绝静默覆盖）",
            absolute_path(path).display()
        ));
    }

    let config = match role {
        InitRole::Creator => {
            if address.is_some() {
                return Err("邀请方固定使用 10.77.0.1，不接受 --address".to_string());
            }
            config_for_creator()
        }
        InitRole::Joiner => {
            let address = address.ok_or_else(|| "加入方需要邀请方给出的地址".to_string())?;
            config_for_joiner_address(address).map_err(init_error_text)?
        }
    };

    crate::interactive::init::persist_config(path, &config, owner)?;
    Ok(path.to_path_buf())
}

/// Replace the local address while the peer table is empty.
pub(crate) fn set_address_at(
    path: &Path,
    address: VirtualIp,
    owner: Option<Owner>,
) -> Result<(), String> {
    if !entry_exists(path) {
        return Err(format!(
            "配置不存在：{}；下一步: {NEXT_STEP}",
            absolute_path(path).display()
        ));
    }
    let config = load_config(path).map_err(|error| format!("配置错误: {error}"))?;
    if !config.peers.is_empty() {
        return Err(format!(
            "已有 {} 个 peer，说明已经加入网络，拒绝修改本机地址",
            config.peers.len()
        ));
    }
    net_core::config_init::validate_join_address(address).map_err(init_error_text)?;
    write_virtual_ip_atomic(path, address, owner)
        .map_err(|error| format!("写入配置 {} 失败: {error}", path.display()))?;
    Ok(())
}

/// Read the raw configuration text for `config show`.
pub(crate) fn show_text(path: &Path) -> Result<String, String> {
    if !entry_exists(path) {
        return Err(format!(
            "配置不存在：{}；下一步: {NEXT_STEP}",
            absolute_path(path).display()
        ));
    }
    fs::read_to_string(path)
        .map_err(|error| format!("读取配置 {} 失败: {error}", absolute_path(path).display()))
}

/// Make `path` absolute for display.
pub(crate) fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    }
}

/// One-line diagnostic when a directory target was normalized to a file
/// (SPEC §8.2, ticket 025). `None` when the user already named a file.
pub(crate) fn directory_diagnostic(resolved: &ResolvedConfigPath) -> Option<String> {
    resolved.directory.then(|| {
        format!(
            "配置目录: {} → 配置文件: {}",
            absolute_path(&resolved.requested).display(),
            absolute_path(&resolved.path).display()
        )
    })
}

/// The two `config path` lines: the containing directory and the config file
/// (with its source). The directory is derived from the final file path so it
/// stays correct for both file and directory targets.
pub(crate) fn path_lines(resolved: &ResolvedConfigPath) -> (String, String) {
    let path = absolute_path(&resolved.path);
    let directory = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.clone());
    (
        format!("配置目录: {}", directory.display()),
        format!(
            "配置文件: {}（来源: {}）",
            path.display(),
            config_source_zh(resolved.source)
        ),
    )
}

fn resolve_or_report(explicit: Option<&Path>) -> Result<ResolvedConfigPath, String> {
    resolve_config_target(explicit)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| {
            format!(
                "无法确定配置路径：请设置 P2P_NET_CONFIG，或设置 XDG_CONFIG_HOME/HOME。{NEXT_STEP}"
            )
        })
}

fn entry_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn prompt(label: &str) -> Result<String, String> {
    print!("{label}");
    io::stdout().flush().map_err(|error| error.to_string())?;
    let mut line = String::new();
    let read = io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    if read == 0 {
        return Ok(String::new());
    }
    Ok(line.trim().to_string())
}

fn init_error_text(error: ConfigInitError) -> String {
    match error {
        ConfigInitError::InvalidInvite(error) => format!("邀请码无效: {error}"),
        ConfigInitError::InvalidConfig(error) => format!("配置错误: {error}"),
        ConfigInitError::InvalidAddress(error) => format!("地址无效: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::{load_config, PeerConfig};
    use net_core::config_path::ConfigSource;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn unique_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-config-cmd-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    /// Names of every entry in the config directory.
    fn dir_entries(path: &Path) -> Vec<String> {
        let dir = path.parent().expect("config has a parent");
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read config dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn init_role_prompt_accepts_one_and_two_only() {
        assert_eq!(parse_init_role("1").unwrap(), InitRole::Creator);
        assert_eq!(parse_init_role(" 2 ").unwrap(), InitRole::Joiner);
        for invalid in ["", "3", "creator"] {
            assert!(parse_init_role(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn creator_init_writes_only_config_toml() {
        let dir = unique_dir("creator");
        let path = dir.join("p2p-net").join("config.toml");

        let written = init_at(&path, InitRole::Creator, None, None).expect("init creator");

        assert_eq!(written, path);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(dir_entries(&path), vec!["config.toml".to_string()]);
        let config = load_config(&path).expect("load");
        assert_eq!(config.virtual_ip.to_string(), "10.77.0.1");
        assert!(config.peers.is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joiner_init_registers_only_the_given_address() {
        let dir = unique_dir("joiner");
        let path = dir.join("p2p-net").join("config.toml");

        init_at(&path, InitRole::Joiner, Some(ip("10.77.0.3")), None).expect("init joiner");

        assert_eq!(dir_entries(&path), vec!["config.toml".to_string()]);
        let config = load_config(&path).expect("load");
        assert_eq!(config.virtual_ip.to_string(), "10.77.0.3");
        assert!(config.peers.is_empty(), "config init writes no peers");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joiner_init_rejects_inviter_network_and_foreign_addresses() {
        let dir = unique_dir("bad-address");
        for address in ["10.77.0.1", "10.88.0.2", "10.77.1.2"] {
            let path = dir.join(address).join("config.toml");
            let error = init_at(&path, InitRole::Joiner, Some(ip(address)), None)
                .expect_err("invalid join address");
            assert!(error.contains("地址"), "{address}: {error}");
            assert!(!path.exists(), "{address}: no config written");
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joiner_init_requires_an_address() {
        let dir = unique_dir("missing-address");
        let path = dir.join("config.toml");
        let error = init_at(&path, InitRole::Joiner, None, None).expect_err("address required");
        assert!(error.contains("地址"), "{error}");
        assert!(!path.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn creator_init_rejects_an_explicit_address() {
        let dir = unique_dir("creator-address");
        let path = dir.join("config.toml");
        let error =
            init_at(&path, InitRole::Creator, Some(ip("10.77.0.2")), None).expect_err("refused");
        assert!(error.contains("10.77.0.1"), "{error}");
        assert!(!path.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn existing_config_is_never_overwritten() {
        let dir = unique_dir("exists");
        let path = dir.join("config.toml");
        fs::write(&path, "original").expect("pre-existing config");

        let error = init_at(&path, InitRole::Creator, None, None).expect_err("must refuse");

        assert!(error.contains("已存在"), "{error}");
        assert_eq!(fs::read_to_string(&path).expect("read"), "original");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn set_address_works_only_while_the_peer_table_is_empty() {
        let dir = unique_dir("set-address");
        let path = dir.join("p2p-net").join("config.toml");
        init_at(&path, InitRole::Joiner, Some(ip("10.77.0.2")), None).expect("init");

        set_address_at(&path, ip("10.77.0.3"), None).expect("correct address");
        assert_eq!(
            load_config(&path).expect("load").virtual_ip,
            ip("10.77.0.3")
        );

        // Once a peer exists the node has joined; the address is settled.
        let mut config = load_config(&path).expect("load");
        config.peers.push(PeerConfig {
            virtual_ip: ip("10.77.0.1"),
            label: None,
        });
        net_core::config_store::write_config_atomic(&path, &config, None).expect("write peers");

        let error = set_address_at(&path, ip("10.77.0.4"), None).expect_err("joined");
        assert!(error.contains("加入"), "{error}");
        assert_eq!(
            load_config(&path).expect("load").virtual_ip,
            ip("10.77.0.3")
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn set_address_rejects_non_joinable_addresses() {
        let dir = unique_dir("set-address-invalid");
        let path = dir.join("config.toml");
        init_at(&path, InitRole::Joiner, Some(ip("10.77.0.2")), None).expect("init");
        for address in ["10.77.0.1", "10.88.0.2"] {
            let error = set_address_at(&path, ip(address), None).expect_err("rejected");
            assert!(error.contains("地址"), "{address}: {error}");
        }
        assert_eq!(
            load_config(&path).expect("load").virtual_ip,
            ip("10.77.0.2")
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn show_prints_only_the_configuration() {
        let dir = unique_dir("show");
        let path = dir.join("config.toml");
        fs::write(&path, "[network]\nname = \"x\"\n").expect("config");

        let text = show_text(&path).expect("show");

        assert!(text.contains("[network]"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn show_reports_a_missing_configuration_with_the_next_step() {
        let dir = unique_dir("show-missing");
        let error = show_text(&dir.join("config.toml")).expect_err("missing config");
        assert!(error.contains("config init"), "{error}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn absolute_path_keeps_absolute_paths_and_fixes_relative_ones() {
        assert_eq!(
            absolute_path(Path::new("/tmp/x/config.toml")),
            PathBuf::from("/tmp/x/config.toml")
        );
        let relative = absolute_path(Path::new("config.toml"));
        assert!(relative.is_absolute(), "{relative:?}");
        assert!(relative.ends_with("config.toml"));
    }

    #[test]
    fn source_labels_are_chinese() {
        assert_eq!(
            config_source_zh(ConfigSource::Env),
            "环境变量 P2P_NET_CONFIG"
        );
        assert_eq!(config_source_zh(ConfigSource::Explicit), "显式 --config");
        assert_eq!(config_source_zh(ConfigSource::SudoCaller), "sudo 调用者");
        assert_eq!(config_source_zh(ConfigSource::CurrentUser), "当前用户");
    }

    #[test]
    fn explicit_config_is_reported_for_config_commands() {
        let dir = unique_dir("explicit");
        let path = dir.join("data").join("p2p-net").join("config.toml");
        let resolved = resolve_or_report(Some(&path)).expect("explicit path resolves");
        assert_eq!(resolved.path, path);
        assert_eq!(resolved.source, ConfigSource::Explicit);
        fs::remove_dir_all(&dir).ok();
    }
    #[test]
    fn a_directory_target_is_normalized_before_init_writes() {
        let dir = unique_dir("dir-target");
        let requested = PathBuf::from(format!("{}/", dir.display()));

        let resolved = resolve_or_report(Some(&requested)).expect("resolve directory target");

        assert_eq!(resolved.path, dir.join("config.toml"));
        assert!(resolved.directory);
        assert!(
            !entry_exists(&resolved.path),
            "a bare directory must not be treated as an existing config"
        );
        assert!(directory_diagnostic(&resolved)
            .expect("directory diagnostic")
            .contains("配置目录"));

        let written =
            init_at(&resolved.path, InitRole::Creator, None, None).expect("init into directory");
        assert_eq!(written, dir.join("config.toml"));
        assert_eq!(mode(&dir.join("config.toml")), 0o600);
        assert_eq!(
            dir_entries(&dir.join("config.toml")),
            vec!["config.toml".to_string()],
            "config init must not create a pending file"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_existing_config_inside_a_directory_target_is_still_refused() {
        let dir = unique_dir("dir-exists");
        fs::write(dir.join("config.toml"), "original").expect("pre-existing config");
        let requested = PathBuf::from(format!("{}/", dir.display()));

        let resolved = resolve_or_report(Some(&requested)).expect("resolve directory target");
        assert!(entry_exists(&resolved.path));
        let error =
            init_at(&resolved.path, InitRole::Creator, None, None).expect_err("must refuse");

        assert!(error.contains("已存在"), "{error}");
        assert_eq!(
            fs::read_to_string(dir.join("config.toml")).expect("read"),
            "original"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_directory_with_a_trailing_slash_is_created_with_0700() {
        let parent = unique_dir("dir-new");
        let requested = PathBuf::from(format!("{}/nested/", parent.display()));

        let resolved = resolve_or_report(Some(&requested)).expect("resolve missing directory");
        assert_eq!(resolved.path, parent.join("nested").join("config.toml"));

        init_at(&resolved.path, InitRole::Creator, None, None).expect("init creates directory");

        assert_eq!(mode(&parent.join("nested")), 0o700);
        assert!(parent.join("nested").join("config.toml").is_file());
        fs::remove_dir_all(&parent).ok();
    }

    #[test]
    fn special_files_are_reported_as_unsupported_before_init() {
        let dir = unique_dir("special");
        let fifo = dir.join("config.toml");
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("path");
        // SAFETY: `mkfifo` only reads the NUL-terminated path and mode.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let error = resolve_or_report(Some(&fifo)).expect_err("unsupported path");

        assert!(error.contains("类型不支持"), "{error}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn config_path_output_distinguishes_the_directory_and_the_file() {
        let dir = unique_dir("path-output");
        let requested = PathBuf::from(format!("{}/", dir.display()));
        let resolved = resolve_or_report(Some(&requested)).expect("resolve directory target");

        let (directory, file) = path_lines(&resolved);

        assert!(directory.starts_with("配置目录: "), "{directory}");
        assert_eq!(directory, format!("配置目录: {}", dir.display()));
        assert!(file.starts_with("配置文件: "), "{file}");
        assert!(file.contains("config.toml"), "{file}");
        assert!(file.contains("显式 --config"), "{file}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_target_has_no_directory_normalization_diagnostic() {
        let dir = unique_dir("path-file");
        let resolved = resolve_or_report(Some(&dir.join("custom.toml"))).expect("resolve file");

        assert!(directory_diagnostic(&resolved).is_none());
        let (directory, file) = path_lines(&resolved);
        assert_eq!(directory, format!("配置目录: {}", dir.display()));
        assert!(file.contains("custom.toml"), "{file}");
        fs::remove_dir_all(&dir).ok();
    }
}
