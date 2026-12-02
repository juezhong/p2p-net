//! Pairing, status and disconnect actions over the local control socket.
//!
//! These reuse the same `Command`/`Event` flow as the subcommands; no SDK call
//! is duplicated and the comparison-code confirmation is never skipped.

use net_core::actor::StatusSnapshot;
use net_core::config::{NetworkConfig, VirtualIp};
use net_core::control::ControlResponse;
use net_core::domain::{Command as CoreCommand, Event, PairAction, PairingPrompt};
use net_core::pairing::decode_pairing_text;

use crate::client::{self, ClientError};
use crate::labels::session_state_zh;

use super::ask_yes_no;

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
            Event::PeerState { peer, state } => {
                println!("peer {peer}: {}", session_state_zh(*state));
            }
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
            let choice = super::prompt("序号: ")?;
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

/// Ask the user to compare the 6-digit code and send the confirmation.
fn confirm_pairing(peer: VirtualIp) -> Result<(), String> {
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

pub(super) fn pair_create(config: &NetworkConfig) -> Result<(), String> {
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
    let reply = super::prompt("对方回复后粘贴 REPLY（直接回车跳过）: ")?;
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
    confirm_pairing(peer)
}

pub(super) fn pair_join(config: &NetworkConfig, invite: &str) -> Result<(), String> {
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
    confirm_pairing(remote_ip)
}

pub(super) fn disconnect(config: &NetworkConfig) -> Result<(), String> {
    let peer = select_peer(config)?;
    let response = send_command(CoreCommand::Disconnect { peer })?;
    handle_response(&response)?;
    println!("peer {peer} 已断开。");
    Ok(())
}

pub(super) fn disconnect_all() -> Result<(), String> {
    let response = send_command(CoreCommand::DisconnectAll)?;
    handle_response(&response)?;
    println!("已断开全部 peer（引擎与 TUN 继续运行）。");
    Ok(())
}

/// Query the engine and return its status snapshot, mapping a daemon error to
/// the same Chinese message used by `show_status`/`show_peers`.
fn fetch_snapshot() -> Result<StatusSnapshot, String> {
    let response = send_command(CoreCommand::QueryStatus)?;
    if let Some(error) = &response.error {
        return Err(format!("引擎返回错误：{error}"));
    }
    response
        .status
        .ok_or_else(|| "引擎没有返回状态".to_string())
}

pub(super) fn show_status() -> Result<(), String> {
    let snapshot = fetch_snapshot()?;
    client::print_status(&snapshot);
    Ok(())
}

pub(super) fn show_peers() -> Result<(), String> {
    let snapshot = fetch_snapshot()?;
    print!("{}", client::peers_report(&snapshot));
    Ok(())
}
