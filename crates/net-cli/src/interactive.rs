//! 无子命令交互式 CLI（ticket 012；配置生成对接 ticket 013）。
//!
//! The interactive mode keeps the existing daemon + control-socket model. It
//! generates a config file when missing, starts `p2p-net run` as a child when
//! no engine is reachable, and drives pairing over the same control socket as
//! the subcommands. No SDK type or QUIC call is duplicated here.

use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, ExitCode, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use net_core::actor::StatusSnapshot;
use net_core::config::{
    config_path_from, load_config, render_config, NetworkConfig, PeerConfig, VirtualIp,
};
use net_core::control::{default_runtime_dir, ControlResponse};
use net_core::domain::{Command as CoreCommand, Event, PairAction, PairingPrompt};
use net_core::pairing::decode_pairing_text;

use crate::client::{self, ClientError};
use crate::doctor;

const CONFIG_ENV: &str = "P2P_NET_CONFIG";
const ROOT_CONFIG_PATH: &str = "/etc/p2p-net/config.toml";
const DEFAULT_NETWORK: &str = "p2p";
const DEFAULT_TUN: &str = "p2pnet0";
const DEFAULT_MTU: u16 = 1160;
const DEFAULT_SELF: &str = "10.77.0.1";
const DEFAULT_PEER: &str = "10.77.0.2";
const SOCKET_WAIT: Duration = Duration::from_secs(8);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);
const LOG_TAIL_BYTES: usize = 4000;

/// Exit code for "run requires root" (SPEC §11).
const EXIT_UNAVAILABLE: u8 = 3;
/// Exit code for local usage/config errors.
const EXIT_USAGE: u8 = 2;

/// Hint printed when interactive mode cannot start an engine as a non-root
/// user. Interactive mode is the only entry that needs to create a TUN.
const NON_ROOT_HINT: &str =
    "交互模式需要 root（TUN 需要 CAP_NET_ADMIN）。请用 `sudo p2p-net` 重新运行。";

/// PID of a daemon started by this process, for the SIGINT/SIGTERM handler.
static DAEMON_PID: AtomicI32 = AtomicI32::new(0);

/// Enter the interactive CLI.
pub fn run() -> ExitCode {
    install_signal_handlers();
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
    let action = plan_startup(socket_reachable(), effective_uid())?;
    let path = config_path()?;

    // Only generate a config when this process is about to start the engine.
    // In attach mode a missing config must not block status/peers.
    let (config, pending_join) = if path.exists() {
        (Some(load_valid_config(&path)?), None)
    } else if action == StartupAction::Spawn {
        let pending = ensure_config(&path)?;
        (Some(load_valid_config(&path)?), pending)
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
        daemon = Some(spawn_daemon(&path)?);
    }

    let result = session(config.as_ref(), pending_join, &mut daemon);
    if result.is_err() {
        // Do not leave an engine (and its TUN) behind when the interactive
        // session fails after starting it.
        stop_daemon_on_error(&mut daemon);
    }
    result
}

fn session(
    config: Option<&NetworkConfig>,
    pending_join: Option<String>,
    daemon: &mut Option<Child>,
) -> Result<ExitCode, Fatal> {
    println!("已连接引擎。");
    print_menu();
    show_status()?;

    if let Some(invite) = pending_join {
        println!("正在使用刚粘贴的 INVITE 加入…");
        pair_join(require_config(config)?, &invite)?;
    }

    loop {
        let input = prompt("p2p-net> ")?;
        match parse_menu(&input) {
            Some(MenuAction::Status) => show_status()?,
            Some(MenuAction::Peers) => show_peers()?,
            Some(MenuAction::CreateInvite) => pair_create(require_config(config)?)?,
            Some(MenuAction::JoinInvite) => {
                let invite = prompt("粘贴对方的 INVITE: ")?;
                pair_join(require_config(config)?, &invite)?;
            }
            Some(MenuAction::DisconnectPeer) => disconnect(require_config(config)?)?,
            Some(MenuAction::DisconnectAll) => disconnect_all()?,
            Some(MenuAction::Doctor) => {
                let _ = doctor::run();
            }
            Some(MenuAction::Help) => print_help(),
            Some(MenuAction::Quit) => {
                stop_owned_daemon(daemon)?;
                return Ok(ExitCode::SUCCESS);
            }
            None => println!("未知命令：{input}（输入 help 查看帮助）"),
        }
    }
}

