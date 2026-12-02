//! Pairing, status and disconnect actions over the local control socket.
//!
//! These reuse the same `Command`/`Event` flow as the subcommands; no SDK call
//! is duplicated. Manual pairing trusts the out-of-band INVITE/REPLY exchange:
//! after the REPLY the local comparison code is confirmed automatically, with
//! no 6-digit human prompt and no application-level timeout (ticket 031).

use net_core::actor::StatusSnapshot;
use net_core::config::{NetworkConfig, VirtualIp};
use net_core::control::ControlResponse;
use net_core::domain::{Command as CoreCommand, Event, PairAction, PairingPrompt};
use net_core::error::{NetError, PairingError};
use net_core::pairing::{address_mismatch_message, decode_envelope};

use crate::client::{self, ClientError};
use crate::labels::session_state_zh;

/// Security note shown before the automatic confirmation.
pub(super) const SECURITY_WARNING: &str =
    "INVITE/REPLY 已验证；请确保两个连接码通过可信、私密渠道交换。";

#[derive(Default)]
struct PairingTexts {
    peer: Option<VirtualIp>,
    invite: Option<String>,
    reply: Option<String>,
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
            Event::PairingPrompt(PairingPrompt::Invite { peer, text }) => {
                println!("邀请码 (INVITE):\n{text}\n");
                texts.peer = Some(*peer);
                texts.invite = Some(text.clone());
            }
            Event::PairingPrompt(PairingPrompt::Reply { text, .. }) => {
                println!("回复码 (REPLY):\n{text}\n");
                texts.reply = Some(text.clone());
            }
            // Ticket 031: the comparison code is never shown for human
            // comparison. The actor confirms it locally after the REPLY.
            Event::PairingPrompt(PairingPrompt::ComparisonCode { .. }) => {}
            Event::PeerState { peer, state } => {
                println!("peer {peer}: {}", session_state_zh(*state));
            }
            Event::IntroductionStarted {
                peer,
                introducer,
                session_id,
            } => {
                println!(
                    "peer {peer}: 开始介绍配对（介绍人 {introducer}，会话 {session_id}，信任介绍人，自动确认）"
                );
            }
            Event::IntroductionSucceeded {
                peer,
                introducer,
                session_id,
            } => {
                println!("peer {peer}: 介绍配对成功（介绍人 {introducer}，会话 {session_id}）");
            }
            Event::IntroductionFailed {
                peer,
                introducer,
                session_id,
                error,
            } => {
                eprintln!(
                    "peer {peer}: 介绍配对失败（介绍人 {introducer}，会话 {session_id}）: {error}"
                );
            }
            Event::Error(error) => eprintln!("错误: {error}"),
            Event::JoinCredential { credential, .. } => {
                client::print_join_credential(credential);
            }
            Event::ReservationState { .. } | Event::ReservationConflict { .. } => {
                client::print_reservation_event(event);
            }
            _ => {}
        }
    }
    Ok(texts)
}

fn select_peer(config: &NetworkConfig) -> Result<VirtualIp, String> {
    match config.peers.as_slice() {
        [] => Err(
            "配置里没有 peer；请先用 `p2p-net config init` 生成配置，再用 `invite` 配对"
                .to_string(),
        ),
        [only] => Ok(only.virtual_ip),
        peers => {
            println!("有多个 peer，请选择：");
            for (index, peer) in peers.iter().enumerate() {
                println!("  {}) {}", index + 1, peer.virtual_ip);
            }
            let choice = super::prompt("序号: ")?;
            select_peer_by_index(peers, &choice)
        }
    }
}

