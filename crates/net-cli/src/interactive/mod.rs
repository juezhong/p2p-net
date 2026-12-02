//! 无子命令交互式 CLI（ticket 012；配置生成对接 ticket 013）。
//!
//! The interactive mode keeps the existing daemon + control-socket model. It
//! generates a config file when missing, starts `p2p-net run` as a child when
//! no engine is reachable, and drives pairing over the same control socket as
//! the subcommands. No SDK type or QUIC call is duplicated here.
//!
//! Orchestration here is deliberately synchronous: the engine and network use
//! Tokio inside `net-core`, while the interactive CLI is blocking terminal UI
//! code and must not build a second runtime.

mod daemon;
mod init;
mod menu;
mod pairing;

use std::io::{self, BufRead, Write};
use std::process::{Child, ExitCode};

use net_core::config::NetworkConfig;
use net_core::sys::effective_uid;

use crate::doctor;

/// Exit code for "run requires root" (SPEC §11).
const EXIT_UNAVAILABLE: u8 = 3;
/// Exit code for local usage/config errors.
const EXIT_USAGE: u8 = 2;

/// Hint printed when interactive mode cannot start an engine as a non-root
/// user. Interactive mode is the only entry that needs to create a TUN.
const NON_ROOT_HINT: &str =
    "交互模式需要 root（TUN 需要 CAP_NET_ADMIN）。请用 `sudo p2p-net` 重新运行。";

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

/// A fatal interactive error carrying the exit code required by SPEC §11.
#[derive(Debug, PartialEq, Eq)]
enum Fatal {
    /// Local usage or configuration failure.
    Usage(String),
    /// The engine is unreachable and this process is not root.
    NotRoot,
}

impl Fatal {
    fn exit_code(&self) -> u8 {
        match self {
            Fatal::Usage(_) => EXIT_USAGE,
            Fatal::NotRoot => EXIT_UNAVAILABLE,
        }
    }

    fn message(&self) -> &str {
        match self {
            Fatal::Usage(message) => message,
            Fatal::NotRoot => NON_ROOT_HINT,
        }
    }
}

impl From<String> for Fatal {
    fn from(message: String) -> Self {
        Fatal::Usage(message)
    }
}

/// What the interactive process must do with the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupAction {
    /// An engine is already reachable; never start a second one.
    Attach,
    /// No engine is reachable and this process may start one.
    Spawn,
}

/// Decide whether to attach or spawn. Non-root users cannot create a TUN, so
/// they get the `sudo` hint and exit code 3 instead of a failed spawn.
fn plan_startup(socket_reachable: bool, euid: u32) -> Result<StartupAction, Fatal> {
    if socket_reachable {
        Ok(StartupAction::Attach)
    } else if euid == 0 {
        Ok(StartupAction::Spawn)
    } else {
        Err(Fatal::NotRoot)
    }
}

fn run_inner() -> Result<ExitCode, Fatal> {
    let action = plan_startup(daemon::socket_reachable(), effective_uid())?;
    let path = init::config_path()?;

    // Only generate a config when this process is about to start the engine.
    // In attach mode a missing config must not block status/peers.
    let (config, pending_join) = if path.exists() {
        (Some(init::load_valid_config(&path)?), None)
    } else if action == StartupAction::Spawn {
        let pending = init::ensure_config(&path)?;
        (Some(init::load_valid_config(&path)?), pending)
    } else {
        println!(
            "提示：未找到配置 {}；状态查询仍可用，配对操作不可用。",
            path.display()
        );
        (None, None)
    };

    let mut daemon = None;
    if action == StartupAction::Spawn {
        println!("未发现运行中的引擎，正在启动…");
        daemon = Some(daemon::spawn_daemon(&path)?);
    }

    let result = session(config.as_ref(), pending_join, &mut daemon);
    if result.is_err() {
        // Do not leave an engine (and its TUN) behind when the interactive
        // session fails after this process started it.
        if daemon.is_some() {
            eprintln!("交互会话出错，正在停止本次启动的引擎…");
        }
        daemon::stop_daemon_on_error(&mut daemon);
    }
    result
}

fn session(
    config: Option<&NetworkConfig>,
    pending_join: Option<String>,
    daemon: &mut Option<Child>,
) -> Result<ExitCode, Fatal> {
    println!("已连接引擎。");
    menu::print_menu();
    if let Err(error) = pairing::show_status() {
        println!("错误: {error}");
    }

    if let Some(invite) = pending_join {
        println!("正在使用刚粘贴的 INVITE 加入…");
        let joined = require_config(config).and_then(|config| pairing::pair_join(config, &invite));
        if let Err(error) = joined {
            // The INVITE was kept only in memory (SPEC §9.1 forbids writing it
            // to disk), so a failure means the user re-pastes it manually.
            println!("错误: {error}");
            println!("自动加入失败；稍后可选择「加入邀请」重新粘贴 INVITE。");
        }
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
            let config = require_config(config)?;
            let invite = prompt("粘贴对方的 INVITE: ")?;
            pairing::pair_join(config, &invite)?;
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
        "未找到配置，无法执行该操作；请以 root 运行 `p2p-net` 生成配置。".to_string()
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
        assert_eq!(plan_startup(true, 0), Ok(StartupAction::Attach));
        assert_eq!(plan_startup(true, 1000), Ok(StartupAction::Attach));
        assert_eq!(plan_startup(false, 0), Ok(StartupAction::Spawn));
        assert_eq!(plan_startup(false, 1000), Err(Fatal::NotRoot));
    }

    #[test]
    fn non_root_hint_exits_with_three() {
        let fatal = plan_startup(false, 1000).expect_err("non-root cannot spawn");
        assert_eq!(fatal.exit_code(), EXIT_UNAVAILABLE);
        assert_eq!(fatal.exit_code(), 3);
        assert!(fatal.message().contains("sudo"), "{}", fatal.message());
        assert_eq!(
            Fatal::Usage("bad config".to_string()).exit_code(),
            EXIT_USAGE
        );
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
            assert!(error.contains("未找到配置"), "{action:?}: {error}");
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
