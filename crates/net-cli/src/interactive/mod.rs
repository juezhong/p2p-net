//! 无子命令交互式 CLI（ticket 012；配置先行对接 ticket 018）。
//!
//! The interactive mode keeps the existing daemon + control-socket model for a
//! running engine. Ticket 018 adds a root-less configuration mode: when no
//! engine is reachable and the process is not root, it no longer exits 3 but
//! offers `config path/show/init`, `doctor`, `help` and `quit`. Commands that
//! need an engine point the user at `sudo p2p-net`.
//!
//! Orchestration here is deliberately synchronous: the engine and network use
//! Tokio inside `net-core`, while the interactive CLI is blocking terminal UI
//! code and must not build a second runtime.

mod daemon;
pub(crate) mod init;
mod menu;
mod pairing;

use std::io::{self, BufRead, Write};
use std::process::{Child, ExitCode};

use net_core::config::NetworkConfig;
use net_core::config_path::{self, ResolvedConfigPath};
use net_core::pending;
use net_core::sys::effective_uid;

use crate::config_cmd;
use crate::doctor;
use crate::labels::config_source_zh;

/// Exit code for local usage/config errors.
const EXIT_USAGE: u8 = 2;

/// Guidance printed when `sudo p2p-net` finds no caller configuration
/// (SPEC §11.1). It must never create a root or `/etc` configuration.
const GUIDE_NO_CALLER_CONFIG: &str =
    "未找到调用者配置。请先以普通用户运行 `p2p-net config init`，再运行 `sudo p2p-net`。";

/// Hint printed if the engine spawn path is reached without root (it should
/// not be: `plan_startup` only chooses `Spawn` for root).
const NON_ROOT_HINT: &str = "启动引擎需要 root（TUN 需要 CAP_NET_ADMIN）。请使用 `sudo p2p-net`。";

/// Enter the interactive CLI.
pub fn run() -> ExitCode {
    daemon::install_signal_handlers();
    match run_inner() {
        Ok(code) => code,
        Err(fatal) => {
            eprintln!("{}", fatal.message());
            ExitCode::from(fatal.exit_code())
        }
    }
}

/// A fatal interactive error carrying the exit code required by SPEC §10.1.
#[derive(Debug, PartialEq, Eq)]
enum Fatal {
    /// Local usage or configuration failure.
    Usage(String),
}

impl Fatal {
    fn exit_code(&self) -> u8 {
        EXIT_USAGE
    }

    fn message(&self) -> &str {
        match self {
            Fatal::Usage(message) => message,
        }
    }
}

impl From<String> for Fatal {
    fn from(message: String) -> Self {
        Fatal::Usage(message)
    }
}

/// What the interactive process may do with the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupAction {
    /// An engine is already reachable; never start a second one.
    Attach,
    /// No engine is reachable and this process may start one.
    Spawn,
    /// No engine and not root: configuration management only.
    ConfigOnly,
}

/// Decide whether to attach, spawn or enter configuration management.
///
/// Non-root users cannot create a TUN, but they can manage configuration, so
/// they no longer get an immediate exit 3.
fn plan_startup(socket_reachable: bool, euid: u32) -> StartupAction {
    if socket_reachable {
        StartupAction::Attach
    } else if euid == 0 {
        StartupAction::Spawn
    } else {
        StartupAction::ConfigOnly
    }
}

/// The concrete first step for this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupDecision {
    /// Attach to the running engine and enter the menu.
    AttachEngine,
    /// Start `p2p-net run` and enter the menu.
    SpawnEngine,
    /// Enter root-less configuration management.
    ConfigManagement,
    /// `sudo p2p-net` without a caller config: print guidance and exit.
    GuideNoCallerConfig,
}

/// Map a [`StartupAction`] plus config existence to the first step.
fn decide_startup(action: StartupAction, config_exists: bool) -> StartupDecision {
    match action {
        StartupAction::Attach => StartupDecision::AttachEngine,
        StartupAction::Spawn if config_exists => StartupDecision::SpawnEngine,
        StartupAction::Spawn => StartupDecision::GuideNoCallerConfig,
        StartupAction::ConfigOnly => StartupDecision::ConfigManagement,
    }
}

