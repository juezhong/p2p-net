//! 无子命令交互式 CLI（tickets 012/013）。
//!
//! The interactive mode keeps the existing daemon + control-socket model. It
//! generates a config file when missing, starts `p2p-net run` as a child when
//! no engine is reachable, and drives pairing over the same control socket as
//! the subcommands. No SDK type or QUIC call is duplicated here.

use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, ExitCode, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use net_core::actor::StatusSnapshot;
use net_core::config::{
    default_config_path, load_config, render_config, NetworkConfig, PeerConfig, VirtualIp,
};
use net_core::control::{default_runtime_dir, ControlResponse};
use net_core::domain::{Command as CoreCommand, Event, PairAction, PairingPrompt};
use net_core::pairing::decode_pairing_text;

use crate::client::{self, ClientError};
use crate::doctor;

const CONFIG_ENV: &str = "P2P_NET_CONFIG";
const DEFAULT_NETWORK: &str = "p2p";
const DEFAULT_TUN: &str = "p2pnet0";
const DEFAULT_MTU: u16 = 1160;
const DEFAULT_SELF: &str = "10.77.0.1";
const DEFAULT_PEER: &str = "10.77.0.2";
const SOCKET_WAIT: Duration = Duration::from_secs(8);

/// PID of a daemon started by this process, for the SIGINT handler.
static DAEMON_PID: AtomicI32 = AtomicI32::new(0);

/// Enter the interactive CLI.
pub fn run() -> ExitCode {
    install_signal_handlers();
    match run_inner() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

fn run_inner() -> Result<ExitCode, String> {
    let path = config_path()?;
    let attached = socket_reachable();
    if !attached && effective_uid() != 0 {
        return Err(
            "交互模式需要 root（TUN 需要 CAP_NET_ADMIN）。请用 `sudo p2p-net` 重新运行。"
                .to_string(),
        );
    }

    let pending_join = ensure_config(&path)?;
    let mut daemon = None;
    if !socket_reachable() {
        println!("未发现运行中的引擎，正在启动…");
        let child = spawn_daemon(&path)?;
        DAEMON_PID.store(child.id() as i32, Ordering::SeqCst);
        daemon = Some(child);
    }

    let config = load_config(&path).map_err(|error| format!("配置错误: {error}"))?;
    println!("已连接引擎。输入 help 查看命令。");
    show_status()?;

    if let Some(invite) = pending_join {
        println!("正在使用刚粘贴的 INVITE 加入…");
        pair_join(&config, &invite)?;
    }

    loop {
        let input = prompt("p2p-net> ")?;
        match input.as_str() {
            "" | "s" | "status" => show_status()?,
            "p" | "peers" => show_peers()?,
            "c" | "create" => pair_create(&config)?,
            "j" | "join" => {
                let invite = prompt("粘贴对方的 INVITE: ")?;
                pair_join(&config, &invite)?;
            }
            "d" | "disconnect" => disconnect(&config)?,
            "doctor" => {
                let _ = doctor::run();
            }
            "h" | "help" | "?" => print_help(),
            "q" | "quit" | "exit" => {
                stop_owned_daemon(&mut daemon)?;
                return Ok(ExitCode::SUCCESS);
            }
            other => println!("未知命令：{other}（输入 help 查看帮助）"),
        }
    }
}

fn print_help() {
    println!(
        "\
命令：
  s, status       查看引擎与 peer 状态
  p, peers        列出已配置 peer
  c, create       创建邀请：生成 INVITE → 粘贴 REPLY → 核对比较码
  j, join         加入：粘贴 INVITE → 生成 REPLY → 核对比较码
  d, disconnect   断开一个 peer
  doctor          诊断 TUN、权限、配置与控制 socket
  h, help         显示本帮助
  q, quit         退出（若引擎由本次启动，会询问是否停止）"
    );
}

// ---------------------------------------------------------------------------
// 配置：缺失时自动生成（ticket 013）
// ---------------------------------------------------------------------------

fn config_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os(CONFIG_ENV).filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    if effective_uid() == 0 {
        return Ok(PathBuf::from("/etc/p2p-net/config.toml"));
    }
    default_config_path().ok_or_else(|| {
        "无法确定配置路径：请设置 P2P_NET_CONFIG，或同时设置 XDG_CONFIG_HOME/HOME".to_string()
    })
}

