//! Pairing, status and disconnect actions over the local control socket.
//!
//! These reuse the same `Command`/`Event` flow as the subcommands; no SDK call
//! is duplicated. Manual pairing trusts the out-of-band INVITE/REPLY exchange:
//! after the REPLY the local comparison code is confirmed automatically, with
//! no 6-digit human prompt and no application-level timeout (ticket 031).

use net_core::actor::StatusSnapshot;
use net_core::config::{NetworkConfig, VirtualIp};
use net_core::control::ControlResponse;
use net_core::credential::JoinReceipt;
use net_core::domain::{Command as CoreCommand, Event, PairAction, PairingPrompt};
use net_core::error::{NetError, PairingError};
use net_core::pairing::{address_mismatch_message, decode_envelope};
use net_core::reservation::ReservationState;

use crate::client::{self, ClientError, INVITE_NEXT_STEP};
use crate::labels::{reservation_state_zh, session_state_zh};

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

/// Bare `invite`: ask the actor to reuse the sole acknowledged reservation.
///
/// Ticket 034: the connection stage never allocates or recommends an address.
/// The actor resolves the reservation from its live table; the CLI only prints
/// the copy/paste INVITE text.
pub(super) fn pair_create() -> Result<(), String> {
    let response = send_command(CoreCommand::CreateNewInvite)?;
    let texts = handle_response(&response)?;
    let Some(peer) = texts.peer else {
        return Err("引擎没有返回 INVITE".to_string());
    };
    if texts.invite.is_none() {
        return Err("引擎没有返回 INVITE".to_string());
    }
    continue_invite(peer)
}

/// `invite <IP>`: reuse the configured or already reserved address for `peer`.
pub(super) fn pair_create_for(peer: VirtualIp) -> Result<(), String> {
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::CreateInvite,
    })?;
    let texts = handle_response(&response)?;
    if texts.invite.is_none() {
        return Err("引擎没有返回 INVITE".to_string());
    }
    continue_invite(peer)
}

/// Show the INVITE, take the REPLY and drive automatic confirmation.
///
/// The wait has no timeout. The user can cancel by pressing Enter (or an
/// explicit cancel from another terminal); a malformed REPLY is re-prompted
/// without regenerating the INVITE.
fn continue_invite(peer: VirtualIp) -> Result<(), String> {
    // Ticket 034: the connection stage prints only the copy/paste INVITE and
    // one line telling the peer to run `join`. No configuration address,
    // credential or config-stage wording appears here.
    println!("{INVITE_NEXT_STEP}");
    wait_for_reply(peer)
}

