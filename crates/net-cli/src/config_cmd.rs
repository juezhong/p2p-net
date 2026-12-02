//! `p2p-net config init|path|show|check` (ticket 018, SPEC §11.2).
//!
//! `config init` is the single role-selection point and runs without root. It
//! writes the generated 0600 configuration plus a one-shot pending action (a
//! creator marker or the joining INVITE) into the same directory. `config path`
//! shows the resolved absolute path, its source and any pending file; `config
//! show` prints only configuration content and never the pending INVITE.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use net_core::config::load_config;
use net_core::config_init::{config_for_creator, config_for_invite, ConfigInitError, InitRole};
use net_core::config_path::{resolve_config_target, sudo_owner, ResolvedConfigPath};
use net_core::config_store::Owner;
use net_core::pending;

use crate::labels::config_source_zh;

/// Hint shown before asking a joining user to paste an INVITE.
pub const JOIN_HINT: &str =
    "加入方需要创建方先运行 `sudo p2p-net` 生成 INVITE；还没有 INVITE 时请按 Ctrl+C 退出，取得后重新运行本命令。";
/// Guidance shown when no caller config exists (SPEC §11.1).
pub const NEXT_STEP: &str = "先以普通用户运行 `p2p-net config init`，再运行 `sudo p2p-net`。";
/// Exit code for usage/config errors (SPEC §10.1).
const EXIT_USAGE: u8 = 2;

/// Files written by a successful `config init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InitFiles {
    /// Generated configuration path.
    pub config: PathBuf,
    /// One-shot pending action path.
    pub pending: PathBuf,
}