/// Ensure a valid config exists. Returns an INVITE to join automatically when
/// the user chose the joining role.
fn ensure_config(path: &Path) -> Result<Option<String>, String> {
    if path.exists() {
        let config = load_config(path).map_err(|error| format!("配置错误: {error}"))?;
        config
            .validate()
            .map_err(|error| format!("配置错误: {error}"))?;
        return Ok(None);
    }

    println!("未找到配置文件：{}", path.display());
    println!("请选择这台机器的角色：");
    println!("  1) 创建邀请（本机 {DEFAULT_SELF}，对方 {DEFAULT_PEER}）");
    println!("  2) 加入邀请（粘贴对方的 INVITE，本机自动分配地址）");
    let choice = prompt("选择 [1/2]: ")?;

    let (config, pending) = match choice.as_str() {
        "1" => (config_with_peers(parse_ip(DEFAULT_SELF)?, vec![parse_ip(DEFAULT_PEER)?]), None),
        "2" => {
            let invite = prompt("粘贴对方的 INVITE（整段粘贴后回车）: ")?;
            let (_, remote_ip) =
                decode_pairing_text(&invite).map_err(|error| format!("邀请码无效: {error}"))?;
            let self_ip = derive_self_ip(remote_ip);
            println!("检测到对方虚拟 IP {remote_ip}，本机使用 {self_ip}");
            (config_with_peers(self_ip, vec![remote_ip]), Some(invite))
        }
        _ => return Err("请选择 1 或 2".to_string()),
    };

    config.validate().map_err(|error| format!("配置错误: {error}"))?;
    save_config(path, &config)?;
    println!("已写入配置：{}", path.display());
    Ok(pending)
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

/// Pick the other side's address inside the same /24: prefer `.2` for a `.1`
/// creator, otherwise step to a free-looking neighbour.
fn derive_self_ip(peer: VirtualIp) -> VirtualIp {
    let mut octets = peer.get().octets();
    let last = octets[3];
    octets[3] = if last == 1 {
        2
    } else if last < 254 {
        last + 1
    } else {
        last - 1
    };
    VirtualIp::new(std::net::Ipv4Addr::from(octets)).expect("derived address is a host address")
}

fn save_config(path: &Path, config: &NetworkConfig) -> Result<(), String> {
    let text = render_config(config).map_err(|error| format!("生成配置失败: {error}"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("创建配置目录 {} 失败: {error}", parent.display()))?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("设置配置目录权限失败: {error}"))?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("写入配置 {} 失败: {error}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|error| format!("写入配置 {} 失败: {error}", path.display()))
}

fn parse_ip(text: &str) -> Result<VirtualIp, String> {
    text.parse().map_err(|error| format!("虚拟 IP {text} 无效: {error}"))
}

// ---------------------------------------------------------------------------
// 守护进程：附着或启动
// ---------------------------------------------------------------------------

fn socket_reachable() -> bool {
    net_core::control::default_socket_path().is_some_and(|path| {
        std::os::unix::net::UnixStream::connect(path).is_ok()
    })
}

fn spawn_daemon(config: &Path) -> Result<Child, String> {
    if effective_uid() != 0 {
        return Err("需要 root：请用 `sudo p2p-net` 启动".to_string());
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

    let deadline = Instant::now() + SOCKET_WAIT;
    loop {
        if socket_reachable() {
            return Ok(child);
        }
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("查询引擎状态失败: {error}"))?
        {
            return Err(format!(
                "引擎提前退出（{status}）。日志 {}：\n{}",
                log_path.display(),
                log_tail(&log_path)
            ));
        }
        if Instant::now() >= deadline {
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
    fs::read_to_string(path)
        .map(|text| {
            let start = text.len().saturating_sub(4000);
            text[start..].to_string()
        })
        .unwrap_or_else(|_| "(无法读取日志)".to_string())
}

fn stop_owned_daemon(child: &mut Option<Child>) -> Result<(), String> {
    let Some(mut child) = child.take() else {
        return Ok(());
    };
    DAEMON_PID.store(0, Ordering::SeqCst);
    if !ask_yes_no("停止本次启动的引擎？[Y/n]: ", true)? {
        println!("引擎继续在后台运行。");
        return Ok(());
    }
    // SAFETY: the pid is an active child of this process; SIGTERM lets the
    // engine run its RAII cleanup path.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let _ = child.wait();
    println!("引擎已停止。");
    Ok(())
}

fn install_signal_handlers() {
    // SAFETY: the handler only calls async-signal-safe `kill`/`_exit`.
    unsafe {
        libc::signal(libc::SIGINT, handle_signal as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handle_signal as libc::sighandler_t);
    }
}

extern "C" fn handle_signal(_: libc::c_int) {
    let pid = DAEMON_PID.load(Ordering::SeqCst);
    if pid > 0 {
        // SAFETY: async-signal-safe.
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

fn pair_peer(config: &NetworkConfig) -> Result<VirtualIp, String> {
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
    let peer = pair_peer(config)?;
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
        println!("已生成 INVITE；稍后可再执行 create。");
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
    if !config
        .peers
        .iter()
        .any(|peer| peer.virtual_ip == remote_ip)
    {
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
    let peer = pair_peer(config)?;
    let response = send_command(CoreCommand::Disconnect { peer })?;
    handle_response(&response)?;
    println!("peer {peer} 已断开。");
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

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    #[test]
    fn join_derives_the_free_neighbour() {
        assert_eq!(derive_self_ip(ip("10.77.0.1")), ip("10.77.0.2"));
        assert_eq!(derive_self_ip(ip("10.77.0.2")), ip("10.77.0.3"));
        assert_eq!(derive_self_ip(ip("10.77.0.254")), ip("10.77.0.253"));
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
        let joiner = config_with_peers(
            derive_self_ip(ip(DEFAULT_SELF)),
            vec![ip(DEFAULT_SELF)],
        );
        assert_eq!(joiner.virtual_ip, ip(DEFAULT_PEER));
        assert!(creator
            .peers
            .iter()
            .any(|peer| peer.virtual_ip == joiner.virtual_ip));
        creator.validate().expect("creator config");
        joiner.validate().expect("joiner config");
    }
}