fn require_config(config: Option<&NetworkConfig>) -> Result<&NetworkConfig, String> {
    config.ok_or_else(|| {
        "未找到配置，无法执行该操作；请以 root 运行 `p2p-net` 生成配置。".to_string()
    })
}

// ---------------------------------------------------------------------------
// 菜单
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Status,
    Peers,
    CreateInvite,
    JoinInvite,
    DisconnectPeer,
    DisconnectAll,
    Doctor,
    Help,
    Quit,
}

/// Parse one menu line. Accepts numbers, English aliases and Chinese labels;
/// an empty line refreshes the status. Returns `None` for unknown input so the
/// caller can echo it back.
fn parse_menu(input: &str) -> Option<MenuAction> {
    let input = input.trim().to_lowercase();
    let action = match input.as_str() {
        "" | "1" | "s" | "status" | "状态" => MenuAction::Status,
        "2" | "p" | "peer" | "peers" => MenuAction::Peers,
        "3" | "c" | "create" | "invite" | "创建" | "创建邀请" => MenuAction::CreateInvite,
        "4" | "j" | "join" | "加入" | "加入邀请" => MenuAction::JoinInvite,
        "5" | "d" | "disconnect" | "断开" | "断开peer" => MenuAction::DisconnectPeer,
        "6" | "a" | "all" | "disconnect-all" | "disconnect_all" | "全部断开" => {
            MenuAction::DisconnectAll
        }
        "7" | "doctor" | "诊断" => MenuAction::Doctor,
        "8" | "h" | "help" | "?" | "帮助" => MenuAction::Help,
        "9" | "q" | "quit" | "exit" | "退出" => MenuAction::Quit,
        _ => return None,
    };
    Some(action)
}

fn print_menu() {
    println!(
        "\
交互菜单（数字或别名均可，help 查看全部别名）：
  1) 状态            查看引擎与 peer 状态
  2) peers           列出已配置 peer
  3) 创建邀请        INVITE → 粘贴 REPLY → 核对 6 位比较码
  4) 加入邀请        粘贴 INVITE → REPLY → 核对 6 位比较码
  5) 断开 peer       断开一个 peer
  6) 全部断开        断开所有 peer（不停止引擎）
  7) doctor          诊断 TUN、权限、配置与控制 socket
  8) 帮助            显示命令别名
  9) 退出            若引擎由本次启动，会询问是否停止"
    );
}

fn print_help() {
    println!(
        "\
命令（数字或别名均可）：
  1, s, status           查看引擎与 peer 状态
  2, p, peers            列出已配置 peer
  3, c, create           创建邀请：生成 INVITE → 粘贴 REPLY → 核对比较码
  4, j, join             加入：粘贴 INVITE → 生成 REPLY → 核对比较码
  5, d, disconnect       断开一个 peer
  6, a, all              断开全部 peer
  7, doctor              诊断 TUN、权限、配置与控制 socket
  8, h, help, ?          显示本帮助
  9, q, quit, exit       退出（若引擎由本次启动，会询问是否停止）"
    );
}

// ---------------------------------------------------------------------------
// 配置：路径选择与缺失时自动生成（ticket 013）
// ---------------------------------------------------------------------------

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

