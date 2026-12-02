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
use std::path::{Path, PathBuf};
use std::process::{Child, ExitCode};

use net_core::config::{NetworkConfig, VirtualIp};
use net_core::config_path::{self, ResolvedConfigPath};
use net_core::sys::effective_uid;

use crate::config_cmd;
use crate::doctor;
use crate::labels::config_source_zh;

/// Exit code for local usage/config errors.
const EXIT_USAGE: u8 = 2;

/// Hint printed if the engine spawn path is reached without root (it should
/// not be: `plan_startup` only chooses `Spawn` for root).
const NON_ROOT_HINT: &str = "启动引擎需要 root（TUN 需要 CAP_NET_ADMIN）。请使用 `sudo p2p-net`。";

/// Maximum length echoed back for an unknown command. Credentials and pairing
/// texts are longer (or prefixed), so they are masked instead (ticket 030).
const MAX_ECHO_CHARS: usize = 80;

/// Format an unknown-command message without leaking credentials or pairing
/// text. Normal typos are echoed; sensitive/long input is not (ticket 030).
pub(crate) fn unknown_command_message(input: &str) -> String {
    if is_sensitive_input(input) {
        "未知命令（已隐藏凭证/配对文本；输入 help 查看帮助）".to_string()
    } else {
        format!("未知命令：{input}（输入 help 查看帮助）")
    }
}