fn run_inner() -> Result<ExitCode, Fatal> {
    let action = plan_startup(daemon::socket_reachable(), effective_uid());
    let resolved = config_path::resolve_config_path(None).ok_or_else(|| {
        Fatal::Usage(
            "无法确定配置路径：请设置 P2P_NET_CONFIG，或设置 XDG_CONFIG_HOME/HOME。".to_string(),
        )
    })?;
    let decision = decide_startup(action, resolved.path.exists());
    if decision == StartupDecision::GuideNoCallerConfig {
        // SPEC §11.1(5): with no caller config, print only the guidance; do
        // not create root/`/etc` config and do not ask for a role.
        println!("{GUIDE_NO_CALLER_CONFIG}");
        return Ok(ExitCode::SUCCESS);
    }
    print_config_header(&resolved);

    match decision {
        StartupDecision::GuideNoCallerConfig => unreachable!("handled above"),
        StartupDecision::ConfigManagement => config_mode(),
        StartupDecision::AttachEngine => {
            let config = load_optional_config(&resolved.path)?;
            let mut daemon = None;
            session(config.as_ref(), &mut daemon)
        }
        StartupDecision::SpawnEngine => {
            let config = init::load_valid_config(&resolved.path)?;
            println!("未发现运行中的引擎，正在启动…");
            let mut daemon = Some(daemon::spawn_daemon(&resolved.path)?);
            let result = session(Some(&config), &mut daemon);
            if result.is_err() {
                // Do not leave an engine (and its TUN) behind when the
                // interactive session fails after this process started it.
                eprintln!("交互会话出错，正在停止本次启动的引擎…");
                daemon::stop_daemon_on_error(&mut daemon);
            }
            result
        }
    }
}

/// Print `配置: <path>（<source>）` and the pending path when one exists
/// (SPEC §11.2).
fn print_config_header(resolved: &ResolvedConfigPath) {
    println!(
        "配置: {}（{}）",
        config_cmd::absolute_path(&resolved.path).display(),
        config_source_zh(resolved.source)
    );
    if let Some((_, pending_path)) = pending::active_pending(&resolved.path) {
        println!(
            "待办: {}",
            config_cmd::absolute_path(&pending_path).display()
        );
    }
}

fn load_optional_config(path: &std::path::Path) -> Result<Option<NetworkConfig>, Fatal> {
    if path.exists() {
        init::load_valid_config(path)
            .map(Some)
            .map_err(Fatal::Usage)
    } else {
        println!(
            "提示：未找到配置 {}；状态查询仍可用，配对操作不可用。",
            config_cmd::absolute_path(path).display()
        );
        Ok(None)
    }
}

/// Root-less configuration management (ticket 018; the full command menu is
/// ticket 019).
fn config_mode() -> Result<ExitCode, Fatal> {
    println!("未发现运行中的引擎；启动引擎需要 root，请使用 `sudo p2p-net`。");
    println!("已进入配置管理模式（无需 root）。");
    println!("可用命令：config path | config show | config init | doctor | help | quit");
    loop {
        let input = prompt("p2p-net-config> ")?;
        match parse_config_mode(&input) {
            ConfigModeCommand::ConfigPath => {
                let _ = config_cmd::path();
            }
            ConfigModeCommand::ConfigShow => {
                let _ = config_cmd::show();
            }
            ConfigModeCommand::ConfigInit => {
                let _ = config_cmd::init();
            }
            ConfigModeCommand::Doctor => {
                let _ = doctor::run();
            }
            ConfigModeCommand::Help => print_config_mode_help(),
            ConfigModeCommand::Quit => return Ok(ExitCode::SUCCESS),
            ConfigModeCommand::NeedsEngine(command) => {
                println!("`{command}` 需要运行中的引擎：请使用 `sudo p2p-net` 启动引擎。");
            }
            ConfigModeCommand::Unknown => {
                println!("未知命令：{input}（输入 help 查看帮助）");
            }
        }
    }
}

/// Commands accepted in root-less configuration management.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigModeCommand {
    ConfigPath,
    ConfigShow,
    ConfigInit,
    Doctor,
    Help,
    Quit,
    NeedsEngine(&'static str),
    Unknown,
}

