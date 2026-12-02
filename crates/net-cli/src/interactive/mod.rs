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
use std::path::Path;
use std::process::{Child, ExitCode};

use net_core::config::NetworkConfig;
use net_core::config_path::{self, ResolvedConfigPath};
use net_core::pending::{self, PendingAction};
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
pub fn run(explicit: Option<&Path>) -> ExitCode {
    daemon::install_signal_handlers();
    match run_inner(explicit) {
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

/// The concrete first step for this process, including the one-shot pending
/// action `config init` may have left behind (ticket 019, SPEC §11.1).
#[derive(Debug, Clone, PartialEq, Eq)]
enum StartupPlan {
    /// `sudo p2p-net` without a caller config: print guidance and exit.
    GuideNoCallerConfig,
    /// Enter root-less configuration management.
    ConfigManagement,
    /// No pending action: go straight to the command menu.
    Menu,
    /// Creator pending marker: generate the first INVITE automatically.
    CreateInvite,
    /// Joining pending INVITE: join automatically.
    JoinInvite(String),
}

/// Decide the first step from the startup action, config existence and the
/// pending action read from the caller's config directory.
///
/// Pending actions are only consumed for an engine session (attach or spawn).
/// The role is never asked again here: a creator marker maps directly to the
/// `invite` action and a joining INVITE maps directly to the `join` action.
fn plan_session(
    action: StartupAction,
    config_exists: bool,
    pending: Option<PendingAction>,
) -> StartupPlan {
    match action {
        StartupAction::ConfigOnly => StartupPlan::ConfigManagement,
        StartupAction::Spawn if !config_exists => StartupPlan::GuideNoCallerConfig,
        StartupAction::Attach | StartupAction::Spawn => match pending {
            None => StartupPlan::Menu,
            Some(PendingAction::CreateInvite) => StartupPlan::CreateInvite,
            Some(PendingAction::JoinInvite(invite)) => StartupPlan::JoinInvite(invite),
        },
    }
}

fn run_inner(explicit: Option<&Path>) -> Result<ExitCode, Fatal> {
    let action = plan_startup(daemon::socket_reachable(), effective_uid());
    let resolved = config_path::resolve_config_target(explicit)
        .map_err(|error| Fatal::Usage(error.to_string()))?
        .ok_or_else(|| {
            Fatal::Usage(
                "无法确定配置路径：请设置 P2P_NET_CONFIG，或设置 XDG_CONFIG_HOME/HOME。"
                    .to_string(),
            )
        })?;
    let config_exists = resolved.path.exists();

    if action == StartupAction::ConfigOnly {
        print_config_header(&resolved);
        return config_mode(explicit);
    }
    if action == StartupAction::Spawn && !config_exists {
        // SPEC §11.1(5): with no caller config, print only the guidance; do
        // not create root/`/etc` config and do not ask for a role.
        println!("{GUIDE_NO_CALLER_CONFIG}");
        return Ok(ExitCode::SUCCESS);
    }
    print_config_header(&resolved);

    match action {
        StartupAction::ConfigOnly => unreachable!("handled above"),
        StartupAction::Attach => {
            let config = load_optional_config(&resolved.path)?;
            // Attaching never starts a second engine. A pending action left by
            // `config init` is read (not yet consumed) on this engine exactly
            // like the spawn path (SPEC §11.1/§11.3).
            let pending = read_pending_action(&resolved.path);
            let plan = plan_session(action, config_exists, pending);
            let mut daemon = None;
            session(config.as_ref(), &mut daemon, plan, &resolved.path, explicit)
        }
        StartupAction::Spawn => {
            let config = init::load_valid_config(&resolved.path)?;
            println!("未发现运行中的引擎，正在启动…");
            let mut daemon = Some(daemon::spawn_daemon(&resolved.path)?);
            // Read the pending action only after the engine is reachable, and
            // consume it only after the first action succeeds, so a failed
            // attempt keeps the INVITE marker/file for the next try.
            let pending = read_pending_action(&resolved.path);
            let plan = plan_session(action, config_exists, pending);
            let result = session(Some(&config), &mut daemon, plan, &resolved.path, explicit);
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

/// Read the pending action without deleting it.
///
/// The pending file is consumed only after the first action succeeds (see
/// [`finish_pending`]), so a failed join keeps the INVITE for the next start.
/// A corrupt or unreadable pending file is warned about (never its content)
/// and cleared so the session is not blocked forever by the same bad file.
fn read_pending_action(config_path: &Path) -> Option<PendingAction> {
    match pending::read_pending(config_path) {
        Ok(action) => action,
        Err(error) => {
            eprintln!("警告: 待办读取失败，已忽略：{error}");
            let _ = pending::clear_pending(config_path);
            None
        }
    }
}

/// Consume the pending action after a successful first action.
///
/// A failed first action (`Err`) leaves the pending action untouched so the
/// next `sudo p2p-net` can retry it. `had_pending` is false when the startup
/// plan did not come from a pending file, making this a no-op.
fn finish_pending(config_path: &Path, had_pending: bool, result: &Result<(), String>) {
    if !had_pending || result.is_err() {
        return;
    }
    if let Err(error) = pending::clear_pending(config_path) {
        // Deleting the pending file must not abort the session (ticket 018).
        eprintln!("警告: 待办删除失败：{error}");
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
fn config_mode(explicit: Option<&Path>) -> Result<ExitCode, Fatal> {
    println!("未发现运行中的引擎；启动引擎需要 root，请使用 `sudo p2p-net`。");
    println!("已进入配置管理模式（无需 root）。");
    println!(
        "可用命令：config path | config show | config init | doctor | help | quit；\
         status/peers/invite/join/disconnect 需要引擎。"
    );
    loop {
        let input = prompt("p2p-net> ")?;
        match parse_config_mode(&input) {
            ConfigModeCommand::ConfigPath => {
                let _ = config_cmd::path(explicit);
            }
            ConfigModeCommand::ConfigShow => {
                let _ = config_cmd::show(explicit);
            }
            ConfigModeCommand::ConfigInit => {
                let _ = config_cmd::init(explicit);
            }
            ConfigModeCommand::Doctor => {
                let _ = doctor::run(explicit);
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

/// Parse one configuration-management line with the same command style as the
/// engine menu (English aliases and Chinese). Engine commands map to
/// [`ConfigModeCommand::NeedsEngine`] so the caller points at `sudo p2p-net`.
fn parse_config_mode(input: &str) -> ConfigModeCommand {
    let input = input.trim().to_lowercase();
    let mut parts = input.split_whitespace();
    let Some(head) = parts.next() else {
        return ConfigModeCommand::ConfigPath;
    };
    let rest: Vec<&str> = parts.collect();
    match head {
        "config" => match rest.as_slice() {
            [] | ["path"] => ConfigModeCommand::ConfigPath,
            ["show"] => ConfigModeCommand::ConfigShow,
            ["init"] => ConfigModeCommand::ConfigInit,
            _ => ConfigModeCommand::Unknown,
        },
        "doctor" | "诊断" if rest.is_empty() => ConfigModeCommand::Doctor,
        "help" | "h" | "?" | "帮助" if rest.is_empty() => ConfigModeCommand::Help,
        "quit" | "q" | "exit" | "退出" if rest.is_empty() => ConfigModeCommand::Quit,
        "status" | "s" | "状态" if rest.is_empty() => ConfigModeCommand::NeedsEngine("status"),
        "peers" | "peer" | "p" if rest.is_empty() => ConfigModeCommand::NeedsEngine("peers"),
        // These take arguments (`invite <IP>`, `disconnect <IP>|--all`), so any
        // remaining tokens are accepted and handled by the engine.
        "invite" | "create" | "c" | "创建" | "创建邀请" => {
            ConfigModeCommand::NeedsEngine("invite")
        }
        "join" | "j" | "加入" | "加入邀请" if rest.is_empty() => {
            ConfigModeCommand::NeedsEngine("join")
        }
        "disconnect" | "d" | "disconnect-all" | "disconnect_all" | "all" | "a" | "断开"
        | "断开peer" | "全部断开" => ConfigModeCommand::NeedsEngine("disconnect"),
        "run" if rest.is_empty() => ConfigModeCommand::NeedsEngine("run"),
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

fn session(
    config: Option<&NetworkConfig>,
    daemon: &mut Option<Child>,
    plan: StartupPlan,
    config_path: &Path,
    explicit: Option<&Path>,
) -> Result<ExitCode, Fatal> {
    // Run the one-shot pending action before the menu, so a first run sees
    // INVITE or REPLY/comparison code directly instead of another role prompt.
    // The pending file is consumed only when this action succeeds; on failure
    // it stays on disk for the next startup and the menu is still available.
    let had_pending = matches!(plan, StartupPlan::CreateInvite | StartupPlan::JoinInvite(_));
    let first = run_first_action(config, &plan);
    finish_pending(config_path, had_pending, &first);
    if let Err(error) = first {
        println!("错误: {error}");
        if matches!(plan, StartupPlan::JoinInvite(_)) {
            println!("提示：待办保留到下次启动；现在也可用 `join` 重新粘贴 INVITE 重试。");
        }
    }

    println!("已连接引擎。");
    // Printed exactly once at startup; `help` reprints it on demand.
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
        match handle_menu_action(action, config, daemon, explicit) {
            Ok(MenuOutcome::Continue) => {}
            Ok(MenuOutcome::Quit) => return Ok(ExitCode::SUCCESS),
            // A failed menu action must not end the session or stop the
            // engine; print the error and stay in the menu.
            Err(error) => println!("错误: {error}"),
        }
    }
}

/// Execute the first-run pending action on the already running engine.
///
/// A failure is returned to [`session`] so it can be printed and the menu can
/// still be entered; the engine is never torn down for a pairing failure.
fn run_first_action(config: Option<&NetworkConfig>, plan: &StartupPlan) -> Result<(), String> {
    match plan {
        StartupPlan::CreateInvite => {
            let config = require_config(config)?;
            println!("开始首次配对（创建邀请）…");
            pairing::pair_create(config)
        }
        StartupPlan::JoinInvite(invite) => {
            // Only the local identity is needed; the creator is registered from
            // the INVITE (ticket 020).
            require_config(config)?;
            println!("开始首次配对（加入邀请）…");
            pairing::pair_join(invite)
        }
        StartupPlan::Menu | StartupPlan::ConfigManagement | StartupPlan::GuideNoCallerConfig => {
            Ok(())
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
    explicit: Option<&Path>,
) -> Result<MenuOutcome, String> {
    match action {
        menu::MenuAction::Status => pairing::show_status()?,
        menu::MenuAction::Peers => pairing::show_peers()?,
        menu::MenuAction::Invite { peer } => {
            let config = require_config(config)?;
            match peer {
                // `invite <IP>` re-pairs with the named peer without allocating
                // a new address; bare `invite` allocates the next one (020).
                Some(peer) => pairing::pair_create_for(peer)?,
                None => pairing::pair_create(config)?,
            }
        }
        menu::MenuAction::Join => {
            // Only the local node's identity is needed; the creator is
            // registered from the INVITE itself (ticket 020).
            require_config(config)?;
            let invite = prompt("粘贴对方的 INVITE: ")?;
            pairing::pair_join(&invite)?;
        }
        menu::MenuAction::Disconnect { target } => match target {
            menu::DisconnectTarget::All => pairing::disconnect_all()?,
            menu::DisconnectTarget::Select => pairing::disconnect(require_config(config)?)?,
            menu::DisconnectTarget::Peer(peer) => pairing::disconnect_peer(peer)?,
        },
        menu::MenuAction::Doctor => {
            let _ = doctor::run(explicit);
        }
        menu::MenuAction::Config { action } => match action {
            menu::ConfigAction::Path => {
                let _ = config_cmd::path(explicit);
            }
            menu::ConfigAction::Show => {
                let _ = config_cmd::show(explicit);
            }
            menu::ConfigAction::Init => {
                let _ = config_cmd::init(explicit);
            }
        },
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
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn startup_attaches_when_a_socket_exists_and_spawns_only_as_root() {
        assert_eq!(plan_startup(true, 0), StartupAction::Attach);
        assert_eq!(plan_startup(true, 1000), StartupAction::Attach);
        assert_eq!(plan_startup(false, 0), StartupAction::Spawn);
        assert_eq!(plan_startup(false, 1000), StartupAction::ConfigOnly);
    }

    #[test]
    fn pending_actions_map_directly_to_the_first_action_without_a_role_prompt() {
        let invite = "p2pnet1:test-invite".to_string();

        // The creator marker becomes the invite action; the joining INVITE
        // becomes the join action. There is no second role-selection step.
        assert_eq!(
            plan_session(
                StartupAction::Spawn,
                true,
                Some(PendingAction::CreateInvite)
            ),
            StartupPlan::CreateInvite
        );
        assert_eq!(
            plan_session(
                StartupAction::Spawn,
                true,
                Some(PendingAction::JoinInvite(invite.clone()))
            ),
            StartupPlan::JoinInvite(invite.clone())
        );
        assert_eq!(
            plan_session(StartupAction::Spawn, true, None),
            StartupPlan::Menu
        );

        // Attaching to an existing engine consumes the same pending action and
        // never starts a second engine; with no pending it goes to the menu.
        assert_eq!(
            plan_session(
                StartupAction::Attach,
                true,
                Some(PendingAction::CreateInvite)
            ),
            StartupPlan::CreateInvite
        );
        assert_eq!(
            plan_session(
                StartupAction::Attach,
                false,
                Some(PendingAction::JoinInvite(invite.clone()))
            ),
            StartupPlan::JoinInvite(invite)
        );
        assert_eq!(
            plan_session(StartupAction::Attach, true, None),
            StartupPlan::Menu
        );
    }

    #[test]
    fn non_root_without_an_engine_enters_configuration_management() {
        for config_exists in [false, true] {
            assert_eq!(
                plan_session(StartupAction::ConfigOnly, config_exists, None),
                StartupPlan::ConfigManagement
            );
            // Pending actions need an engine; config-only mode never consumes
            // them, so they are still waiting for `sudo p2p-net`.
            assert_eq!(
                plan_session(
                    StartupAction::ConfigOnly,
                    config_exists,
                    Some(PendingAction::CreateInvite)
                ),
                StartupPlan::ConfigManagement
            );
        }
    }

    #[test]
    fn root_without_a_caller_config_only_gets_the_guide() {
        assert_eq!(
            plan_session(StartupAction::Spawn, false, None),
            StartupPlan::GuideNoCallerConfig
        );
        // Even a leftover pending file cannot make the guide path ask a role or
        // create a root config.
        assert_eq!(
            plan_session(
                StartupAction::Spawn,
                false,
                Some(PendingAction::CreateInvite)
            ),
            StartupPlan::GuideNoCallerConfig
        );
        assert!(GUIDE_NO_CALLER_CONFIG.contains("config init"));
        assert!(GUIDE_NO_CALLER_CONFIG.contains("sudo p2p-net"));
        assert!(!GUIDE_NO_CALLER_CONFIG.contains("/etc"));
        assert!(!GUIDE_NO_CALLER_CONFIG.contains("/root"));
    }

    #[test]
    fn first_action_failures_are_values_so_the_session_keeps_the_engine() {
        // With no config the pending actions fail as values, not by unwinding:
        // the caller prints the error and still enters the menu.
        assert!(run_first_action(None, &StartupPlan::CreateInvite)
            .expect_err("create needs a config")
            .contains("config init"));
        assert!(
            run_first_action(None, &StartupPlan::JoinInvite("invite".into()))
                .expect_err("join needs a config")
                .contains("config init")
        );

        for plan in [
            StartupPlan::Menu,
            StartupPlan::ConfigManagement,
            StartupPlan::GuideNoCallerConfig,
        ] {
            assert_eq!(run_first_action(None, &plan), Ok(()), "{plan:?}");
        }
    }

    fn temp_config_path(tag: &str) -> std::path::PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "p2p-net-019-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("p2p-net").join("config.toml")
    }

    #[test]
    fn pending_is_read_without_being_consumed_before_the_first_action() {
        let config_path = temp_config_path("read-only");
        pending::write_pending_join(&config_path, "p2pnet1:secret-invite", None)
            .expect("write pending invite");

        // Reading must not delete: a failed first action keeps the pending
        // action for the next `sudo p2p-net` (ticket 019).
        assert_eq!(
            read_pending_action(&config_path),
            Some(PendingAction::JoinInvite(
                "p2pnet1:secret-invite".to_string()
            ))
        );
        assert_eq!(
            read_pending_action(&config_path),
            Some(PendingAction::JoinInvite(
                "p2pnet1:secret-invite".to_string()
            )),
            "the pending action survives until the action succeeds"
        );

        let dir = config_path.parent().unwrap().parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pending_is_cleared_only_after_a_successful_first_action() {
        let config_path = temp_config_path("clear-on-success");
        pending::write_pending_join(&config_path, "p2pnet1:secret-invite", None)
            .expect("write pending invite");

        finish_pending(&config_path, true, &Err("join failed".to_string()));
        assert!(
            pending::read_pending(&config_path)
                .expect("read after failure")
                .is_some(),
            "a failed first action must keep the pending action"
        );

        finish_pending(&config_path, true, &Ok(()));
        assert_eq!(
            pending::read_pending(&config_path).expect("read after success"),
            None,
            "a successful first action consumes the pending action"
        );

        // Without a pending plan the helper is a no-op.
        finish_pending(&config_path, false, &Ok(()));
        assert_eq!(pending::read_pending(&config_path).expect("read"), None);

        let dir = config_path.parent().unwrap().parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_pending_is_warned_about_and_cleared() {
        let config_path = temp_config_path("corrupt");
        pending::write_pending_join(&config_path, "small", None).expect("write pending");
        let pending_path = pending::pending_paths(&config_path).join;
        std::fs::write(
            &pending_path,
            vec![b'a'; pending::MAX_PENDING_BYTES as usize + 1],
        )
        .expect("oversize pending");

        assert_eq!(read_pending_action(&config_path), None);
        assert_eq!(
            pending::read_pending(&config_path).expect("read after clearing"),
            None,
            "a corrupt pending file must not block the next startup"
        );

        let dir = config_path.parent().unwrap().parent().unwrap();
        let _ = std::fs::remove_dir_all(dir);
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
            parse_config_mode("peers"),
            ConfigModeCommand::NeedsEngine("peers")
        );
        assert_eq!(
            parse_config_mode("invite"),
            ConfigModeCommand::NeedsEngine("invite")
        );
        assert_eq!(
            parse_config_mode("invite 10.77.0.3"),
            ConfigModeCommand::NeedsEngine("invite")
        );
        assert_eq!(
            parse_config_mode("join"),
            ConfigModeCommand::NeedsEngine("join")
        );
        assert_eq!(
            parse_config_mode("disconnect --all"),
            ConfigModeCommand::NeedsEngine("disconnect")
        );
        assert_eq!(
            parse_config_mode("disconnect 10.77.0.3"),
            ConfigModeCommand::NeedsEngine("disconnect")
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
            menu::MenuAction::Invite { peer: None },
            menu::MenuAction::Join,
            menu::MenuAction::Disconnect {
                target: menu::DisconnectTarget::Select,
            },
        ] {
            let error = handle_menu_action(action.clone(), None, &mut daemon, None)
                .expect_err("config-requiring action fails without a config");
            assert!(error.contains("config init"), "{action:?}: {error}");
            assert!(daemon.is_none(), "no engine was spawned for {action:?}");
        }

        assert!(matches!(
            handle_menu_action(menu::MenuAction::Help, None, &mut daemon, None),
            Ok(MenuOutcome::Continue)
        ));
        assert!(matches!(
            handle_menu_action(menu::MenuAction::Quit, None, &mut daemon, None),
            Ok(MenuOutcome::Quit)
        ));
    }
}