fn is_sensitive_input(input: &str) -> bool {
    let text = input.trim();
    ["p2pjoin1:", "p2pack1:", "p2pnet1:"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
        || text.chars().count() > MAX_ECHO_CHARS
}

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

/// The concrete first step for this process (ticket 026, SPEC §11.1).
#[derive(Debug, Clone, PartialEq, Eq)]
enum StartupPlan {
    /// `sudo p2p-net` without a caller config: print guidance and exit.
    GuideNoCallerConfig,
    /// Enter root-less configuration management.
    ConfigManagement,
    /// Go straight to the command menu; startup never allocates an address or
    /// prints an INVITE (ticket 026).
    Menu,
}

/// Decide the first step from the startup action and config existence.
///
/// There is no one-shot pending action any more: `sudo p2p-net` always opens
/// the command menu, where the user chooses `invite` or `join`.
fn plan_session(action: StartupAction, config_exists: bool) -> StartupPlan {
    match action {
        StartupAction::ConfigOnly => StartupPlan::ConfigManagement,
        StartupAction::Spawn if !config_exists => StartupPlan::GuideNoCallerConfig,
        StartupAction::Attach | StartupAction::Spawn => StartupPlan::Menu,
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
        return config_mode(&resolved, explicit);
    }
    if action == StartupAction::Spawn && !config_exists {
        // SPEC §11.1(5): with no caller config, print only the guidance; do
        // not create root/`/etc` config and do not ask for a role. An explicit
        // path/env target is reported differently from the caller's XDG path.
        println!("{}", config_cmd::missing_config_guidance(&resolved));
        return Ok(ExitCode::SUCCESS);
    }
    print_config_header(&resolved);

    match action {
        StartupAction::ConfigOnly => unreachable!("handled above"),
        StartupAction::Attach => {
            let config = load_optional_config(&resolved.path)?;
            let mismatch = engine_config_mismatch(&resolved.path);
            if let Some(mismatch) = &mismatch {
                println!("{}", mismatch.warning());
            }
            let plan = plan_session(action, config_exists);
            let mut daemon = None;
            session(
                config.as_ref(),
                &mut daemon,
                plan,
                &resolved,
                explicit,
                mismatch.as_ref(),
            )
        }
        StartupAction::Spawn => {
            let config = init::load_valid_config(&resolved.path)?;
            println!("未发现运行中的引擎，正在启动…");
            let mut daemon = Some(daemon::spawn_daemon(&resolved.path)?);
            let plan = plan_session(action, config_exists);
            let result = session(Some(&config), &mut daemon, plan, &resolved, explicit, None);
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

/// Print `配置: <path>（<source>）` (SPEC §11.2).
fn print_config_header(resolved: &ResolvedConfigPath) {
    println!(
        "配置: {}（{}）",
        config_cmd::absolute_path(&resolved.path).display(),
        config_source_zh(resolved.source)
    );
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
fn config_mode(resolved: &ResolvedConfigPath, explicit: Option<&Path>) -> Result<ExitCode, Fatal> {
    println!(
        "未发现运行中的引擎；启动引擎需要 root，请使用 `{}`。",
        config_cmd::start_command(resolved)
    );
    println!("已进入配置管理模式（无需 root）。");
    println!(
        "可用命令：config path | config show | config init | config set-address <ADDR> | \
         reserve | reserve ack | doctor | help | quit；\
         status/peers/invite/join/disconnect 需要引擎。\
         离线 reserve 仅限初始 10.77.0.1 且尚无 peer。"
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
                let _ = config_cmd::init(explicit, None);
            }
            ConfigModeCommand::ConfigSetAddress(address) => {
                let _ = config_cmd::set_address(explicit, address);
            }
            ConfigModeCommand::ConfigSetAddressInvalid => {
                println!("地址无效：请提供 10.77.0.0/24 子网内的主机地址（.2–.254）。");
            }
            ConfigModeCommand::ReserveCreate => {
                let _ = config_cmd::reserve_offline(resolved);
            }
            ConfigModeCommand::ReserveAck => {
                let receipt = prompt("粘贴加入方回传的 p2pack1: 回执（直接回车取消）: ")?;
                // Empty line, EOF (`prompt` returns `q`) and an explicit `q`
                // all cancel without writing.
                if receipt.is_empty()
                    || matches!(receipt.to_lowercase().as_str(), "q" | "quit" | "exit")
                {
                    println!("已取消，未确认任何回执。");
                } else {
                    let _ = config_cmd::reserve_ack_offline(resolved, &receipt);
                }
            }
            ConfigModeCommand::Doctor => {
                let _ = doctor::run(explicit);
            }
            ConfigModeCommand::Help => print_config_mode_help(resolved),
            ConfigModeCommand::Quit => return Ok(ExitCode::SUCCESS),
            ConfigModeCommand::NeedsEngine(command) => {
                println!(
                    "`{command}` 需要运行中的引擎：请使用 `{}` 启动引擎。",
                    config_cmd::start_command(resolved)
                );
            }
            ConfigModeCommand::Unknown => {
                println!("{}", unknown_command_message(&input));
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
    ConfigSetAddress(VirtualIp),
    /// `config set-address` with a missing or unparsable address.
    ConfigSetAddressInvalid,
    /// `reserve`: offline `Offered` credential generation for the initial
    /// `.1` bootstrap (ticket 035).
    ReserveCreate,
    /// `reserve ack`: offline receipt validation, still initial `.1` only.
    ReserveAck,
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
            ["set-address", address] => address
                .parse()
                .map(ConfigModeCommand::ConfigSetAddress)
                .unwrap_or(ConfigModeCommand::ConfigSetAddressInvalid),
            ["set-address"] => ConfigModeCommand::ConfigSetAddressInvalid,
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
        "reserve" => match rest.as_slice() {
            // Ticket 035: the initial .1 bootstrap can generate the first
            // credential offline; ticket 036 owns the full reserve syntax.
            [] => ConfigModeCommand::ReserveCreate,
            ["ack"] => ConfigModeCommand::ReserveAck,
            _ => ConfigModeCommand::NeedsEngine("reserve"),
        },
        "disconnect" | "d" | "disconnect-all" | "disconnect_all" | "all" | "a" | "断开"
        | "断开peer" | "全部断开" => ConfigModeCommand::NeedsEngine("disconnect"),
        "run" if rest.is_empty() => ConfigModeCommand::NeedsEngine("run"),
        _ => ConfigModeCommand::Unknown,
    }
}

fn print_config_mode_help(resolved: &ResolvedConfigPath) {
    println!("配置管理命令：");
    println!("  config path                  显示当前配置路径与来源");
    println!("  config show                  显示配置内容（不含 INVITE/REPLY）");
    println!("  config init                  选择邀请方/加入方并生成本机配置");
    println!("  config set-address <ADDR>    尚未加入时纠正本机地址");
    println!("  reserve                      初始 .1 且无 peer 时离线生成短入网凭证（无需 root）");
    println!("  reserve ack                  粘贴回执，离线推进到半确认（同样仅初始 .1）");
    println!("  其余 reserve cancel/forget   需要引擎");
    println!("  doctor                       诊断 TUN、权限、配置与控制 socket");
    println!("  help          显示本帮助");
    println!("  quit          退出");
    println!(
        "需要引擎的命令请用 `{}` 启动。",
        config_cmd::start_command(resolved)
    );
}

/// A live engine that was launched with a different configuration file.
///
/// Pairing operations are refused so the CLI never mixes the engine's address
/// book with a different requested config (ticket 032).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigMismatch {
    engine: PathBuf,
    requested: PathBuf,
}

impl ConfigMismatch {
    fn warning(&self) -> String {
        format!(
            "警告：引擎使用的是 {}，但本次请求的是 {}。为避免混用配置，已禁用 invite/join；\
             请退出后用正确的 --config 重新启动，或附着到同一配置的引擎。",
            config_cmd::absolute_path(&self.engine).display(),
            config_cmd::absolute_path(&self.requested).display()
        )
    }

    fn refusal(&self) -> String {
        format!(
            "配置不一致：引擎实际使用 {}，本次请求 {}；已禁用配对操作。\
             请退出后用正确的 --config 重新启动，或附着到同一配置的引擎。",
            config_cmd::absolute_path(&self.engine).display(),
            config_cmd::absolute_path(&self.requested).display()
        )
    }
}

/// Attach-time validation: query the engine's `config_path` and compare it
/// with the requested path after canonicalization. `None` when the engine did
/// not report a path, the query failed, or the paths match.
fn engine_config_mismatch(requested: &Path) -> Option<ConfigMismatch> {
    let snapshot = pairing::fetch_snapshot().ok()?;
    let engine = snapshot.config_path?;
    (!same_config_path(&engine, requested)).then(|| ConfigMismatch {
        engine,
        requested: requested.to_path_buf(),
    })
}

/// Compare two config paths after canonicalization; a path that cannot be
/// canonicalized falls back to its absolute form (for example if it vanished).
fn same_config_path(left: &Path, right: &Path) -> bool {
    canonical_or_absolute(left) == canonical_or_absolute(right)
}

fn canonical_or_absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| config_cmd::absolute_path(path))
}

fn session(
    config: Option<&NetworkConfig>,
    daemon: &mut Option<Child>,
    plan: StartupPlan,
    resolved: &ResolvedConfigPath,
    explicit: Option<&Path>,
    mismatch: Option<&ConfigMismatch>,
) -> Result<ExitCode, Fatal> {
    // Ticket 026: startup never allocates an address or prints an INVITE. The
    // user picks `invite` or `join` from the menu after the engine is up.
    debug_assert!(matches!(
        plan,
        StartupPlan::Menu | StartupPlan::ConfigManagement | StartupPlan::GuideNoCallerConfig
    ));

    println!("已连接引擎。");
    // Printed exactly once at startup; `help` reprints it on demand.
    menu::print_menu();
    if let Err(error) = pairing::show_status() {
        println!("错误: {error}");
    }

    loop {
        let input = prompt("p2p-net> ")?;
        let Some(action) = menu::parse_menu(&input) else {
            println!("{}", unknown_command_message(&input));
            continue;
        };
        match handle_menu_action(action, config, daemon, resolved, explicit, mismatch) {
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
    resolved: &ResolvedConfigPath,
    explicit: Option<&Path>,
    mismatch: Option<&ConfigMismatch>,
) -> Result<MenuOutcome, String> {
    match action {
        menu::MenuAction::Status => pairing::show_status()?,
        menu::MenuAction::Peers => pairing::show_peers()?,
        menu::MenuAction::Invite { peer } => {
            if let Some(mismatch) = mismatch {
                return Err(mismatch.refusal());
            }
            // The engine owns allocation; the CLI still requires a caller
            // config so the menu gives the same guidance as other actions.
            require_config(config, resolved)?;
            match peer {
                // `invite <IP>` reuses a configured peer or active local
                // reservation; bare `invite` reuses the sole acknowledged
                // reservation. Neither allocates a new address (ticket 034).
                Some(peer) => pairing::pair_create_for(peer)?,
                None => pairing::pair_create()?,
            }
        }
        menu::MenuAction::Join => {
            if let Some(mismatch) = mismatch {
                return Err(mismatch.refusal());
            }
            // Ticket 026: paste the INVITE exactly once; the engine imports
            // the roster after validating the assigned address.
            let config = require_config(config, resolved)?;
            let invite = prompt("粘贴对方的 INVITE: ")?;
            pairing::pair_join(config, &invite)?;
        }
        menu::MenuAction::Reserve { action } => {
            if let Some(mismatch) = mismatch {
                return Err(mismatch.refusal());
            }
            match action {
                menu::ReserveAction::Create => pairing::reserve_create()?,
                menu::ReserveAction::Ack => pairing::reserve_ack()?,
                menu::ReserveAction::Cancel { peer } => pairing::reserve_cancel(peer)?,
                menu::ReserveAction::Forget { inviter, peer } => {
                    pairing::reserve_forget(inviter, peer)?
                }
            }
        }
        menu::MenuAction::Disconnect { target } => match target {
            menu::DisconnectTarget::All => pairing::disconnect_all()?,
            menu::DisconnectTarget::Select => {
                pairing::disconnect(require_config(config, resolved)?)?
            }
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
                let _ = config_cmd::init(explicit, None);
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

fn require_config<'a>(
    config: Option<&'a NetworkConfig>,
    resolved: &ResolvedConfigPath,
) -> Result<&'a NetworkConfig, String> {
    config.ok_or_else(|| {
        format!(
            "未找到配置，无法执行该操作；请先以普通用户运行 `{}`，再用 `{}` 启动引擎。",
            config_cmd::init_command(resolved),
            config_cmd::start_command(resolved)
        )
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
    fn startup_goes_straight_to_the_menu_without_allocating_or_prompting() {
        // Ticket 026: there is no one-shot pending action. With a config the
        // engine session starts at the command menu; `invite`/`join` do the
        // work only when the user asks.
        assert_eq!(plan_session(StartupAction::Spawn, true), StartupPlan::Menu);
        assert_eq!(plan_session(StartupAction::Attach, true), StartupPlan::Menu);
    }

    #[test]
    fn non_root_without_an_engine_enters_configuration_management() {
        for config_exists in [false, true] {
            assert_eq!(
                plan_session(StartupAction::ConfigOnly, config_exists),
                StartupPlan::ConfigManagement
            );
        }
    }

    fn resolved_for_test(
        source: net_core::config_path::ConfigSource,
        path: &str,
    ) -> ResolvedConfigPath {
        let path = std::path::PathBuf::from(path);
        ResolvedConfigPath {
            requested: path.clone(),
            path,
            source,
            directory: false,
        }
    }

    #[test]
    fn root_without_a_caller_config_only_gets_the_guide() {
        assert_eq!(
            plan_session(StartupAction::Spawn, false),
            StartupPlan::GuideNoCallerConfig
        );
        let guide = config_cmd::missing_config_guidance(&resolved_for_test(
            net_core::config_path::ConfigSource::SudoCaller,
            "/home/alice/.config/p2p-net/config.toml",
        ));
        assert!(guide.contains("config init"), "{guide}");
        assert!(guide.contains("sudo "), "{guide}");
        assert!(!guide.contains("/etc"), "{guide}");
        assert!(!guide.contains("/root"), "{guide}");
    }

    #[test]
    fn unknown_commands_hide_credentials_and_pairing_text() {
        let credential = format!("p2pjoin1:{}", "A".repeat(60));
        let message = unknown_command_message(&credential);
        assert!(message.contains("已隐藏"), "{message}");
        assert!(!message.contains("p2pjoin1"), "{message}");
        assert!(!message.contains("AAAA"), "{message}");

        let invite = "p2pnet1:SECRET";
        assert!(!unknown_command_message(invite).contains("SECRET"));

        let long = "x".repeat(MAX_ECHO_CHARS + 1);
        assert!(!unknown_command_message(&long).contains(&long));

        assert_eq!(
            unknown_command_message("frobnicate"),
            "未知命令：frobnicate（输入 help 查看帮助）"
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
        assert_eq!(
            parse_config_mode("config set-address 10.77.0.3"),
            ConfigModeCommand::ConfigSetAddress("10.77.0.3".parse().unwrap())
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
            parse_config_mode("reserve"),
            ConfigModeCommand::ReserveCreate
        );
        assert_eq!(
            parse_config_mode("reserve ack"),
            ConfigModeCommand::ReserveAck
        );
        // cancel/forget/inline receipts still need the engine in this ticket;
        // ticket 036 owns the full reserve syntax consolidation.
        assert_eq!(
            parse_config_mode("reserve cancel 10.77.0.3"),
            ConfigModeCommand::NeedsEngine("reserve")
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
        assert_eq!(
            parse_config_mode("config set-address nope"),
            ConfigModeCommand::ConfigSetAddressInvalid
        );
        assert_eq!(
            parse_config_mode("config set-address"),
            ConfigModeCommand::ConfigSetAddressInvalid
        );
        assert_eq!(
            parse_config_mode("config set-address 10.77.0.300"),
            ConfigModeCommand::ConfigSetAddressInvalid
        );
    }

    #[test]
    fn config_path_comparison_canonicalizes_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!(
            "p2p-net-config-match-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("config.toml");
        std::fs::write(&file, "").expect("write config");
        let link = dir.join("link.toml");
        symlink(&file, &link).expect("create symlink");
        let other = dir.join("other.toml");
        std::fs::write(&other, "").expect("write other");

        assert!(
            same_config_path(&file, &link),
            "a symlink and its target are the same configuration"
        );
        assert!(
            same_config_path(&file, &dir.join(".").join("config.toml")),
            "canonicalization removes dot components"
        );
        assert!(!same_config_path(&file, &other));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mismatched_engine_config_refuses_invite_and_join() {
        let resolved = resolved_for_test(
            net_core::config_path::ConfigSource::Explicit,
            "/srv/requested/config.toml",
        );
        let config = net_core::config_init::config_for_creator();
        let mismatch = ConfigMismatch {
            engine: PathBuf::from("/srv/engine/config.toml"),
            requested: PathBuf::from("/srv/requested/config.toml"),
        };
        let mut daemon = None;

        for action in [
            menu::MenuAction::Invite { peer: None },
            menu::MenuAction::Join,
            menu::MenuAction::Reserve {
                action: menu::ReserveAction::Create,
            },
        ] {
            let error = handle_menu_action(
                action.clone(),
                Some(&config),
                &mut daemon,
                &resolved,
                None,
                Some(&mismatch),
            )
            .expect_err("pairing is refused on a config mismatch");
            assert!(
                error.contains("/srv/engine/config.toml"),
                "{action:?}: {error}"
            );
            assert!(
                error.contains("/srv/requested/config.toml"),
                "{action:?}: {error}"
            );
            assert!(error.contains("禁用配对操作"), "{action:?}: {error}");
        }
        assert!(daemon.is_none(), "no engine may be spawned");
    }

    #[test]
    fn mismatch_warning_names_both_paths() {
        let warning = ConfigMismatch {
            engine: PathBuf::from("/srv/engine/config.toml"),
            requested: PathBuf::from("/srv/requested/config.toml"),
        }
        .warning();
        assert!(
            warning.contains("引擎使用的是 /srv/engine/config.toml"),
            "{warning}"
        );
        assert!(
            warning.contains("本次请求的是 /srv/requested/config.toml"),
            "{warning}"
        );
        assert!(warning.contains("禁用 invite/join"), "{warning}");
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
        let resolved = resolved_for_test(
            net_core::config_path::ConfigSource::SudoCaller,
            "/home/alice/.config/p2p-net/config.toml",
        );

        for action in [
            menu::MenuAction::Invite { peer: None },
            menu::MenuAction::Join,
            menu::MenuAction::Disconnect {
                target: menu::DisconnectTarget::Select,
            },
        ] {
            let error =
                handle_menu_action(action.clone(), None, &mut daemon, &resolved, None, None)
                    .expect_err("config-requiring action fails without a config");
            assert!(error.contains("config init"), "{action:?}: {error}");
            assert!(daemon.is_none(), "no engine was spawned for {action:?}");
        }

        assert!(matches!(
            handle_menu_action(
                menu::MenuAction::Help,
                None,
                &mut daemon,
                &resolved,
                None,
                None
            ),
            Ok(MenuOutcome::Continue)
        ));
        assert!(matches!(
            handle_menu_action(
                menu::MenuAction::Quit,
                None,
                &mut daemon,
                &resolved,
                None,
                None
            ),
            Ok(MenuOutcome::Quit)
        ));
    }
}