/// Parse one configuration-management line (English aliases and Chinese).
fn parse_config_mode(input: &str) -> ConfigModeCommand {
    let input = input.trim().to_lowercase();
    match input.as_str() {
        "" | "config" | "config path" => ConfigModeCommand::ConfigPath,
        "config show" => ConfigModeCommand::ConfigShow,
        "config init" => ConfigModeCommand::ConfigInit,
        "doctor" | "诊断" => ConfigModeCommand::Doctor,
        "help" | "h" | "?" | "帮助" => ConfigModeCommand::Help,
        "quit" | "q" | "exit" | "退出" => ConfigModeCommand::Quit,
        "status" | "s" | "状态" => ConfigModeCommand::NeedsEngine("status"),
        "peers" | "p" => ConfigModeCommand::NeedsEngine("peers"),
        "invite" | "创建邀请" => ConfigModeCommand::NeedsEngine("invite"),
        "join" | "加入邀请" => ConfigModeCommand::NeedsEngine("join"),
        "disconnect" | "disconnect-all" | "disconnect --all" => {
            ConfigModeCommand::NeedsEngine("disconnect")
        }
        "run" => ConfigModeCommand::NeedsEngine("run"),
        _ => ConfigModeCommand::Unknown,
    }
}

fn print_config_mode_help() {
    println!("配置管理命令：");
    println!("  config path   显示当前配置路径、来源与待办路径");
    println!("  config show   显示配置内容（不含 INVITE/REPLY）");
    println!("  config init   选择创建/加入并生成配置与一次性待办");
    println!("  doctor        诊断 TUN、权限、配置与控制 socket");
    println!("  help          显示本帮助");
    println!("  quit          退出");
    println!("需要引擎的命令请用 `sudo p2p-net` 启动。");
}

fn session(config: Option<&NetworkConfig>, daemon: &mut Option<Child>) -> Result<ExitCode, Fatal> {
    println!("已连接引擎。");
    menu::print_menu();
    if let Err(error) = pairing::show_status() {
        println!("错误: {error}");
    }

    loop {
        let input = prompt("p2p-net> ")?;
        let Some(action) = menu::parse_menu(&input) else {
            println!("未知命令：{input}（输入 help 查看帮助）");
            continue;
        };
        match handle_menu_action(action, config, daemon) {
            Ok(MenuOutcome::Continue) => {}
            Ok(MenuOutcome::Quit) => return Ok(ExitCode::SUCCESS),
            // A failed menu action must not end the session or stop the
            // engine; print the error and stay in the menu.
            Err(error) => println!("错误: {error}"),
        }
    }
}

/// Whether the session continues or the user asked to quit.
#[derive(Debug)]
enum MenuOutcome {
    Continue,
    Quit,
}

/// Dispatch one menu action. Errors are values so the caller can print them
/// and continue instead of unwinding and terminating the engine.
fn handle_menu_action(
    action: menu::MenuAction,
    config: Option<&NetworkConfig>,
    daemon: &mut Option<Child>,
) -> Result<MenuOutcome, String> {
    match action {
        menu::MenuAction::Status => pairing::show_status()?,
        menu::MenuAction::Peers => pairing::show_peers()?,
        menu::MenuAction::CreateInvite => pairing::pair_create(require_config(config)?)?,
        menu::MenuAction::JoinInvite => {
            // Only the local node's identity is needed; the creator is
            // registered from the INVITE itself (ticket 020).
            require_config(config)?;
            let invite = prompt("粘贴对方的 INVITE: ")?;
            pairing::pair_join(&invite)?;
        }
        menu::MenuAction::DisconnectPeer => pairing::disconnect(require_config(config)?)?,
        menu::MenuAction::DisconnectAll => pairing::disconnect_all()?,
        menu::MenuAction::Doctor => {
            let _ = doctor::run();
        }
        menu::MenuAction::Help => menu::print_help(),
        menu::MenuAction::Quit => {
            daemon::stop_owned_daemon(daemon)?;
            return Ok(MenuOutcome::Quit);
        }
    }
    Ok(MenuOutcome::Continue)
}

fn require_config(config: Option<&NetworkConfig>) -> Result<&NetworkConfig, String> {
    config.ok_or_else(|| {
        "未找到配置，无法执行该操作；请先以普通用户运行 `p2p-net config init`，再用 `sudo p2p-net` 启动引擎。"
            .to_string()
    })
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
        return Ok("q".to_string());
    }
    Ok(line.trim().to_string())
}

