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
use net_core::reservation::ReserveMode;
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
/// text. Pasted config-stage credentials/receipts get a stage-specific hint
/// instead of an echo; normal typos are echoed; sensitive/long input is not
/// (tickets 030/036).
pub(crate) fn unknown_command_message(input: &str) -> String {
    let text = input.trim();
    if text.starts_with("p2pjoin1:") {
        return "未知命令（已隐藏入网凭证）。这是加入方使用的短入网凭证：请运行 `p2p-net config init` 并选择 2（加入方）后粘贴。".to_string();
    }
    if text.starts_with("p2pack1:") {
        return "未知命令（已隐藏回执）。这是加入方回传的回执：请运行 `reserve ack <回执>`（或先 `reserve ack` 再粘贴）。".to_string();
    }
    if is_sensitive_input(text) {
        return "未知命令（已隐藏凭证/配对文本；输入 help 查看帮助）".to_string();
    }
    if text.eq_ignore_ascii_case("ack") {
        return "未知命令：ack。确认回执请运行 `reserve ack`（或 `reserve ack <回执>`）。"
            .to_string();
    }
    let head = text.split_whitespace().next().unwrap_or_default();
    if head.eq_ignore_ascii_case("reserve") {
        return format!(
            "未知命令：{text}。用法：`{}`（输入 help 查看帮助）",
            RESERVE_USAGE
        );
    }
    format!("未知命令：{text}（输入 help 查看帮助）")
}

/// The documented `reserve` forms, shared by help and error guidance.
const RESERVE_USAGE: &str = "reserve | reserve new | reserve ack [<回执>] | reserve list | \
     reserve cancel <IP> | reserve forget <邀请方> <IP> [--yes]";