/// Map a 1-based menu choice to a peer, rejecting `0` and out-of-range values.
///
/// Ticket 030 fixes the old `saturating_sub(1)`, which silently turned `0`
/// into the first peer.
fn select_peer_by_index(
    peers: &[net_core::config::PeerConfig],
    choice: &str,
) -> Result<VirtualIp, String> {
    let index = choice
        .trim()
        .parse::<usize>()
        .map_err(|_| "无效序号".to_string())?;
    let Some(index) = index.checked_sub(1) else {
        return Err("无效序号：请从 1 开始".to_string());
    };
    peers
        .get(index)
        .map(|peer| peer.virtual_ip)
        .ok_or_else(|| "无效序号：超出范围".to_string())
}

/// Whether a failed REPLY submission can be corrected by pasting again.
///
/// The actor keeps the pairing session alive for malformed/foreign text; a
/// missing session or an already-connected peer is terminal.
fn is_retryable_reply_error(error: &NetError) -> bool {
    matches!(
        error,
        NetError::Pairing(
            PairingError::InvalidText(_)
                | PairingError::PeerMismatch { .. }
                | PairingError::Conflict(_)
                | PairingError::CodeMismatch
        )
    )
}

/// Confirm the locally computed comparison code and connect.
///
/// This mirrors `p2p-transfer`'s `verify_user`: automatic confirmation plus a
/// one-line warning, never a human SAS/6-digit prompt.
fn auto_confirm(peer: VirtualIp) -> Result<(), String> {
    println!("{SECURITY_WARNING}");
    println!("正在建立加密连接…");
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::Confirm { accept: true },
    })?;
    handle_response(&response)?;
    println!("配对完成。");
    Ok(())
}

/// Bare `invite`: ask the actor to allocate the next temporary address.
///
/// Ticket 027 removed CLI-side allocation: the actor is the single writer and
/// holds the live reservation table, so two concurrent invites cannot receive
/// the same address from a stale status snapshot.
pub(super) fn pair_create() -> Result<(), String> {
    let response = send_command(CoreCommand::CreateNewInvite)?;
    let texts = handle_response(&response)?;
    let Some(peer) = texts.peer else {
        return Err("引擎没有返回分配地址".to_string());
    };
    let Some(invite) = texts.invite.as_deref() else {
        return Err("引擎没有返回 INVITE".to_string());
    };
    println!("已分配地址: {peer}（连接阶段 INVITE 已包含，加入方无需记忆 IP）");
    continue_invite(peer, invite)
}

/// `invite <IP>`: reuse the configured or already reserved address for `peer`.
pub(super) fn pair_create_for(peer: VirtualIp) -> Result<(), String> {
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::CreateInvite,
    })?;
    let texts = handle_response(&response)?;
    let Some(invite) = texts.invite.as_deref() else {
        return Err("引擎没有返回 INVITE".to_string());
    };
    continue_invite(peer, invite)
}

/// Show the INVITE, take the REPLY and drive automatic confirmation.
///
/// The wait has no timeout. The user can cancel by pressing Enter (or an
/// explicit cancel from another terminal); a malformed REPLY is re-prompted
/// without regenerating the INVITE.
fn continue_invite(peer: VirtualIp, invite: &str) -> Result<(), String> {
    if let Ok(envelope) = decode_envelope(invite) {
        if let Some(summary) = envelope.address_summary() {
            println!("{summary}\n");
        }
    }
    println!("把上面的 INVITE 发给对方（连接阶段使用）。");
    println!(
        "提示：config 阶段的短入网凭证由邀请方的地址预留流程生成；加入方在 `config init` 粘贴该凭证，不需要输入 IP。"
    );
    println!("等待 REPLY；没有超时，可直接回车取消本次邀请。");
    loop {
        let reply = super::prompt("对方回复后粘贴 REPLY（直接回车取消）: ")?;
        if reply.is_empty() {
            let _ = send_command(CoreCommand::CancelPairing { peer });
            println!("已取消本次邀请（临时地址预留保留，配对会话已结束）。");
            return Ok(());
        }
        let response = send_command(CoreCommand::Pair {
            peer,
            action: PairAction::SubmitReply { reply },
        })?;
        if let Some(error) = &response.error {
            if is_retryable_reply_error(error) {
                println!("REPLY 无效，请重新粘贴（直接回车取消）：{error}");
                continue;
            }
            if matches!(error, NetError::Pairing(PairingError::NoActiveSession)) {
                let _ = send_command(CoreCommand::CancelPairing { peer });
            }
            return Err(format!("引擎返回错误：{error}"));
        }
        handle_response(&response)?;
        auto_confirm(peer)?;
        return Ok(());
    }
}

