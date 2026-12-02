//! Pairing, status and disconnect actions over the local control socket.
//!
//! These reuse the same `Command`/`Event` flow as the subcommands; no SDK call
//! is duplicated and the comparison-code confirmation is never skipped.

use net_core::actor::StatusSnapshot;
use net_core::config::{NetworkConfig, VirtualIp, MAX_PEERS};
use net_core::control::ControlResponse;
use net_core::domain::{Command as CoreCommand, Event, PairAction, PairingPrompt, SessionState};
use net_core::pairing::decode_envelope;
use net_core::roster;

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

/// Allocate the next sequential virtual IP from the startup configuration
/// plus the engine's live (runtime-registered) peers.
fn allocate_next_peer(
    config: &NetworkConfig,
    runtime_peers: &[VirtualIp],
) -> Result<VirtualIp, String> {
    let mut book = config.clone();
    roster::merge_peers(&mut book, runtime_peers)
        .map_err(|error| format!("地址簿无效: {error}"))?;
    if book.peers.len() >= MAX_PEERS {
        return Err(format!("peer 已达上限 {MAX_PEERS}，无法分配新地址"));
    }
    roster::next_address(&book).map_err(|error| format!("地址分配失败: {error}"))
}

/// Whether this node may allocate a brand-new address (ticket 026).
///
/// A node that already has peers must be connected to at least one of them
/// (with the authenticated control stream up, i.e. roster synced) before it
/// can hand out the next address; otherwise it would allocate from a stale
/// address book. The initial creator (`.1`) with no peers may invite the very
/// first member.
fn may_allocate_new_address(
    config: &NetworkConfig,
    snapshot: &StatusSnapshot,
) -> Result<(), String> {
    if config.peers.is_empty() {
        if config.virtual_ip.to_string() == "10.77.0.1" {
            return Ok(());
        }
        return Err(
            "本机尚无 peer，且不是初始创建方 .1；请先用 `join` 加入网络，再由邀请方分配地址"
                .to_string(),
        );
    }
    let synced = snapshot
        .peers
        .iter()
        .any(|peer| peer.state == SessionState::Connected && peer.control_available);
    if synced {
        Ok(())
    } else {
        Err(
            "本机已有 peer，但当前没有已连接并完成地址簿同步的 peer；请先连接后再分配新地址"
                .to_string(),
        )
    }
}

/// Bare `invite`: allocate the next sequential address, then invite it (020).
pub(super) fn pair_create(config: &NetworkConfig) -> Result<(), String> {
    let snapshot = fetch_snapshot()?;
    may_allocate_new_address(config, &snapshot)?;
    let runtime_peers: Vec<VirtualIp> = snapshot.peers.iter().map(|peer| peer.peer).collect();
    let peer = allocate_next_peer(config, &runtime_peers)?;
    println!("已分配地址: {peer}");
    pair_create_for(peer)
}