/// Take the REPLY and drive automatic confirmation after the INVITE has
/// already been printed (ticket 037: `reserve ack` already printed it).
fn wait_for_reply(peer: VirtualIp) -> Result<(), String> {
    loop {
        let reply = super::prompt("对方回复后粘贴 REPLY（直接回车取消）: ")?;
        if reply.is_empty() {
            let _ = send_command(CoreCommand::CancelPairing { peer });
            println!("已取消本次邀请。");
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
    // Ticket 034: the joiner keeps the address already written by
    // `config init`. The INVITE must not need to assign one; a roster-bearing
    // INVITE must name this address. A legacy `assigned_ip` is still decoded,
    // but a mismatch tells the user to have the inviter re-invite the same
    // reservation address -- never to change this node's configuration. The
    // engine repeats the check authoritatively.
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
    if let Some(roster) = &envelope.roster {
        if !roster.contains(&config.virtual_ip) {
            return Err(format!(
                "INVITE 的地址簿不包含本机配置地址 {}；连接阶段不分配地址，请让邀请方使用同一预留地址重新 invite",
                config.virtual_ip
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

/// `reserve` / `reserve new`: config-stage address reservation. The engine
/// allocates, writes `Offered`, broadcasts to connected members, and returns
/// only the short `p2pjoin1:` credential (tickets 033/036).
///
/// Bare `reserve` refuses to allocate when an active local reservation already
/// exists; `reserve new` is the explicit opt-in for another joiner.
pub(super) fn reserve_create(force_new: bool) -> Result<(), String> {
    if !force_new {
        let snapshot = fetch_snapshot()?;
        if client::has_active_local_reservation(&snapshot) {
            print!("{}", client::reservations_report(&snapshot));
            println!(
                "本机已有活跃本地预留；裸 `reserve` 不会再次分配。请用 `reserve list` 查看，\
                 `reserve ack` 确认回执，`reserve cancel <IP>` 释放，或显式 `reserve new` 为另一个加入方新建。"
            );
            return Ok(());
        }
    }
    let command = if force_new {
        CoreCommand::ReserveNew
    } else {
        CoreCommand::Reserve
    };
    let response = send_command(command)?;
    handle_reservation_response(&response)
}

/// `reserve ack [<RECEIPT>]`: use an inline receipt verbatim, or prompt for
/// the joiner's `p2pack1:` receipt and advance the owner reservation to
/// `Acknowledged`. Still no roster/peer change.
///
/// Ticket 036: inline receipts keep their original case. Empty input, EOF and
/// `q` cancel the interactive prompt without writing.
///
/// Ticket 037: a successful engine-mode acknowledgement also generates the
/// connection-stage INVITE for the same address; it is printed in a clearly
/// separated section. If generation failed, the acknowledgement is still
/// printed first and the actionable error is returned.
pub(super) fn reserve_ack(receipt: Option<String>) -> Result<(), String> {
    let receipt = match receipt {
        Some(receipt) => receipt,
        None => {
            let receipt = super::prompt("粘贴加入方回传的 p2pack1: 回执（直接回车取消）: ")?;
            if super::is_cancel_input(&receipt) {
                println!("已取消，未确认任何回执。");
                return Ok(());
            }
            receipt
        }
    };
    let response = send_command(CoreCommand::ReserveAck { receipt })?;
    client::print_reserve_ack_events(&response.events);
    if let Some(error) = &response.error {
        return Err(format!("引擎返回错误：{error}"));
    }
    // `reserve ack` replaces the old separate `invite`: after printing the
    // connection-stage INVITE, wait for the joiner's REPLY and confirm, just
    // like `invite` did. Empty input cancels without touching the reservation.
    let peer = response.events.iter().find_map(|event| match event {
        Event::PairingPrompt(PairingPrompt::Invite { peer, .. }) => Some(*peer),
        _ => None,
    });
    if let Some(peer) = peer {
        wait_for_reply(peer)?;
    }
    Ok(())
}

/// What the "邀请新成员" wizard continues with after listing reservations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WizardChoice {
    /// Use an already persisted active local reservation.
    Existing(VirtualIp),
    /// Explicitly create a new reservation.
    New,
}

/// Map the user's choice to a reservation, never picking silently.
///
/// With zero reservations the only option is a new one; a single reservation
/// may be continued without an extra choice; several reservations require an
/// explicit 1-based index or `n`/`new` for a new one (ticket 037).
fn choose_reservation(
    active: &[(VirtualIp, ReservationState)],
    input: &str,
) -> Result<WizardChoice, String> {
    let input = input.trim();
    if input.eq_ignore_ascii_case("n") || input.eq_ignore_ascii_case("new") || input == "新建" {
        return Ok(WizardChoice::New);
    }
    if input.is_empty() {
        return match active {
            [] => Ok(WizardChoice::New),
            [only] => Ok(WizardChoice::Existing(only.0)),
            many => {
                let list = many
                    .iter()
                    .map(|(peer, state)| format!("{peer}（{}）", reservation_state_zh(*state)))
                    .collect::<Vec<_>>()
                    .join("、");
                Err(format!(
                    "本机有多个活跃预留：{list}；请显式输入序号选择，或输入 n 新建预留；不会自动选择。"
                ))
            }
        };
    }
    let index = input.parse::<usize>().map_err(|_| "无效序号".to_string())?;
    let Some(index) = index.checked_sub(1) else {
        return Err("无效序号：请从 1 开始".to_string());
    };
    active
        .get(index)
        .map(|(peer, _)| WizardChoice::Existing(*peer))
        .ok_or_else(|| "无效序号：超出范围".to_string())
}

/// Refuse to acknowledge a receipt that belongs to another reservation, so an
/// earlier explicit choice cannot be silently overridden (ticket 037).
fn ensure_receipt_matches(text: &str, expected: VirtualIp) -> Result<(), String> {
    let receipt = JoinReceipt::decode(text).map_err(|error| format!("回执无效：{error}"))?;
    if receipt.assigned() != expected {
        return Err(format!(
            "回执属于地址 {}，但你选择了 {}；请重新选择或粘贴对应回执，未确认任何回执。",
            receipt.assigned(),
            expected
        ));
    }
    Ok(())
}

/// "邀请新成员" wizard: chain the existing config-stage commands
/// (`reserve` -> receipt -> `reserve ack`) and let `reserve ack` print the
/// connection-stage INVITE (ticket 037).
///
/// It only orchestrates and prompts: every step persists through the actor,
/// an empty line cancels, and failures stop the wizard. It never auto-connects
/// or persists trust; the joiner still runs `join` explicitly.
pub(super) fn invite_wizard() -> Result<(), String> {
    println!("邀请新成员向导（配置阶段 → 连接阶段；每步可直接回车取消，失败即停止）。");
    let snapshot = fetch_snapshot()?;
    let active: Vec<(VirtualIp, ReservationState)> = snapshot
        .reservations
        .iter()
        .filter(|entry| entry.owner && entry.state.is_active())
        .map(|entry| (entry.peer, entry.state))
        .collect();

    let choice = if active.is_empty() {
        println!("本机没有活跃本地预留，先在配置阶段新建一条。");
        WizardChoice::New
    } else if active.len() == 1 {
        println!(
            "使用已有预留 {}（{}）。",
            active[0].0,
            reservation_state_zh(active[0].1)
        );
        WizardChoice::Existing(active[0].0)
    } else {
        println!("本机有多个活跃预留，请显式选择：");
        for (index, (peer, state)) in active.iter().enumerate() {
            println!(
                "  {}) {}（{}）",
                index + 1,
                peer,
                reservation_state_zh(*state)
            );
        }
        let answer = super::prompt("选择序号，或输入 n 新建预留（直接回车取消）: ")?;
        if super::is_cancel_input(&answer) {
            println!("已取消，未做任何更改。");
            return Ok(());
        }
        choose_reservation(&active, &answer)?
    };

    if choice == WizardChoice::New {
        // `reserve new` is the explicit opt-in when a local reservation already
        // exists; bare `reserve` otherwise.
        reserve_create(!active.is_empty())?;
    }

    let receipt = super::prompt(
        "让加入方运行 `config init` 并粘贴凭证；收到 p2pack1: 回执后粘贴到这里（直接回车取消）: ",
    )?;
    if super::is_cancel_input(&receipt) {
        println!("已取消，未确认任何回执。");
        println!("预留保留为半预留，不会自动释放；如需释放请用 `reserve list` 找到地址后 `reserve cancel <IP>`。");
        return Ok(());
    }
    if let WizardChoice::Existing(expected) = choice {
        ensure_receipt_matches(&receipt, expected)?;
    }
    reserve_ack(Some(receipt))?;
    println!("向导完成：上面的连接 INVITE 发给加入方，由其启动引擎后 `join`。");
    Ok(())
}

/// `reserve list`: list active local/remote reservations.
pub(super) fn show_reservations() -> Result<(), String> {
    let snapshot = fetch_snapshot()?;
    print!("{}", client::reservations_report(&snapshot));
    Ok(())
}

/// `reserve cancel <IP>`: explicit owner release; persisted then broadcast.
pub(super) fn reserve_cancel(peer: VirtualIp) -> Result<(), String> {
    let response = send_command(CoreCommand::ReserveCancel { peer })?;
    handle_reservation_response(&response)
}

/// `reserve forget <INVITER> <IP> [--yes]`: local-only removal of an orphan
/// remote reservation. Requires explicit confirmation unless `--yes` is given,
/// because the joiner may still be using the address.
pub(super) fn reserve_forget(inviter: VirtualIp, peer: VirtualIp, yes: bool) -> Result<(), String> {
    if !yes {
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
    }
    let response = send_command(CoreCommand::ReserveForget { inviter, peer })?;
    handle_reservation_response(&response)
}

fn handle_reservation_response(response: &ControlResponse) -> Result<(), String> {
    // Reservation commands emit the same credential/state events as the pairing
    // flow; reuse one renderer so their wording and persistence markers match.
    handle_response(response).map(|_| ())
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
    use net_core::credential::{JoinCredential, JoinNonce};
    use net_core::pairing::encode_invite_v2;
    use net_core::reservation::ReservationState;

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
    fn connection_stage_text_does_not_mix_in_config_stage_steps() {
        for forbidden in ["p2pjoin1", "config init", "reserve"] {
            assert!(
                !INVITE_NEXT_STEP.contains(forbidden),
                "connection-stage invite output must not mention {forbidden:?}: {INVITE_NEXT_STEP}"
            );
        }
        assert!(!crate::client::RESERVE_ACK_CONNECTION_HEADER.contains("config init"));
        assert!(!crate::client::RESERVE_ACK_CONNECTION_HEADER.contains("reserve"));
    }

    #[test]
    fn join_with_a_legacy_mismatched_assigned_address_asks_the_inviter_to_reinvite() {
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
        assert!(error.contains("重新执行 invite"), "{error}");
        assert!(!error.contains("config set-address"), "{error}");
    }

    #[test]
    fn join_with_a_roster_only_invite_uses_the_configured_address() {
        let config = config("10.77.0.2", &["10.77.0.1"]);
        let invite = net_core::pairing::encode_invite_roster(
            "sdk-invite",
            ip("10.77.0.1"),
            &[ip("10.77.0.1"), ip("10.77.0.2")],
        );
        let envelope = decode_envelope(&invite).expect("valid invite");
        assert_eq!(envelope.assigned_ip, None);
        assert!(envelope.roster.is_some());
        // The actor performs the authoritative validation; this test only
        // asserts the pre-check accepts a roster naming the local address.
        assert!(envelope
            .roster
            .as_ref()
            .is_some_and(|roster| roster.contains(&config.virtual_ip)));
    }

    #[test]
    fn join_with_a_roster_missing_the_local_address_asks_for_a_reinvite() {
        let config = config("10.77.0.2", &["10.77.0.1"]);
        let invite = net_core::pairing::encode_invite_roster(
            "sdk-invite",
            ip("10.77.0.1"),
            &[ip("10.77.0.1"), ip("10.77.0.3")],
        );
        let error = pair_join(&config, &invite).unwrap_err();
        assert!(error.contains("不包含本机配置地址"), "{error}");
        assert!(error.contains("重新 invite"), "{error}");
        assert!(!error.contains("config set-address"), "{error}");
    }

    /// Ticket 037: with several active reservations the wizard must never pick
    /// silently; every invalid or empty choice is rejected.
    #[test]
    fn wizard_requires_an_explicit_choice_when_several_reservations_exist() {
        let active = vec![
            (ip("10.77.0.2"), ReservationState::Offered),
            (ip("10.77.0.3"), ReservationState::Acknowledged),
        ];
        for silent in ["", "  "] {
            let error = choose_reservation(&active, silent).unwrap_err();
            assert!(error.contains("显式"), "{error}");
            assert!(error.contains("10.77.0.2"), "{error}");
            assert!(error.contains("10.77.0.3"), "{error}");
        }
        for invalid in ["0", "3", "-1", "nope"] {
            assert!(
                choose_reservation(&active, invalid).is_err(),
                "{invalid:?} must be rejected"
            );
        }
        assert_eq!(
            choose_reservation(&active, "2").unwrap(),
            WizardChoice::Existing(ip("10.77.0.3"))
        );
        assert_eq!(
            choose_reservation(&active, "new").unwrap(),
            WizardChoice::New
        );
    }

    #[test]
    fn wizard_uses_a_single_reservation_and_creates_one_when_none_exists() {
        let one = vec![(ip("10.77.0.2"), ReservationState::Offered)];
        assert_eq!(
            choose_reservation(&one, "").unwrap(),
            WizardChoice::Existing(ip("10.77.0.2"))
        );
        assert_eq!(choose_reservation(&[], "").unwrap(), WizardChoice::New);
    }

    #[test]
    fn wizard_rejects_a_receipt_for_a_different_reservation() {
        let credential = JoinCredential::new(
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            vec![ip("10.77.0.1"), ip("10.77.0.2")],
            JoinNonce::from_bytes([3; 8]),
        )
        .expect("credential");
        let receipt = credential.receipt(JoinNonce::from_bytes([4; 8])).encode();
        ensure_receipt_matches(&receipt, ip("10.77.0.2")).expect("matching receipt");
        let error = ensure_receipt_matches(&receipt, ip("10.77.0.3")).unwrap_err();
        assert!(error.contains("10.77.0.2"), "{error}");
        assert!(error.contains("10.77.0.3"), "{error}");
    }
}