pub(super) fn pair_join(config: &NetworkConfig, invite: &str) -> Result<(), String> {
    // Ticket 026: the joiner pastes the INVITE once. Before pairing, check
    // that the address the inviter assigned is the address this node
    // registered with `config init`; otherwise tell the user exactly how to
    // correct it. The engine repeats the check authoritatively.
    let envelope = decode_envelope(invite).map_err(|error| format!("邀请码无效: {error}"))?;
    envelope
        .validate()
        .map_err(|error| format!("邀请码无效: {error}"))?;
    let remote_ip = envelope.ip;
    if let Some(assigned) = envelope.assigned_ip {
        if assigned != config.virtual_ip {
            return Err(address_mismatch_message(assigned, config.virtual_ip));
        }
    }
    let response = send_command(CoreCommand::Pair {
        peer: remote_ip,
        action: PairAction::JoinInvite {
            invite: invite.to_string(),
        },
    })?;
    let texts = handle_response(&response)?;
    if texts.reply.is_none() {
        // Ticket 031: a failed join must not leave the actor's pairing session
        // behind (the address reservation itself stays).
        let _ = send_command(CoreCommand::CancelPairing { peer: remote_ip });
        return Err("引擎没有返回 REPLY".to_string());
    }
    println!("把上面的 REPLY 发给邀请方。");
    if let Err(error) = auto_confirm(remote_ip) {
        let _ = send_command(CoreCommand::CancelPairing { peer: remote_ip });
        return Err(error);
    }
    println!("地址簿已从 INVITE 导入。");
    Ok(())
}

/// `reserve`: config-stage address reservation. The engine allocates, writes
/// `Offered`, broadcasts to connected members, and returns only the short
/// `p2pjoin1:` credential (ticket 033).
pub(super) fn reserve_create() -> Result<(), String> {
    let response = send_command(CoreCommand::Reserve)?;
    handle_reservation_response(&response)
}

/// `reserve ack`: prompt for the joiner's `p2pack1:` receipt and advance the
/// owner reservation to `Acknowledged`. Still no roster/peer change.
pub(super) fn reserve_ack() -> Result<(), String> {
    let receipt = super::prompt("粘贴加入方回传的 p2pack1: 回执（直接回车取消）: ")?;
    if receipt.is_empty() {
        println!("已取消，未确认任何回执。");
        return Ok(());
    }
    let response = send_command(CoreCommand::ReserveAck { receipt })?;
    handle_reservation_response(&response)
}

/// `reserve cancel <IP>`: explicit owner release; persisted then broadcast.
pub(super) fn reserve_cancel(peer: VirtualIp) -> Result<(), String> {
    let response = send_command(CoreCommand::ReserveCancel { peer })?;
    handle_reservation_response(&response)
}

/// `reserve forget <INVITER> <IP>`: local-only removal of an orphan remote
/// reservation. Requires explicit confirmation because the joiner may still
/// be using the address.
pub(super) fn reserve_forget(inviter: VirtualIp, peer: VirtualIp) -> Result<(), String> {
    let confirmed = super::ask_yes_no(
        &format!(
            "确认让本机忘记 {inviter} 对地址 {peer} 的远程预留？加入方可能仍在使用该地址 [y/N]: "
        ),
        false,
    )?;
    if !confirmed {
        println!("已取消，未删除任何预留。");
        return Ok(());
    }
    let response = send_command(CoreCommand::ReserveForget { inviter, peer })?;
    handle_reservation_response(&response)
}