fn config_path() -> Result<PathBuf, Fatal> {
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

fn load_valid_config(path: &Path) -> Result<NetworkConfig, String> {
    let config = load_config(path).map_err(|error| format!("配置错误: {error}"))?;
    config
        .validate()
        .map_err(|error| format!("配置错误: {error}"))?;
    Ok(config)
}

/// Ensure a valid config exists. Returns an INVITE to join automatically when
/// the user chose the joining role.
fn ensure_config(path: &Path) -> Result<Option<String>, String> {
    if path.exists() {
        load_valid_config(path)?;
        return Ok(None);
    }

    println!("未找到配置文件：{}", path.display());
    println!("请选择这台机器的角色：");
    println!("  1) 创建邀请（本机 {DEFAULT_SELF}，对方 {DEFAULT_PEER}）");
    println!("  2) 加入邀请（粘贴对方的 INVITE，本机自动分配地址）");
    let choice = prompt("选择 [1/2]: ")?;
    let invite = if choice == "2" {
        Some(prompt("粘贴对方的 INVITE（整段粘贴后回车）: ")?)
    } else {
        None
    };

    let (config, pending) = build_init_config(&choice, invite.as_deref())?;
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

/// Build the auto-generated config for the first-run role choice.
///
/// `"1"` is the creator default (`10.77.0.1` with peer `10.77.0.2`). `"2"`
/// decodes the pasted INVITE, derives the local address in the same /24, and
/// returns the INVITE so the caller can run `JoinInvite` automatically once
/// the engine is up.
fn build_init_config(
    choice: &str,
    invite: Option<&str>,
) -> Result<(NetworkConfig, Option<String>), String> {
    match choice {
        "1" => Ok((creator_config()?, None)),
        "2" => {
            let invite = invite.ok_or_else(|| "缺少 INVITE，无法加入".to_string())?;
            let (config, pending) = config_for_invite(invite)?;
            Ok((config, Some(pending)))
        }
        _ => Err("请选择 1 或 2".to_string()),
    }
}

fn creator_config() -> Result<NetworkConfig, String> {
    Ok(config_with_peers(
        parse_ip(DEFAULT_SELF)?,
        vec![parse_ip(DEFAULT_PEER)?],
    ))
}

/// Derive the joining side's config from the creator's INVITE.
fn config_for_invite(invite: &str) -> Result<(NetworkConfig, String), String> {
    let (_, remote_ip) =
        decode_pairing_text(invite).map_err(|error| format!("邀请码无效: {error}"))?;
    let self_ip = derive_self_ip(remote_ip);
    let config = config_with_peers(self_ip, vec![remote_ip]);
    config
        .validate()
        .map_err(|error| format!("配置错误: {error}"))?;
    Ok((config, invite.to_string()))
}

fn config_with_peers(self_ip: VirtualIp, peers: Vec<VirtualIp>) -> NetworkConfig {
    NetworkConfig {
        name: DEFAULT_NETWORK.to_string(),
        virtual_ip: self_ip,
        prefix_len: 24,
        mtu: DEFAULT_MTU,
        tun_name: DEFAULT_TUN.to_string(),
        peers: peers
            .into_iter()
            .map(|virtual_ip| PeerConfig {
                virtual_ip,
                label: None,
            })
            .collect(),
    }
}

/// Pick the joining side's address inside the same /24 by stepping the last
/// octet of the creator's address. `.1` yields the default `.2`; otherwise
/// step up (and down at `.254`), never producing `.0` or `.255`.
fn derive_self_ip(peer: VirtualIp) -> VirtualIp {
    let mut octets = peer.get().octets();
    let last = octets[3];
    // `VirtualIp` guarantees `1..=254`, so both branches stay host addresses.
    octets[3] = if last < 254 { last + 1 } else { last - 1 };
    VirtualIp::new(std::net::Ipv4Addr::from(octets)).expect("derived address is a host address")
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

fn parse_ip(text: &str) -> Result<VirtualIp, String> {
    text.parse()
        .map_err(|error| format!("虚拟 IP {text} 无效: {error}"))
}

// ---------------------------------------------------------------------------
// 守护进程：附着或启动
// ---------------------------------------------------------------------------

fn socket_reachable() -> bool {
    net_core::control::default_socket_path()
        .is_some_and(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
}

fn spawn_daemon(config: &Path) -> Result<Child, String> {
    if effective_uid() != 0 {
        return Err(NON_ROOT_HINT.to_string());
    }
    let exe = std::env::current_exe().map_err(|error| format!("无法定位可执行文件: {error}"))?;
    let runtime = default_runtime_dir().ok_or_else(|| "无法确定运行时目录".to_string())?;
    let log_dir = runtime.join("p2p-net");
    fs::create_dir_all(&log_dir)
        .map_err(|error| format!("创建日志目录 {} 失败: {error}", log_dir.display()))?;
    let _ = fs::set_permissions(&log_dir, fs::Permissions::from_mode(0o700));
    let log_path = log_dir.join("interactive.log");
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|error| format!("打开日志 {} 失败: {error}", log_path.display()))?;
    let log_err = log
        .try_clone()
        .map_err(|error| format!("复制日志句柄失败: {error}"))?;

    let mut child = ProcessCommand::new(exe)
        .arg("run")
        .arg("--config")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|error| format!("启动引擎失败: {error}"))?;

    // Publish the PID immediately: Ctrl+C during the wait must still stop the
    // engine this process started (SPEC §11).
    DAEMON_PID.store(child.id() as i32, Ordering::SeqCst);

    let deadline = Instant::now() + SOCKET_WAIT;
    loop {
        if socket_reachable() {
            return Ok(child);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                DAEMON_PID.store(0, Ordering::SeqCst);
                return Err(format!(
                    "引擎提前退出（{status}）。日志 {}：\n{}",
                    log_path.display(),
                    log_tail(&log_path)
                ));
            }
            Ok(None) => {}
            Err(error) => {
                DAEMON_PID.store(0, Ordering::SeqCst);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("查询引擎状态失败: {error}"));
            }
        }
        if Instant::now() >= deadline {
            DAEMON_PID.store(0, Ordering::SeqCst);
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "等待控制 socket 超时。日志 {}：\n{}",
                log_path.display(),
                log_tail(&log_path)
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn log_tail(path: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(text) => tail_utf8(&text, LOG_TAIL_BYTES).to_string(),
        Err(_) => "(无法读取日志)".to_string(),
    }
}

/// Keep the last `max_bytes` of `text`, moving forward to a UTF-8 boundary so
/// Chinese log lines are never split in the middle of a character.
fn tail_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let start = text.len() - max_bytes;
    let start = text
        .char_indices()
        .find_map(|(index, _)| (index >= start).then_some(index))
        .unwrap_or(text.len());
    &text[start..]
}

/// Ask whether to stop a daemon started by this process. Attached engines are
/// never touched (the handle is `None`).
fn stop_owned_daemon(daemon: &mut Option<Child>) -> Result<(), String> {
    let Some(mut child) = daemon.take() else {
        return Ok(());
    };
    if !ask_yes_no("停止本次启动的引擎？[Y/n]: ", true)? {
        DAEMON_PID.store(0, Ordering::SeqCst);
        println!("引擎继续在后台运行。");
        return Ok(());
    }
    DAEMON_PID.store(0, Ordering::SeqCst);
    terminate_child(&mut child);
    println!("引擎已停止。");
    Ok(())
}

/// Stop a daemon without asking, used when the interactive session fails.
fn stop_daemon_on_error(daemon: &mut Option<Child>) {
    let Some(mut child) = daemon.take() else {
        return;
    };
    DAEMON_PID.store(0, Ordering::SeqCst);
    terminate_child(&mut child);
}

/// Send SIGTERM and wait for the engine's RAII cleanup, escalating to SIGKILL
/// so a stuck engine cannot leave a TUN behind.
fn terminate_child(child: &mut Child) {
    // SAFETY: the pid belongs to an active child of this process; SIGTERM lets
    // the engine run its normal cleanup path.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let deadline = Instant::now() + SHUTDOWN_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

fn install_signal_handlers() {
    // SAFETY: the handler only calls async-signal-safe `kill`/`_exit`.
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            handle_signal as *const () as libc::sighandler_t,
        );
    }
}