fn ask_yes_no(label: &str, default: bool) -> Result<bool, String> {
    match prompt(label)?.to_lowercase().as_str() {
        "" => Ok(default),
        "y" | "yes" | "是" => Ok(true),
        "n" | "no" | "否" => Ok(false),
        _ => Ok(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_attaches_when_a_socket_exists_and_spawns_only_as_root() {
        assert_eq!(plan_startup(true, 0), StartupAction::Attach);
        assert_eq!(plan_startup(true, 1000), StartupAction::Attach);
        assert_eq!(plan_startup(false, 0), StartupAction::Spawn);
        assert_eq!(plan_startup(false, 1000), StartupAction::ConfigOnly);
    }

    #[test]
    fn non_root_without_an_engine_enters_configuration_management() {
        assert_eq!(
            decide_startup(StartupAction::ConfigOnly, false),
            StartupDecision::ConfigManagement
        );
        assert_eq!(
            decide_startup(StartupAction::ConfigOnly, true),
            StartupDecision::ConfigManagement
        );
    }

    #[test]
    fn root_without_a_caller_config_only_gets_the_guide() {
        assert_eq!(
            decide_startup(StartupAction::Spawn, false),
            StartupDecision::GuideNoCallerConfig
        );
        assert!(GUIDE_NO_CALLER_CONFIG.contains("config init"));
        assert!(GUIDE_NO_CALLER_CONFIG.contains("sudo p2p-net"));
        assert!(!GUIDE_NO_CALLER_CONFIG.contains("/etc"));
        assert!(!GUIDE_NO_CALLER_CONFIG.contains("/root"));
    }

    #[test]
    fn root_with_a_config_spawns_and_sockets_always_attach() {
        assert_eq!(
            decide_startup(StartupAction::Spawn, true),
            StartupDecision::SpawnEngine
        );
        assert_eq!(
            decide_startup(StartupAction::Attach, false),
            StartupDecision::AttachEngine
        );
        assert_eq!(
            decide_startup(StartupAction::Attach, true),
            StartupDecision::AttachEngine
        );
    }

    #[test]
    fn config_mode_parses_management_and_engine_commands() {
        assert_eq!(parse_config_mode(""), ConfigModeCommand::ConfigPath);
        assert_eq!(parse_config_mode("config"), ConfigModeCommand::ConfigPath);
        assert_eq!(
            parse_config_mode("config path"),
            ConfigModeCommand::ConfigPath
        );
        assert_eq!(
            parse_config_mode("CONFIG SHOW"),
            ConfigModeCommand::ConfigShow
        );
        assert_eq!(
            parse_config_mode(" config init "),
            ConfigModeCommand::ConfigInit
        );
        assert_eq!(parse_config_mode("doctor"), ConfigModeCommand::Doctor);
        assert_eq!(parse_config_mode("help"), ConfigModeCommand::Help);
        assert_eq!(parse_config_mode("?"), ConfigModeCommand::Help);
        assert_eq!(parse_config_mode("quit"), ConfigModeCommand::Quit);
        assert_eq!(parse_config_mode("q"), ConfigModeCommand::Quit);
        assert_eq!(
            parse_config_mode("status"),
            ConfigModeCommand::NeedsEngine("status")
        );
        assert_eq!(
            parse_config_mode("invite"),
            ConfigModeCommand::NeedsEngine("invite")
        );
        assert_eq!(parse_config_mode("frobnicate"), ConfigModeCommand::Unknown);
        assert_eq!(parse_config_mode("config frob"), ConfigModeCommand::Unknown);
    }

    #[test]
    fn usage_errors_exit_with_two() {
        let fatal = Fatal::Usage("bad config".to_string());
        assert_eq!(fatal.exit_code(), EXIT_USAGE);
        assert_eq!(fatal.exit_code(), 2);
        assert_eq!(fatal.message(), "bad config");
    }

    #[test]
    fn menu_action_errors_are_returned_so_the_loop_can_continue() {
        let mut daemon = None;

        for action in [
            menu::MenuAction::CreateInvite,
            menu::MenuAction::JoinInvite,
            menu::MenuAction::DisconnectPeer,
        ] {
            let error = handle_menu_action(action, None, &mut daemon)
                .expect_err("config-requiring action fails without a config");
            assert!(error.contains("config init"), "{action:?}: {error}");
            assert!(daemon.is_none(), "no engine was spawned for {action:?}");
        }

        assert!(matches!(
            handle_menu_action(menu::MenuAction::Help, None, &mut daemon),
            Ok(MenuOutcome::Continue)
        ));
        assert!(matches!(
            handle_menu_action(menu::MenuAction::Quit, None, &mut daemon),
            Ok(MenuOutcome::Quit)
        ));
    }
}