fn handle_reservation_response(response: &ControlResponse) -> Result<(), String> {
    if let Some(error) = &response.error {
        return Err(format!("引擎返回错误：{error}"));
    }
    for event in &response.events {
        match event {
            Event::JoinCredential { credential, .. } => {
                client::print_join_credential(credential);
            }
            Event::ReservationState { .. } | Event::ReservationConflict { .. } => {
                client::print_reservation_event(event);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Bare `disconnect`: ask which configured peer to close, then close it.
pub(super) fn disconnect(config: &NetworkConfig) -> Result<(), String> {
    let peer = select_peer(config)?;
    disconnect_peer(peer)
}

/// `disconnect <IP>`: close exactly one peer session.
pub(super) fn disconnect_peer(peer: VirtualIp) -> Result<(), String> {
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
pub(super) fn fetch_snapshot() -> Result<StatusSnapshot, String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::PeerConfig;
    use net_core::pairing::encode_invite_v2;

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    fn config(self_ip: &str, peers: &[&str]) -> NetworkConfig {
        NetworkConfig {
            name: "pairing-test".to_string(),
            virtual_ip: ip(self_ip),
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2ptest0".to_string(),
            peers: peers
                .iter()
                .map(|peer| PeerConfig {
                    virtual_ip: ip(peer),
                    label: None,
                })
                .collect(),
        }
    }

    #[test]
    fn selection_rejects_zero_and_out_of_range_indexes() {
        let peers = vec![
            PeerConfig {
                virtual_ip: ip("10.77.0.1"),
                label: None,
            },
            PeerConfig {
                virtual_ip: ip("10.77.0.2"),
                label: None,
            },
        ];
        assert_eq!(select_peer_by_index(&peers, "1").unwrap(), ip("10.77.0.1"));
        assert_eq!(
            select_peer_by_index(&peers, " 2 ").unwrap(),
            ip("10.77.0.2")
        );
        for invalid in ["0", "3", "-1", "nope", ""] {
            assert!(
                select_peer_by_index(&peers, invalid).is_err(),
                "{invalid:?} must be rejected"
            );
        }
    }

    #[test]
    fn malformed_replies_are_retryable_but_missing_sessions_are_not() {
        for error in [
            NetError::Pairing(PairingError::InvalidText("bad".into())),
            NetError::Pairing(PairingError::PeerMismatch {
                expected: ip("10.77.0.1"),
                actual: ip("10.77.0.9"),
            }),
            NetError::Pairing(PairingError::Conflict(ip("10.77.0.1"))),
        ] {
            assert!(is_retryable_reply_error(&error), "{error:?}");
        }
        for error in [
            NetError::Pairing(PairingError::NoActiveSession),
            NetError::Pairing(PairingError::AlreadyConnected),
            NetError::Pairing(PairingError::NotReady("lost".into())),
            NetError::Internal("boom".into()),
        ] {
            assert!(!is_retryable_reply_error(&error), "{error:?}");
        }
    }

    #[test]
    fn the_security_warning_is_the_documented_line() {
        assert_eq!(
            SECURITY_WARNING,
            "INVITE/REPLY 已验证；请确保两个连接码通过可信、私密渠道交换。"
        );
    }

    #[test]
    fn join_with_a_mismatched_assigned_address_points_at_restarting_the_engine() {
        let config = config("10.77.0.2", &[]);
        let invite = encode_invite_v2(
            "sdk-invite",
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            &[ip("10.77.0.1"), ip("10.77.0.3")],
        );
        let error = pair_join(&config, &invite).unwrap_err();
        assert_eq!(
            error,
            address_mismatch_message(ip("10.77.0.3"), ip("10.77.0.2"))
        );
        assert!(error.contains("退出正在运行的引擎"), "{error}");
        assert!(error.contains("config set-address 10.77.0.3"), "{error}");
    }
}