extern "C" fn handle_signal(_: libc::c_int) {
    let pid = DAEMON_PID.load(Ordering::SeqCst);
    if pid > 0 {
        // SAFETY: async-signal-safe; stop only the engine this process started.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    // SAFETY: async-signal-safe.
    unsafe {
        libc::_exit(130);
    }
}

fn effective_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() }
}

// ---------------------------------------------------------------------------
// 配对与状态（复用控制 socket）
// ---------------------------------------------------------------------------

#[derive(Default)]
struct PairingTexts {
    invite: Option<String>,
    reply: Option<String>,
    code: Option<String>,
}

fn send_command(command: CoreCommand) -> Result<ControlResponse, String> {
    client::send(command).map_err(|error| match error {
        ClientError::Unavailable(detail) => format!("无法连接控制 socket：{detail}"),
        ClientError::Protocol(detail) => format!("控制协议错误：{detail}"),
    })
}

fn handle_response(response: &ControlResponse) -> Result<PairingTexts, String> {
    if let Some(error) = &response.error {
        return Err(format!("引擎返回错误：{error}"));
    }
    let mut texts = PairingTexts::default();
    for event in &response.events {
        match event {
            Event::PairingPrompt(PairingPrompt::Invite { text, .. }) => {
                println!("邀请码 (INVITE):\n{text}\n");
                texts.invite = Some(text.clone());
            }
            Event::PairingPrompt(PairingPrompt::Reply { text, .. }) => {
                println!("回复码 (REPLY):\n{text}\n");
                texts.reply = Some(text.clone());
            }
            Event::PairingPrompt(PairingPrompt::ComparisonCode { code, .. }) => {
                println!("比较码: {code}\n");
                texts.code = Some(code.clone());
            }
            Event::PeerState { peer, state } => println!("peer {peer}: {}", state.zh()),
            Event::Error(error) => eprintln!("错误: {error}"),
            _ => {}
        }
    }
    Ok(texts)
}