/// Execute `p2p-net config init`.
pub fn init(explicit: Option<&Path>) -> ExitCode {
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
    println!("请选择这台机器的角色：");
    println!("  1) 创建邀请（本机 10.77.0.1）");
    println!("  2) 加入邀请（粘贴对方的 INVITE，按对方分配地址）");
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
    let invite = if role == InitRole::Joiner {
        println!("{JOIN_HINT}");
        match prompt("粘贴对方的 INVITE（整段粘贴后回车）: ") {
            Ok(invite) => Some(invite),
            Err(error) => {
                eprintln!("config init: {error}");
                return ExitCode::from(EXIT_USAGE);
            }
        }
    } else {
        None
    };

    match init_at(&resolved.path, role, invite.as_deref(), sudo_owner()) {
        Ok(files) => {
            println!("已写入配置：{}", absolute_path(&files.config).display());
            println!("待办：{}", absolute_path(&files.pending).display());
            match role {
                InitRole::Creator => {
                    println!(
                        "下一步：在创建方运行 `sudo p2p-net` 生成 INVITE，再把 INVITE 发给加入方。"
                    );
                    if explicit.is_some() {
                        println!(
                            "自定义路径启动：`sudo p2p-net --config {}`",
                            absolute_path(&files.config).display()
                        );
                    }
                }
                InitRole::Joiner => {
                    println!("下一步：运行 `sudo p2p-net` 启动并自动加入。");
                    if explicit.is_some() {
                        println!(
                            "自定义路径启动：`sudo p2p-net --config {}`",
                            absolute_path(&files.config).display()
                        );
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config init: {error}");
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
    if let Some((_, pending_path)) = pending::active_pending(&resolved.path) {
        println!(
            "待办: {}（待下一次启动消费）",
            absolute_path(&pending_path).display()
        );
    }
    println!("提示：迁移时把 config.toml 与同目录 pending-* 一起移动，再用 --config 指向新路径。");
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

/// Write the configuration and its pending action for `role`.
///
/// Refuses to overwrite an existing configuration entry (including a symlink
/// or broken symlink). If the pending write fails, the freshly written config
/// is removed so the next `config init` can retry cleanly.
pub(crate) fn init_at(
    path: &Path,
    role: InitRole,
    invite: Option<&str>,
    owner: Option<Owner>,
) -> Result<InitFiles, String> {
    if entry_exists(path) {
        return Err(format!(
            "配置已存在：{}（拒绝静默覆盖）",
            absolute_path(path).display()
        ));
    }

    let config = match role {
        InitRole::Creator => config_for_creator(),
        InitRole::Joiner => {
            let invite = invite
                .map(str::trim)
                .filter(|invite| !invite.is_empty())
                .ok_or_else(|| "加入角色需要粘贴 INVITE".to_string())?;
            config_for_invite(invite).map_err(init_error_text)?
        }
    };

    crate::interactive::init::persist_config(path, &config, owner)?;

    let pending_result = match role {
        InitRole::Creator => pending::write_pending_create(path, owner),
        InitRole::Joiner => pending::write_pending_join(
            path,
            invite.expect("joining role validated an INVITE above"),
            owner,
        ),
    };
    match pending_result {
        Ok(pending) => Ok(InitFiles {
            config: path.to_path_buf(),
            pending,
        }),
        Err(error) => {
            let _ = fs::remove_file(path);
            Err(format!("写入待办失败: {error}"))
        }
    }
}

/// Read the raw configuration text for `config show`.
///
/// Only the configuration file is read; pending actions are deliberately never
/// touched so their INVITE content cannot leak.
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::load_config;
    use net_core::config_path::ConfigSource;
    use net_core::pairing::encode_pairing_text;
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

    fn invite() -> String {
        encode_pairing_text("sdk-invite", "10.77.0.1".parse().unwrap())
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
    fn creator_init_writes_config_and_one_shot_marker() {
        let dir = unique_dir("creator");
        let path = dir.join("p2p-net").join("config.toml");

        let files = init_at(&path, InitRole::Creator, None, None).expect("init creator");

        assert_eq!(files.config, path);
        assert_eq!(files.pending, dir.join("p2p-net").join("pending-create"));
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&files.pending), 0o600);
        assert_eq!(
            load_config(&path).expect("load").virtual_ip.to_string(),
            "10.77.0.1"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joiner_init_writes_config_and_pending_invite() {
        let dir = unique_dir("joiner");
        let path = dir.join("p2p-net").join("config.toml");
        let invite = invite();

        let files = init_at(&path, InitRole::Joiner, Some(&invite), None).expect("init joiner");

        assert_eq!(files.pending, dir.join("p2p-net").join("pending-join.txt"));
        let config = load_config(&path).expect("load");
        assert_eq!(config.virtual_ip.to_string(), "10.77.0.2");
        assert_eq!(config.peers.len(), 1);
        assert_eq!(config.peers[0].virtual_ip.to_string(), "10.77.0.1");
        assert_eq!(
            fs::read_to_string(&files.pending).expect("read pending"),
            invite
        );
        assert_eq!(mode(&files.pending), 0o600);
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
    fn invalid_invite_leaves_no_files_behind() {
        let dir = unique_dir("bad-invite");
        let path = dir.join("p2p-net").join("config.toml");

        let error = init_at(&path, InitRole::Joiner, Some("not-an-invite"), None)
            .expect_err("invalid invite");

        assert!(error.contains("邀请码"), "{error}");
        assert!(!path.exists());
        assert!(!dir.join("p2p-net").exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn show_prints_only_the_configuration() {
        let dir = unique_dir("show");
        let path = dir.join("config.toml");
        fs::write(&path, "[network]\nname = \"x\"\n").expect("config");
        fs::write(dir.join("pending-join.txt"), "SECRET-INVITE").expect("pending");

        let text = show_text(&path).expect("show");

        assert!(text.contains("[network]"));
        assert!(!text.contains("SECRET-INVITE"));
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
    fn join_prompt_tells_the_user_to_generate_the_invite_first() {
        assert!(JOIN_HINT.contains("sudo p2p-net"));
        assert!(JOIN_HINT.contains("INVITE"));
        assert!(JOIN_HINT.contains("Ctrl+C"));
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

        let files =
            init_at(&resolved.path, InitRole::Creator, None, None).expect("init into directory");
        assert_eq!(files.config, dir.join("config.toml"));
        assert_eq!(files.pending, dir.join("pending-create"));
        assert_eq!(mode(&dir.join("config.toml")), 0o600);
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