fn is_sensitive_input(input: &str) -> bool {
    let text = input.trim();
    // Ticket 036: only a full credential/receipt/INVITE pasted as the whole
    // command is masked here (the stage-specific checks above handle the two
    // config prefixes). A long line is masked as before. A line that merely
    // contains a prefix is not treated as a credential.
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
        "可用命令（可直接输入，无需 config 前缀）：path | show | init | set-address <ADDR> | \
         doctor | help | quit；也兼容 config path/show/init/set-address。"
    );
    println!(
        "配置阶段预留：reserve | reserve new | reserve ack [<回执>] | reserve list；\
         离线预留仅限初始 10.77.0.1 且尚无 peer。"
    );
    println!("需要引擎的命令（status/peers/peers rename/disconnect 以及 reserve cancel/forget）请先启动引擎。");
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
            ConfigModeCommand::ReserveCreate { mode } => {
                let _ = config_cmd::reserve_offline(resolved, mode);
            }
            ConfigModeCommand::ReserveAck(receipt) => {
                let receipt = match receipt {
                    Some(receipt) => receipt,
                    None => {
                        let input = prompt("粘贴加入方回传的 p2pack1: 回执（直接回车取消）: ")?;
                        // Empty line, EOF (`prompt` returns `q`) and an explicit
                        // `q` all cancel without writing.
                        if is_cancel_input(&input) {
                            println!("已取消，未确认任何回执。");
                            continue;
                        }
                        input
                    }
                };
                let _ = config_cmd::reserve_ack_offline(resolved, &receipt);
            }
            ConfigModeCommand::ReserveList => {
                let _ = config_cmd::reserve_list_offline(resolved);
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
#[derive(Debug, Clone, PartialEq, Eq)]
enum ConfigModeCommand {
    ConfigPath,
    ConfigShow,
    ConfigInit,
    ConfigSetAddress(VirtualIp),
    /// `config set-address` with a missing or unparsable address.
    ConfigSetAddressInvalid,
    /// `reserve` (bare) or `reserve new`: offline `Offered` credential
    /// generation for the initial `.1` bootstrap (tickets 035/036).
    ReserveCreate {
        mode: ReserveMode,
    },
    /// `reserve ack [<RECEIPT>]`: offline receipt validation. `None` prompts.
    ReserveAck(Option<String>),
    /// `reserve list`: show the persisted reservation book without an engine.
    ReserveList,
    Doctor,
    Help,
    Quit,
    NeedsEngine(&'static str),
    Unknown,
}

/// Parse one configuration-management line with the same command style as the
/// engine menu (English aliases and Chinese). Engine commands map to
/// [`ConfigModeCommand::NeedsEngine`] so the caller points at `sudo p2p-net`.
///
/// Ticket 036 exposes the direct `path`/`show`/`init`/`set-address` forms while
/// keeping the `config ...` aliases. Only the command words are lowercased so
/// an inline `reserve ack <receipt>` is preserved verbatim.
fn parse_config_mode(input: &str) -> ConfigModeCommand {
    let trimmed = input.trim();
    let mut parts = trimmed.split_whitespace();
    let Some(head) = parts.next() else {
        return ConfigModeCommand::ConfigPath;
    };
    let rest_original: Vec<&str> = parts.collect();
    let rest_lower: Vec<String> = rest_original
        .iter()
        .map(|part| part.to_lowercase())
        .collect();
    let rest: Vec<&str> = rest_lower.iter().map(String::as_str).collect();
    match head.to_lowercase().as_str() {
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
        "path" if rest.is_empty() => ConfigModeCommand::ConfigPath,
        "show" if rest.is_empty() => ConfigModeCommand::ConfigShow,
        "init" if rest.is_empty() => ConfigModeCommand::ConfigInit,
        "set-address" => match rest.as_slice() {
            [address] => address
                .parse()
                .map(ConfigModeCommand::ConfigSetAddress)
                .unwrap_or(ConfigModeCommand::ConfigSetAddressInvalid),
            _ => ConfigModeCommand::ConfigSetAddressInvalid,
        },
        "doctor" | "诊断" if rest.is_empty() => ConfigModeCommand::Doctor,
        "help" | "h" | "?" | "帮助" if rest.is_empty() => ConfigModeCommand::Help,
        "quit" | "q" | "exit" | "退出" if rest.is_empty() => ConfigModeCommand::Quit,
        "status" | "s" | "状态" if rest.is_empty() => ConfigModeCommand::NeedsEngine("status"),
        "peers" | "peer" | "p" => {
            if rest.is_empty() {
                ConfigModeCommand::NeedsEngine("peers")
            } else if rest
                .first()
                .is_some_and(|token| token.eq_ignore_ascii_case("rename"))
            {
                ConfigModeCommand::NeedsEngine("peers rename")
            } else {
                ConfigModeCommand::Unknown
            }
        }
        // These take arguments (`invite <IP>`, `disconnect <IP>|--all`), so any
        // remaining tokens are accepted and handled by the engine.
        "invite" | "create" | "c" | "创建" | "创建邀请" => {
            ConfigModeCommand::NeedsEngine("invite")
        }
        "join" | "j" | "加入" | "加入邀请" if rest.is_empty() => {
            ConfigModeCommand::NeedsEngine("join")
        }
        "reserve" => parse_config_reserve(&rest_original),
        "disconnect" | "d" | "disconnect-all" | "disconnect_all" | "all" | "a" | "断开"
        | "断开peer" | "全部断开" => ConfigModeCommand::NeedsEngine("disconnect"),
        "run" if rest.is_empty() => ConfigModeCommand::NeedsEngine("run"),
        _ => ConfigModeCommand::Unknown,
    }
}

/// Config-mode `reserve` forms. Cancel/forget still need the engine; the
/// offline path covers create/new/ack/list only (ticket 035 scheme A).
///
/// The grammar itself is shared with the engine menu
/// ([`menu::parse_reserve_args`]) so the two parsers cannot drift (ticket 036).
fn parse_config_reserve(rest: &[&str]) -> ConfigModeCommand {
    match menu::parse_reserve_args(rest) {
        Some(menu::ParsedReserve::Create) => ConfigModeCommand::ReserveCreate {
            mode: ReserveMode::Bare,
        },
        Some(menu::ParsedReserve::New) => ConfigModeCommand::ReserveCreate {
            mode: ReserveMode::New,
        },
        Some(menu::ParsedReserve::List) => ConfigModeCommand::ReserveList,
        Some(menu::ParsedReserve::Ack(receipt)) => ConfigModeCommand::ReserveAck(receipt),
        Some(menu::ParsedReserve::Cancel(_)) => ConfigModeCommand::NeedsEngine("reserve cancel"),
        Some(menu::ParsedReserve::Forget { .. }) => {
            ConfigModeCommand::NeedsEngine("reserve forget")
        }
        // Keep pointing malformed cancel/forget forms at the engine, as the
        // engine owns argument validation for them.
        None => match rest.first().map(|token| token.to_ascii_lowercase()) {
            Some(first) if first == "cancel" => ConfigModeCommand::NeedsEngine("reserve cancel"),
            Some(first) if first == "forget" => ConfigModeCommand::NeedsEngine("reserve forget"),
            _ => ConfigModeCommand::Unknown,
        },
    }
}

fn print_config_mode_help(resolved: &ResolvedConfigPath) {
    println!("配置管理命令（可直接输入，无需 config 前缀）：");
    println!("  path                         显示当前配置路径与来源");
    println!("  show                         显示配置内容（不含凭证/回执）");
    println!("  init                         选择邀请方/加入方并生成本机配置");
    println!("  set-address <ADDR>           尚未加入时纠正本机地址");
    println!("  reserve                      初始 .1 且无 peer 时离线生成短入网凭证（无需 root）");
    println!("  reserve new                  本机已有活跃本地预留时显式为另一个加入方新建");
    println!("  reserve ack [<回执>]         交互粘贴或内联校验回执（保留原始大小写）");
    println!("  reserve list                 列出本机/远程预留与状态");
    println!("  reserve cancel/forget        需要引擎");
    println!("  doctor                       诊断 TUN、权限、配置与控制 socket");
    println!("  help                         显示本帮助");
    println!("  quit                         退出");
    println!("兼容别名：config path | config show | config init | config set-address <ADDR>。");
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
        menu::MenuAction::PeersRename { target, label } => pairing::rename_peer(&target, label)?,
        menu::MenuAction::Invite { target } => {
            if let Some(mismatch) = mismatch {
                return Err(mismatch.refusal());
            }
            // The engine owns allocation; the CLI still requires a caller
            // config so the menu gives the same guidance as other actions.
            require_config(config, resolved)?;
            match target {
                // `invite <IP|名称>` reuses a configured peer or active local
                // reservation; bare `invite` reuses the sole acknowledged
                // reservation. Neither allocates a new address (ticket 034).
                Some(target) => pairing::pair_create_for_target(&target)?,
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
        menu::MenuAction::Wizard => {
            if let Some(mismatch) = mismatch {
                return Err(mismatch.refusal());
            }
            require_config(config, resolved)?;
            pairing::invite_wizard()?;
        }
        menu::MenuAction::Reserve { action } => {
            if let Some(mismatch) = mismatch {
                return Err(mismatch.refusal());
            }
            match action {
                menu::ReserveAction::Create => pairing::reserve_create(ReserveMode::Bare)?,
                menu::ReserveAction::New => pairing::reserve_create(ReserveMode::New)?,
                menu::ReserveAction::Ack { receipt } => pairing::reserve_ack(receipt)?,
                menu::ReserveAction::List => pairing::show_reservations()?,
                menu::ReserveAction::Cancel { peer } => pairing::reserve_cancel(peer)?,
                menu::ReserveAction::Forget { inviter, peer, yes } => {
                    pairing::reserve_forget(inviter, peer, yes)?
                }
            }
        }
        menu::MenuAction::Disconnect { target } => match target {
            menu::DisconnectTarget::All => pairing::disconnect_all()?,
            menu::DisconnectTarget::Select => pairing::disconnect()?,
            menu::DisconnectTarget::Peer(target) => pairing::disconnect_target(&target)?,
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

/// Empty line, EOF (`prompt` returns `q`) and `q`/`quit`/`exit` cancel.
fn is_cancel_input(input: &str) -> bool {
    matches!(
        input.trim().to_lowercase().as_str(),
        "" | "q" | "quit" | "exit"
    )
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
        assert!(message.contains("config init"), "{message}");
        assert!(message.contains("选择 2"), "{message}");
        assert!(!message.contains("p2pjoin1"), "{message}");
        assert!(!message.contains("AAAA"), "{message}");

        let receipt = "p2pack1:AbCdEf123";
        let message = unknown_command_message(receipt);
        assert!(message.contains("已隐藏"), "{message}");
        assert!(message.contains("reserve ack <回执>"), "{message}");
        assert!(!message.contains("p2pack1"), "{message}");
        assert!(!message.contains("AbCdEf"), "{message}");

        let invite = "p2pnet1:SECRET";
        let message = unknown_command_message(invite);
        assert!(message.contains("已隐藏"), "{message}");
        assert!(!message.contains("SECRET"), "{message}");

        let long = "x".repeat(MAX_ECHO_CHARS + 1);
        assert!(!unknown_command_message(&long).contains(&long));

        let message = unknown_command_message("ack");
        assert!(message.contains("reserve ack"), "{message}");

        // A malformed `reserve` form gets the usage (ticket 036). Only a full
        // credential/receipt pasted as the command is treated as sensitive;
        // merely embedding a prefix in a longer typo does not redact the line.
        let usage = unknown_command_message("reserve ack p2pack1:AbC extra");
        assert!(usage.contains("用法"), "{usage}");
        assert!(usage.contains("reserve ack"), "{usage}");

        assert_eq!(
            unknown_command_message("frobnicate"),
            "未知命令：frobnicate（输入 help 查看帮助）"
        );
        let usage = unknown_command_message("reserve cancel");
        assert!(usage.contains("用法"), "{usage}");
        assert!(usage.contains("reserve new"), "{usage}");
        assert!(usage.contains("reserve list"), "{usage}");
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
        // Ticket 036: the direct forms work without the `config` prefix.
        assert_eq!(parse_config_mode("path"), ConfigModeCommand::ConfigPath);
        assert_eq!(parse_config_mode("show"), ConfigModeCommand::ConfigShow);
        assert_eq!(parse_config_mode("init"), ConfigModeCommand::ConfigInit);
        assert_eq!(
            parse_config_mode("set-address 10.77.0.4"),
            ConfigModeCommand::ConfigSetAddress("10.77.0.4".parse().unwrap())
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
            ConfigModeCommand::ReserveCreate {
                mode: ReserveMode::Bare
            }
        );
        assert_eq!(
            parse_config_mode("RESERVE NEW"),
            ConfigModeCommand::ReserveCreate {
                mode: ReserveMode::New
            }
        );
        assert_eq!(
            parse_config_mode("reserve ack"),
            ConfigModeCommand::ReserveAck(None)
        );
        assert_eq!(
            parse_config_mode("reserve ack p2pack1:AbCdEf"),
            ConfigModeCommand::ReserveAck(Some("p2pack1:AbCdEf".to_string())),
            "the inline receipt must keep its original case"
        );
        assert_eq!(
            parse_config_mode("reserve list"),
            ConfigModeCommand::ReserveList
        );
        assert_eq!(
            parse_config_mode("reserve cancel 10.77.0.3"),
            ConfigModeCommand::NeedsEngine("reserve cancel")
        );
        assert_eq!(
            parse_config_mode("reserve forget 10.77.0.1 10.77.0.3"),
            ConfigModeCommand::NeedsEngine("reserve forget")
        );
        assert_eq!(
            parse_config_mode("reserve ack extra extra"),
            ConfigModeCommand::Unknown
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
            menu::MenuAction::Invite { target: None },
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

        // Ticket 041: bare `disconnect` reads the engine's live snapshot and
        // no longer depends on the CLI startup config, so it is not in this
        // config-requiring list.
        for action in [
            menu::MenuAction::Invite { target: None },
            menu::MenuAction::Join,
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