fn select_peer(config: &NetworkConfig) -> Result<VirtualIp, String> {
    match config.peers.as_slice() {
        [] => Err("配置里没有 peer；请删除配置后重新运行 `p2p-net` 初始化".to_string()),
        [only] => Ok(only.virtual_ip),
        peers => {
            println!("有多个 peer，请选择：");
            for (index, peer) in peers.iter().enumerate() {
                println!("  {}) {}", index + 1, peer.virtual_ip);
            }
            let choice = prompt("序号: ")?;
            let index = choice
                .parse::<usize>()
                .map_err(|_| "无效序号".to_string())?;
            peers
                .get(index.saturating_sub(1))
                .map(|peer| peer.virtual_ip)
                .ok_or_else(|| "无效序号".to_string())
        }
    }
}

fn pair_create(config: &NetworkConfig) -> Result<(), String> {
    let peer = select_peer(config)?;
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::CreateInvite,
    })?;
    let texts = handle_response(&response)?;
    if texts.invite.is_none() {
        return Err("引擎没有返回 INVITE".to_string());
    }
    println!("把上面的 INVITE 发给对方。");
    let reply = prompt("对方回复后粘贴 REPLY（直接回车跳过）: ")?;
    if reply.is_empty() {
        println!("已生成 INVITE；稍后可再执行创建邀请。");
        return Ok(());
    }
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::SubmitReply { reply },
    })?;
    let texts = handle_response(&response)?;
    if texts.code.is_none() {
        return Err("引擎没有返回比较码".to_string());
    }
    let accept = ask_yes_no("两边显示的 6 位比较码一致吗？[y/N]: ", false)?;
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::Confirm { accept },
    })?;
    handle_response(&response)?;
    if accept {
        println!("配对确认完成。");
    } else {
        println!("已拒绝本次配对。");
    }
    Ok(())
}