/// `invite <IP>` and the allocated path: create an INVITE for `peer` without
/// allocating a new address, then show the REPLY flow and comparison code.
pub(super) fn pair_create_for(peer: VirtualIp) -> Result<(), String> {
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::CreateInvite,
    })?;
    let texts = handle_response(&response)?;
    let Some(invite) = texts.invite.as_deref() else {
        return Err("引擎没有返回 INVITE".to_string());
    };
    if let Ok(envelope) = decode_envelope(invite) {
        if let Some(summary) = envelope.address_summary() {
            println!("{summary}\n");
        }
    }
    println!("把上面的 INVITE 发给对方。");
    let reply = super::prompt("对方回复后粘贴 REPLY（直接回车跳过）: ")?;
    if reply.is_empty() {
        println!("已生成 INVITE；稍后可再执行 `invite` 继续。");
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

/// Last-octet display (`.3`) used by the actionable address-mismatch error.
fn dotted(ip: VirtualIp) -> String {
    format!(".{}", ip.get().octets()[3])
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
            return Err(format!(
                "INVITE 分配给 {}，但本机配置为 {}；请先运行 config set-address {} 再重试",
                dotted(assigned),
                dotted(config.virtual_ip),
                assigned
            ));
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
        return Err("引擎没有返回 REPLY".to_string());
    }
    println!("把上面的 REPLY 发给对方。");
    confirm_pairing(remote_ip)?;
    println!("地址簿已从 INVITE 导入。");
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
    fn allocator_starts_at_two_and_counts_runtime_peers() {
        let config = config("10.77.0.1", &[]);
        assert_eq!(allocate_next_peer(&config, &[]).unwrap(), ip("10.77.0.2"));
        assert_eq!(
            allocate_next_peer(&config, &[ip("10.77.0.2"), ip("10.77.0.3")]).unwrap(),
            ip("10.77.0.4")
        );
    }

    #[test]
    fn allocator_never_reuses_a_hole() {
        let config = config("10.77.0.1", &["10.77.0.2", "10.77.0.4"]);
        assert_eq!(allocate_next_peer(&config, &[]).unwrap(), ip("10.77.0.5"));
    }

    #[test]
    fn allocator_refuses_when_the_peer_cap_is_reached() {
        let config = config(
            "10.77.0.1",
            &[
                "10.77.0.2",
                "10.77.0.3",
                "10.77.0.4",
                "10.77.0.5",
                "10.77.0.6",
                "10.77.0.7",
                "10.77.0.8",
                "10.77.0.9",
            ],
        );
        let error = allocate_next_peer(&config, &[]).unwrap_err();
        assert!(error.contains("上限"), "{error}");
    }

    fn peer_status(
        address: VirtualIp,
        state: SessionState,
        control_available: bool,
    ) -> StatusSnapshot {
        StatusSnapshot {
            engine: net_core::domain::EngineState::Running,
            peers: vec![net_core::actor::PeerStatus {
                peer: address,
                state,
                generation: None,
                rtt_ms: None,
                stats: Default::default(),
                origin: Default::default(),
                introduced_by: None,
                control_available,
            }],
            drop_unknown_destination: 0,
            drop_invalid: 0,
            introduction: Default::default(),
        }
    }

    #[test]
    fn dotted_addresses_use_only_the_last_octet() {
        assert_eq!(dotted(ip("10.77.0.1")), ".1");
        assert_eq!(dotted(ip("10.77.0.254")), ".254");
    }

    #[test]
    fn join_with_a_mismatched_assigned_address_points_at_config_set_address() {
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
            "INVITE 分配给 .3，但本机配置为 .2；请先运行 config set-address 10.77.0.3 再重试"
        );
    }

    #[test]
    fn only_the_initial_creator_may_invite_without_any_peers() {
        let creator = config("10.77.0.1", &[]);
        assert_eq!(
            may_allocate_new_address(
                &creator,
                &peer_status(ip("10.77.0.1"), SessionState::Idle, false)
            ),
            Ok(())
        );

        // A joiner that has not imported a roster yet cannot allocate.
        let joiner = config("10.77.0.2", &[]);
        let error = may_allocate_new_address(
            &joiner,
            &peer_status(ip("10.77.0.2"), SessionState::Idle, false),
        )
        .unwrap_err();
        assert!(error.contains("join"), "{error}");
    }

    #[test]
    fn a_node_with_peers_must_be_connected_and_synced_before_allocating() {
        let config = config("10.77.0.1", &["10.77.0.2"]);
        // Not connected yet.
        let error = may_allocate_new_address(
            &config,
            &peer_status(ip("10.77.0.2"), SessionState::Idle, false),
        )
        .unwrap_err();
        assert!(error.contains("先连接"), "{error}");

        // Connected but the control stream (roster sync) is not up yet.
        let error = may_allocate_new_address(
            &config,
            &peer_status(ip("10.77.0.2"), SessionState::Connected, false),
        )
        .unwrap_err();
        assert!(error.contains("同步"), "{error}");

        // Connected with the authenticated control stream available.
        assert_eq!(
            may_allocate_new_address(
                &config,
                &peer_status(ip("10.77.0.2"), SessionState::Connected, true),
            ),
            Ok(())
        );
    }
}