fn pair_join(config: &NetworkConfig, invite: &str) -> Result<(), String> {
    let (_, remote_ip) =
        decode_pairing_text(invite).map_err(|error| format!("邀请码无效: {error}"))?;
    if !config.peers.iter().any(|peer| peer.virtual_ip == remote_ip) {
        return Err(format!(
            "邀请码来自 {remote_ip}，但本机配置没有该 peer；请删除配置后重新初始化"
        ));
    }
    let response = send_command(CoreCommand::Pair {
        peer: remote_ip,
        action: PairAction::JoinInvite {
            invite: invite.to_string(),
        },
    })?;
    let texts = handle_response(&response)?;
    if texts.reply.is_none() {
        return Err("引擎没有返回 REPLY".to_string());
    }
    println!("把上面的 REPLY 发给对方。");
    let accept = ask_yes_no("两边显示的 6 位比较码一致吗？[y/N]: ", false)?;
    let response = send_command(CoreCommand::Pair {
        peer: remote_ip,
        action: PairAction::Confirm { accept },
    })?;
    handle_response(&response)?;
    if accept {
        println!("配对确认完成。");
    } else {
        println!("已拒绝本次配对。");
    }
    Ok(())
}

fn disconnect(config: &NetworkConfig) -> Result<(), String> {
    let peer = select_peer(config)?;
    let response = send_command(CoreCommand::Disconnect { peer })?;
    handle_response(&response)?;
    println!("peer {peer} 已断开。");
    Ok(())
}

fn disconnect_all() -> Result<(), String> {
    let response = send_command(CoreCommand::DisconnectAll)?;
    handle_response(&response)?;
    println!("已断开全部 peer（引擎与 TUN 继续运行）。");
    Ok(())
}

fn show_status() -> Result<(), String> {
    let response = send_command(CoreCommand::QueryStatus)?;
    if let Some(error) = &response.error {
        return Err(format!("引擎返回错误：{error}"));
    }
    match &response.status {
        Some(snapshot) => {
            print_snapshot(snapshot);
            Ok(())
        }
        None => Err("引擎没有返回状态".to_string()),
    }
}

fn show_peers() -> Result<(), String> {
    let response = send_command(CoreCommand::QueryStatus)?;
    if let Some(error) = &response.error {
        return Err(format!("引擎返回错误：{error}"));
    }
    match &response.status {
        Some(snapshot) => {
            print!("{}", client::peers_report(snapshot));
            Ok(())
        }
        None => Err("引擎没有返回状态".to_string()),
    }
}

fn print_snapshot(snapshot: &StatusSnapshot) {
    client::print_status(snapshot);
}

// ---------------------------------------------------------------------------
// 输入
// ---------------------------------------------------------------------------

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
    use net_core::error::ConfigError;
    use net_core::pairing::encode_pairing_text;
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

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

    #[test]
    fn menu_accepts_numbers_aliases_and_chinese() {
        let cases = [
            ("", MenuAction::Status),
            ("1", MenuAction::Status),
            ("s", MenuAction::Status),
            ("status", MenuAction::Status),
            ("状态", MenuAction::Status),
            ("2", MenuAction::Peers),
            ("p", MenuAction::Peers),
            ("peers", MenuAction::Peers),
            ("3", MenuAction::CreateInvite),
            ("c", MenuAction::CreateInvite),
            ("create", MenuAction::CreateInvite),
            ("创建邀请", MenuAction::CreateInvite),
            ("4", MenuAction::JoinInvite),
            ("j", MenuAction::JoinInvite),
            ("join", MenuAction::JoinInvite),
            ("加入邀请", MenuAction::JoinInvite),
            ("5", MenuAction::DisconnectPeer),
            ("d", MenuAction::DisconnectPeer),
            ("disconnect", MenuAction::DisconnectPeer),
            ("断开", MenuAction::DisconnectPeer),
            ("6", MenuAction::DisconnectAll),
            ("a", MenuAction::DisconnectAll),
            ("all", MenuAction::DisconnectAll),
            ("disconnect-all", MenuAction::DisconnectAll),
            ("全部断开", MenuAction::DisconnectAll),
            ("7", MenuAction::Doctor),
            ("doctor", MenuAction::Doctor),
            ("诊断", MenuAction::Doctor),
            ("8", MenuAction::Help),
            ("h", MenuAction::Help),
            ("help", MenuAction::Help),
            ("?", MenuAction::Help),
            ("帮助", MenuAction::Help),
            ("9", MenuAction::Quit),
            ("q", MenuAction::Quit),
            ("quit", MenuAction::Quit),
            ("exit", MenuAction::Quit),
            ("退出", MenuAction::Quit),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_menu(input), Some(expected), "input {input:?}");
        }
    }

    #[test]
    fn menu_is_trimmed_case_insensitive_and_rejects_unknown() {
        assert_eq!(parse_menu("  STATUS  "), Some(MenuAction::Status));
        assert_eq!(parse_menu("\tQuIt\n"), Some(MenuAction::Quit));
        assert_eq!(parse_menu("0"), None);
        assert_eq!(parse_menu("10"), None);
        assert_eq!(parse_menu("status please"), None);
        assert_eq!(parse_menu("frobnicate"), None);
    }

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
    fn join_derives_the_free_neighbour() {
        assert_eq!(derive_self_ip(ip("10.77.0.1")), ip("10.77.0.2"));
        assert_eq!(derive_self_ip(ip("10.77.0.2")), ip("10.77.0.3"));
        assert_eq!(derive_self_ip(ip("10.77.0.254")), ip("10.77.0.253"));
    }

    #[test]
    fn derive_self_ip_handles_last_octet_boundaries() {
        for (peer, expected) in [
            ("10.77.0.1", "10.77.0.2"),
            ("10.77.0.2", "10.77.0.3"),
            ("10.77.0.253", "10.77.0.254"),
            ("10.77.0.254", "10.77.0.253"),
        ] {
            let peer = ip(peer);
            let derived = derive_self_ip(peer);
            assert_eq!(derived, ip(expected), "derived from {peer}");
            assert!(derived.is_same_subnet(peer), "must stay in the same /24");
            assert_ne!(derived, peer, "must pick a different host");
            assert!(
                !matches!(derived.get().octets()[3], 0 | 255),
                "never the network or broadcast address"
            );
        }
    }

    #[test]
    fn creator_config_uses_the_default_pair() {
        let (config, pending) = build_init_config("1", None).expect("creator init");
        assert_eq!(config.virtual_ip, ip(DEFAULT_SELF));
        assert_eq!(config.peers.len(), 1);
        assert_eq!(config.peers[0].virtual_ip, ip(DEFAULT_PEER));
        assert_eq!(config.prefix_len, 24);
        assert_eq!(config.mtu, DEFAULT_MTU);
        assert_eq!(config.tun_name, DEFAULT_TUN);
        assert!(pending.is_none(), "creator joins nothing automatically");
        config.validate().expect("creator config validates");
    }

    #[test]
    fn joiner_config_reads_the_invite_ip_and_keeps_the_invite() {
        let invite = encode_pairing_text("sdk-invite", ip("10.77.0.1"));
        let (config, pending) = build_init_config("2", Some(&invite)).expect("joiner init");
        assert_eq!(config.virtual_ip, ip("10.77.0.2"));
        assert_eq!(config.peers.len(), 1);
        assert_eq!(config.peers[0].virtual_ip, ip("10.77.0.1"));
        assert_eq!(
            pending.as_deref(),
            Some(invite.as_str()),
            "the INVITE must be retained for automatic JoinInvite"
        );
        config.validate().expect("joiner config validates");
    }

    #[test]
    fn invalid_invite_is_rejected_before_writing() {
        for invite in ["definitely-not-an-invite", "p2pnet1:not base64!!"] {
            let err = build_init_config("2", Some(invite)).unwrap_err();
            assert!(
                err.contains("邀请码无效"),
                "unexpected error for {invite:?}: {err}"
            );
        }
        assert!(build_init_config("2", None).is_err());
        assert!(build_init_config("3", None).is_err());
    }

    #[test]
    fn generated_configs_enforce_self_duplicate_and_subnet_rules() {
        let self_peer = config_with_peers(ip("10.77.0.1"), vec![ip("10.77.0.1")]);
        assert!(matches!(
            self_peer.validate(),
            Err(ConfigError::PeerIsSelf(addr)) if addr == ip("10.77.0.1").get()
        ));

        let duplicate = config_with_peers(ip("10.77.0.5"), vec![ip("10.77.0.2"), ip("10.77.0.2")]);
        assert!(matches!(
            duplicate.validate(),
            Err(ConfigError::DuplicatePeer(addr)) if addr == ip("10.77.0.2").get()
        ));

        let outside = config_with_peers(ip("10.77.0.1"), vec![ip("10.88.0.2")]);
        assert!(matches!(
            outside.validate(),
            Err(ConfigError::PeerNotInSubnet(addr)) if addr == ip("10.88.0.2").get()
        ));
    }

    #[test]
    fn persist_config_writes_0600_file_in_0700_directory_and_roundtrips() {
        let dir = TempDir::new("perms");
        let parent = dir.0.join("p2p-net");
        let path = parent.join("config.toml");
        let config = config_with_peers(ip("10.77.0.1"), vec![ip("10.77.0.2")]);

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

        let config = config_with_peers(ip("10.77.0.1"), vec![ip("10.77.0.2")]);
        persist_config(&path, &config).expect("overwrite generated config");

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
        // The peer equals the local IP: `render_config` writes it, and the
        // post-save validation must catch it with the offending field/address.
        let invalid = config_with_peers(ip("10.77.0.1"), vec![ip("10.77.0.1")]);

        let err = persist_config(&path, &invalid).unwrap_err();
        assert!(
            err.contains("local virtual IP") && err.contains("10.77.0.1"),
            "error must name the failing rule: {err}"
        );
    }

    #[test]
    fn generated_config_has_defaults_and_peer() {
        let config = config_with_peers(ip("10.77.0.2"), vec![ip("10.77.0.1")]);
        assert_eq!(config.virtual_ip, ip("10.77.0.2"));
        assert_eq!(config.prefix_len, 24);
        assert_eq!(config.mtu, 1160);
        assert_eq!(config.tun_name, "p2pnet0");
        assert_eq!(config.peers.len(), 1);
        assert_eq!(config.peers[0].virtual_ip, ip("10.77.0.1"));
        config.validate().expect("generated config validates");
    }

    #[test]
    fn default_two_node_roles_are_consistent() {
        let creator = config_with_peers(ip(DEFAULT_SELF), vec![ip(DEFAULT_PEER)]);
        let joiner = config_with_peers(derive_self_ip(ip(DEFAULT_SELF)), vec![ip(DEFAULT_SELF)]);
        assert_eq!(joiner.virtual_ip, ip(DEFAULT_PEER));
        assert!(creator
            .peers
            .iter()
            .any(|peer| peer.virtual_ip == joiner.virtual_ip));
        creator.validate().expect("creator config");
        joiner.validate().expect("joiner config");
    }

    #[test]
    fn log_tail_never_splits_a_utf8_character() {
        let text = "日志".repeat(3000);
        let tail = tail_utf8(&text, LOG_TAIL_BYTES);
        assert!(tail.len() <= LOG_TAIL_BYTES);
        assert!(text.ends_with(tail));
        assert!(tail.starts_with('日') || tail.starts_with('志'));
        assert_eq!(tail_utf8("short", LOG_TAIL_BYTES), "short");
    }
}
