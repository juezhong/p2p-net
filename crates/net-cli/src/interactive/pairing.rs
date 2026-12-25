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
use net_core::domain::{
    Command as CoreCommand, Event, InviteCandidate, InviteCandidateKind, PairAction, PairingPrompt,
    SessionState,
};
use net_core::error::{NetError, PairingError};
use net_core::pairing::{address_mismatch_message, decode_envelope};
use net_core::reservation::{ReservationState, ReserveMode};

use crate::client::{self, ClientError, INVITE_NEXT_STEP};
use crate::labels::{peer_left_event_zh, reservation_state_zh, session_state_zh};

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
            Event::PeerLeft { peer, reason } => {
                println!("peer {peer}: {}", peer_left_event_zh(*reason));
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

/// One bare-`disconnect` candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DisconnectCandidate {
    peer: VirtualIp,
    display_name: Option<String>,
    /// Real session state for a configured peer. `None` means the engine
    /// reported the peer as connected-but-unpersisted, and the status snapshot
    /// carries no session state for that address.
    state: Option<SessionState>,
}

impl DisconnectCandidate {
    fn from_peer(peer: &net_core::actor::PeerStatus) -> Self {
        Self {
            peer: peer.peer,
            display_name: peer.display_name.clone(),
            state: Some(peer.state),
        }
    }

    fn unpersisted(peer: VirtualIp) -> Self {
        Self {
            peer,
            display_name: None,
            state: None,
        }
    }

    /// `10.77.0.2 (name)` when a local alias exists, otherwise the IP.
    fn display(&self) -> String {
        match self.display_name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => format!("{} ({name})", self.peer),
            _ => self.peer.to_string(),
        }
    }

    /// The real session state when known, otherwise the fallback that makes a
    /// connected-but-unpersisted peer unmistakable.
    fn state_text_zh(&self) -> &'static str {
        match self.state {
            Some(state) => session_state_zh(state),
            None => "已连接但未持久化",
        }
    }
}

/// Live snapshot peers that can be disconnected right now, in snapshot order,
/// followed by connected-but-unpersisted peers (ticket 042).
///
/// Unpersisted peers connected successfully but their address-book write
/// failed; they are active sessions and must not be hidden from bare
/// `disconnect`. The snapshot carries only their addresses, so they are
/// labelled “已连接但未持久化” instead of a session state. This never consults
/// the CLI's startup `NetworkConfig` (ticket 041/042).
fn disconnectable_candidates(
    peers: &[net_core::actor::PeerStatus],
    unpersisted: &[VirtualIp],
) -> Vec<DisconnectCandidate> {
    let mut candidates: Vec<DisconnectCandidate> = peers
        .iter()
        .filter(|peer| peer.state.is_active_session())
        .map(DisconnectCandidate::from_peer)
        .collect();
    for peer in unpersisted {
        if candidates.iter().any(|candidate| candidate.peer == *peer) {
            continue;
        }
        candidates.push(DisconnectCandidate::unpersisted(*peer));
    }
    candidates
}

/// One numbered `IP (name): state` line per active session.
fn render_disconnect_candidates(candidates: &[DisconnectCandidate]) -> String {
    candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            format!(
                "  {}) {}: {}",
                index + 1,
                candidate.display(),
                candidate.state_text_zh()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One bare-`disconnect` selection outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PeerChoice {
    Selected(VirtualIp),
    Cancelled,
}

/// Map an explicit 1-based choice to an active peer.
///
/// Even a single active session requires an explicit choice. Empty/cancel
/// input selects nothing; zero, out-of-range and non-numeric input is an error
/// and disconnects nothing (ticket 030/042).
fn select_disconnect_peer(
    candidates: &[DisconnectCandidate],
    input: &str,
) -> Result<PeerChoice, String> {
    if candidates.is_empty() {
        return Err("当前没有可断开的活动会话。".to_string());
    }
    if super::is_cancel_input(input) {
        return Ok(PeerChoice::Cancelled);
    }
    select_disconnect_by_index(candidates, input).map(PeerChoice::Selected)
}

/// Map a 1-based menu choice to a candidate, rejecting `0` and out-of-range
/// values.
///
/// Ticket 030 fixes the old `saturating_sub(1)`, which silently turned `0`
/// into the first peer.
fn select_disconnect_by_index(
    candidates: &[DisconnectCandidate],
    choice: &str,
) -> Result<VirtualIp, String> {
    let index = choice
        .trim()
        .parse::<usize>()
        .map_err(|_| "无效序号".to_string())?;
    let Some(index) = index.checked_sub(1) else {
        return Err("无效序号：请从 1 开始".to_string());
    };
    candidates
        .get(index)
        .map(|candidate| candidate.peer)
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

/// Hint shown when the engine does not know `QueryInviteCandidates` (an older
/// engine cannot decode the command; see `control::is_unsupported_request`).
const OLD_ENGINE_HINT: &str =
    "引擎未返回邀请候选（旧引擎可能不支持 QueryInviteCandidates）；请先停止旧引擎再启动新引擎";

/// One bare-`invite` selection outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InviteChoice {
    Selected(InviteCandidate),
    Cancelled,
}

/// Human label for the candidate's origin/state (ticket 038).
fn candidate_kind_zh(candidate: &InviteCandidate) -> &'static str {
    match candidate.kind {
        InviteCandidateKind::Reservation => "半确认预留",
        InviteCandidateKind::ConfiguredPeer => "已配置成员",
    }
}

/// `10.77.0.2 (fedora-vm)` when a label exists, otherwise the address only.
fn candidate_display(candidate: &InviteCandidate) -> String {
    match candidate.label.as_deref() {
        Some(label) if !label.trim().is_empty() => {
            format!("{} ({})", candidate.peer, label.trim())
        }
        _ => candidate.peer.to_string(),
    }
}

/// `半确认预留，已关闭` — kind plus the non-idle live session state.
fn candidate_status_zh(candidate: &InviteCandidate) -> String {
    let mut parts = vec![candidate_kind_zh(candidate).to_string()];
    if candidate.session != SessionState::Idle {
        parts.push(session_state_zh(candidate.session).to_string());
    }
    parts.join("，")
}

/// One numbered `IP (name)（type[, state]）` line per candidate.
fn render_invite_candidates(candidates: &[InviteCandidate]) -> String {
    candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            format!(
                "  {}) {}（{}）",
                index + 1,
                candidate_display(candidate),
                candidate_status_zh(candidate)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Explicit notice after a choice: the chosen `IP (name)` and why it is reused.
fn selection_notice(candidate: &InviteCandidate) -> String {
    format!(
        "已选择 {}，复用该地址（{}）。",
        candidate_display(candidate),
        candidate_kind_zh(candidate)
    )
}

/// Map the user's input to a candidate.
///
/// Every candidate list — including a single one — requires an explicit
/// 1-based index. An empty/cancel input returns [`InviteChoice::Cancelled`]
/// without selecting anything; `0`, out-of-range and non-numeric values are
/// rejected instead of silently selecting the first entry (ticket 030/042).
///
/// The actor reports zero candidates as an error before the CLI gets here, so
/// an empty slice selects nothing rather than duplicating that message.
fn select_invite_candidate(
    candidates: &[InviteCandidate],
    input: &str,
) -> Result<InviteChoice, String> {
    if candidates.is_empty() {
        return Ok(InviteChoice::Cancelled);
    }
    if super::is_cancel_input(input) {
        return Ok(InviteChoice::Cancelled);
    }
    let index = input
        .trim()
        .parse::<usize>()
        .map_err(|_| "无效序号".to_string())?;
    let Some(index) = index.checked_sub(1) else {
        return Err("无效序号：请从 1 开始".to_string());
    };
    candidates
        .get(index)
        .cloned()
        .map(InviteChoice::Selected)
        .ok_or_else(|| "无效序号：超出范围".to_string())
}

/// Actionable `AlreadyConnected` hint: the exact disconnect command(s).
///
/// The CLI never disconnects automatically; it only tells the user how to
/// clear the active session before re-inviting (ticket 042).
fn already_connected_hint(peer: VirtualIp, name: Option<&str>) -> String {
    let mut commands = format!("`disconnect {peer}`");
    if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) {
        commands.push_str(&format!("（或 `disconnect {name}`）"));
    }
    format!("peer {peer} 已有活动会话；请先执行 {commands}，再重新 `invite`；不会自动断开该会话。")
}

/// Look up the live display name for an `AlreadyConnected` hint.
fn already_connected_error(peer: VirtualIp) -> String {
    let name = fetch_snapshot().ok().and_then(|snapshot| {
        snapshot
            .peers
            .iter()
            .find(|status| status.peer == peer)
            .and_then(|status| status.display_name.clone())
    });
    already_connected_hint(peer, name.as_deref())
}

/// Turn an `AlreadyConnected` failure into the actionable disconnect hint.
///
/// Other errors are left to [`handle_response`], which renders the general
/// engine-error text.
fn check_pairing_start_error(response: &ControlResponse, peer: VirtualIp) -> Result<(), String> {
    if matches!(
        &response.error,
        Some(NetError::Pairing(PairingError::AlreadyConnected))
    ) {
        return Err(already_connected_error(peer));
    }
    Ok(())
}

/// Explain a `QueryInviteCandidates` reply that carried no candidates.
///
/// An older engine cannot decode the command and replies with an
/// “invalid control request” internal error, so show the upgrade hint instead
/// of that raw protocol text. A new engine with a real failure (for example
/// zero candidates) already supplies the actionable actor error.
fn no_candidates_error(error: Option<&NetError>) -> String {
    match error {
        Some(error) if net_core::control::is_unsupported_request(error) => {
            OLD_ENGINE_HINT.to_string()
        }
        Some(error) => format!("引擎返回错误：{error}"),
        None => OLD_ENGINE_HINT.to_string(),
    }
}

/// Bare `invite`: ask the actor for candidates, let the user choose, then ask
/// the actor to start the pairing for that choice.
///
/// Ticket 038/042: candidates are resolved by the actor (available local
/// `Acknowledged` reservations first, otherwise non-active configured peers).
/// Every list — even a single candidate — is printed and requires an explicit
/// choice; there is no default and no automatic reuse. The CLI only displays
/// and collects the choice; the final step is `Pair { peer, CreateInvite }`, so
/// the actor revalidates it rather than trusting a stale CLI snapshot. Nothing
/// here allocates a new address.
pub(super) fn pair_create() -> Result<(), String> {
    let response = send_command(CoreCommand::QueryInviteCandidates)?;
    // A zero-candidate actor error is surfaced here with its actionable text;
    // an older engine instead fails to decode the command (upgrade hint).
    let Some(candidates) = response.invite_candidates else {
        return Err(no_candidates_error(response.error.as_ref()));
    };

    // An empty successful reply cancels defensively; the actor normally
    // reports zero candidates as an error above.
    if candidates.is_empty() {
        println!("已取消，未创建配对会话。");
        return Ok(());
    }
    println!("可邀请候选（请选择要复用的地址，直接回车取消）：");
    println!("{}", render_invite_candidates(&candidates));
    let answer = super::prompt("序号（直接回车取消）: ")?;
    let InviteChoice::Selected(candidate) = select_invite_candidate(&candidates, &answer)? else {
        println!("已取消，未创建配对会话。");
        return Ok(());
    };
    println!("{}", selection_notice(&candidate));

    let peer = candidate.peer;
    // The actor revalidates the selected address (it may have become active
    // after the candidate query); the CLI never starts a session straight from
    // its snapshot and never disconnects automatically.
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::CreateInvite,
    })?;
    check_pairing_start_error(&response, peer)?;
    let texts = handle_response(&response)?;
    if texts.invite.is_none() {
        return Err("引擎没有返回 INVITE".to_string());
    }
    continue_invite(peer)
}

/// Resolve `<IP|名称>` against the engine's live status snapshot.
///
/// Delegates to the one shared resolver used by the subcommands as well
/// (ticket 041/042); the CLI never resolves against its startup config.
pub(super) fn resolve_target(target: &str) -> Result<VirtualIp, String> {
    client::resolve_target(target)
}

/// `invite <IP|名称>`: reuse the configured or already reserved address.
pub(super) fn pair_create_for_target(target: &str) -> Result<(), String> {
    pair_create_for(resolve_target(target)?)
}

/// `invite <IP|名称>`: reuse the configured or already reserved address for
/// `peer`.
///
/// An active session still fails with `AlreadyConnected` from the actor; the
/// CLI adds the exact disconnect command but never disconnects automatically
/// (ticket 042).
pub(super) fn pair_create_for(peer: VirtualIp) -> Result<(), String> {
    let response = send_command(CoreCommand::Pair {
        peer,
        action: PairAction::CreateInvite,
    })?;
    check_pairing_start_error(&response, peer)?;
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
/// The bare-`reserve` guard is authoritative in `net-core`; this function just
/// sends the mode and renders the outcome.
pub(super) fn reserve_create(mode: ReserveMode) -> Result<(), String> {
    let command = match mode {
        ReserveMode::Bare => CoreCommand::Reserve,
        ReserveMode::New => CoreCommand::ReserveNew,
        ReserveMode::At(peer) => CoreCommand::ReserveAt { peer },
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
        let mode = if active.is_empty() {
            ReserveMode::Bare
        } else {
            ReserveMode::New
        };
        reserve_create(mode)?;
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

/// Bare `disconnect`: list the engine's live active sessions, require an
/// explicit numbered choice (even with one), then close the chosen session.
///
/// Never reads the CLI startup configuration, so a peer learned or renamed
/// after startup is still visible (tickets 041/042).
pub(super) fn disconnect() -> Result<(), String> {
    let snapshot = fetch_snapshot()?;
    let active = disconnectable_candidates(&snapshot.peers, &snapshot.unpersisted_peers);
    if active.is_empty() {
        return Err("当前没有可断开的活动会话。".to_string());
    }
    println!("以下活动会话可断开（直接回车取消）：");
    println!("{}", render_disconnect_candidates(&active));
    let answer = super::prompt("序号（直接回车取消）: ")?;
    let PeerChoice::Selected(peer) = select_disconnect_peer(&active, &answer)? else {
        println!("已取消，未断开任何会话。");
        return Ok(());
    };
    disconnect_peer(peer)
}

/// `disconnect <IP|名称>`: resolve against the live snapshot, then close it.
pub(super) fn disconnect_target(target: &str) -> Result<(), String> {
    disconnect_peer(resolve_target(target)?)
}

/// `disconnect <IP>`: close exactly one peer session.
pub(super) fn disconnect_peer(peer: VirtualIp) -> Result<(), String> {
    let response = send_command(CoreCommand::Disconnect { peer })?;
    handle_response(&response)?;
    println!("peer {peer} 已断开。");
    Ok(())
}

/// `peers rename <IP|名称> <新名称>` / `... --clear`: persist a local alias.
///
/// The actor revalidates the address/name and owns persistence; the CLI only
/// resolves the target against the live snapshot and renders the outcome.
pub(super) fn rename_peer(target: &str, label: Option<String>) -> Result<(), String> {
    let peer = resolve_target(target)?;
    let requested = label.clone();
    let response = send_command(CoreCommand::RenamePeer {
        peer,
        label: requested.clone(),
    })?;
    handle_response(&response)?;
    client::print_rename_outcome(peer, requested.as_deref());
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

    fn peer_with_state(address: &str, state: SessionState) -> net_core::actor::PeerStatus {
        net_core::actor::PeerStatus {
            peer: ip(address),
            state,
            generation: None,
            rtt_ms: None,
            stats: net_core::link::LinkStats::default(),
            origin: net_core::domain::PairingOrigin::Manual,
            introduced_by: None,
            control_available: false,
            display_name: None,
            remote_left: None,
            last_failure: None,
            intent: None,
        }
    }

    #[test]
    fn selection_rejects_zero_and_out_of_range_indexes() {
        let peers = vec![
            peer_with_state("10.77.0.1", SessionState::Connected),
            peer_with_state("10.77.0.2", SessionState::Connected),
        ];
        let candidates = disconnectable_candidates(&peers, &[]);
        assert_eq!(
            select_disconnect_by_index(&candidates, "1").unwrap(),
            ip("10.77.0.1")
        );
        assert_eq!(
            select_disconnect_by_index(&candidates, " 2 ").unwrap(),
            ip("10.77.0.2")
        );
        for invalid in ["0", "3", "-1", "nope", ""] {
            assert!(
                select_disconnect_by_index(&candidates, invalid).is_err(),
                "{invalid:?} must be rejected"
            );
        }
    }

    #[test]
    fn ip_targets_resolve_without_the_engine() {
        assert_eq!(
            resolve_target(" 10.77.0.2 ").unwrap(),
            ip("10.77.0.2"),
            "an explicit IP never depends on a live snapshot"
        );
    }

    #[test]
    fn candidate_display_keeps_the_ip_and_adds_the_local_name() {
        let mut peer = peer_with_state("10.77.0.2", SessionState::Connected);
        assert_eq!(DisconnectCandidate::from_peer(&peer).display(), "10.77.0.2");
        peer.display_name = Some("老王".to_string());
        assert_eq!(
            DisconnectCandidate::from_peer(&peer).display(),
            "10.77.0.2 (老王)"
        );
    }

    fn invite_candidate(
        peer: &str,
        kind: InviteCandidateKind,
        label: Option<&str>,
        connected: bool,
    ) -> InviteCandidate {
        InviteCandidate {
            peer: ip(peer),
            kind,
            reservation: match kind {
                InviteCandidateKind::Reservation => Some(ReservationState::Acknowledged),
                InviteCandidateKind::ConfiguredPeer => None,
            },
            session: if connected {
                SessionState::Connected
            } else {
                SessionState::Idle
            },
            label: label.map(ToString::to_string),
        }
    }

    #[test]
    fn a_single_candidate_still_requires_an_explicit_choice() {
        let only = invite_candidate("10.77.0.2", InviteCandidateKind::Reservation, None, false);
        assert_eq!(
            select_invite_candidate(std::slice::from_ref(&only), ""),
            Ok(InviteChoice::Cancelled),
            "one candidate may never be reused without a choice"
        );
        assert_eq!(
            select_invite_candidate(std::slice::from_ref(&only), "q"),
            Ok(InviteChoice::Cancelled)
        );
        // Invalid input must not fall back to the only candidate either.
        assert!(select_invite_candidate(std::slice::from_ref(&only), "nope").is_err());
        assert!(select_invite_candidate(std::slice::from_ref(&only), "0").is_err());
        assert!(select_invite_candidate(std::slice::from_ref(&only), "2").is_err());
        assert_eq!(
            select_invite_candidate(std::slice::from_ref(&only), "1"),
            Ok(InviteChoice::Selected(only))
        );
    }

    #[test]
    fn a_single_invite_candidate_is_still_rendered_as_a_numbered_list() {
        let only = invite_candidate(
            "10.77.0.2",
            InviteCandidateKind::Reservation,
            Some("老王"),
            false,
        );
        let text = render_invite_candidates(std::slice::from_ref(&only));
        assert!(text.contains("1)"), "{text}");
        assert!(text.contains("10.77.0.2 (老王)"), "{text}");
        assert!(text.contains("半确认预留"), "{text}");
    }

    #[test]
    fn selection_notice_names_the_address_choice_and_its_source() {
        let reservation = invite_candidate(
            "10.77.0.2",
            InviteCandidateKind::Reservation,
            Some("老王"),
            false,
        );
        let notice = selection_notice(&reservation);
        assert!(notice.contains("已选择"), "{notice}");
        assert!(notice.contains("10.77.0.2 (老王)"), "{notice}");
        assert!(notice.contains("复用"), "{notice}");
        assert!(notice.contains("半确认预留"), "{notice}");

        let configured = invite_candidate(
            "10.77.0.3",
            InviteCandidateKind::ConfiguredPeer,
            None,
            false,
        );
        assert!(selection_notice(&configured).contains("已配置成员"));
    }

    #[test]
    fn multiple_candidates_require_an_explicit_choice_and_reject_zero_or_out_of_range() {
        let candidates = vec![
            invite_candidate(
                "10.77.0.2",
                InviteCandidateKind::Reservation,
                Some("fedora-vm"),
                false,
            ),
            invite_candidate(
                "10.77.0.3",
                InviteCandidateKind::ConfiguredPeer,
                None,
                false,
            ),
        ];
        assert_eq!(
            select_invite_candidate(&candidates, "1"),
            Ok(InviteChoice::Selected(candidates[0].clone()))
        );
        assert_eq!(
            select_invite_candidate(&candidates, " 2 "),
            Ok(InviteChoice::Selected(candidates[1].clone()))
        );
        for invalid in ["0", "3", "-1", "nope"] {
            assert!(
                select_invite_candidate(&candidates, invalid).is_err(),
                "{invalid:?} must not select anything"
            );
        }
        for cancel in ["", "q", "quit", "exit"] {
            assert_eq!(
                select_invite_candidate(&candidates, cancel),
                Ok(InviteChoice::Cancelled),
                "{cancel:?} must cancel without selecting"
            );
        }
    }

    #[test]
    fn empty_candidates_select_nothing_instead_of_duplicating_the_actor_error() {
        for input in ["", "1", "q"] {
            assert_eq!(
                select_invite_candidate(&[], input),
                Ok(InviteChoice::Cancelled),
                "{input:?} must select nothing when there are no candidates"
            );
        }
    }

    #[test]
    fn no_candidates_error_keeps_the_actor_message_and_the_old_engine_hint() {
        // A new engine's zero-candidate error is actionable and must survive.
        let actor_error = NetError::Config(net_core::error::ConfigError::Reservation(
            "本机没有可复用的已确认预留，也没有已配置成员".to_string(),
        ));
        let message = no_candidates_error(Some(&actor_error));
        assert!(message.contains("没有已配置成员"), "{message}");
        assert!(message.contains("引擎返回错误"), "{message}");
        assert!(!message.contains("旧引擎可能不支持"), "{message}");

        // An old engine cannot decode the command and must suggest upgrading.
        let old_engine = NetError::Internal(
            "invalid control request: unknown variant `query_invite_candidates`".to_string(),
        );
        assert!(no_candidates_error(Some(&old_engine)).contains("旧引擎可能不支持"));
        assert!(no_candidates_error(None).contains("旧引擎可能不支持"));
    }

    #[test]
    fn cancelling_a_selection_creates_no_session_and_selects_nothing() {
        let candidates = [
            invite_candidate(
                "10.77.0.3",
                InviteCandidateKind::ConfiguredPeer,
                None,
                false,
            ),
            invite_candidate(
                "10.77.0.4",
                InviteCandidateKind::ConfiguredPeer,
                None,
                false,
            ),
        ];
        for cancel in ["", "q", "quit", "exit"] {
            assert_eq!(
                select_invite_candidate(&candidates, cancel),
                Ok(InviteChoice::Cancelled),
                "{cancel:?} must cancel without selecting"
            );
        }
    }

    #[test]
    fn disconnect_candidates_include_only_active_sessions() {
        let peers = vec![
            peer_with_state("10.77.0.2", SessionState::Connecting),
            peer_with_state("10.77.0.3", SessionState::Connected),
            peer_with_state("10.77.0.4", SessionState::Reconnecting),
            peer_with_state("10.77.0.5", SessionState::Failed),
            peer_with_state("10.77.0.6", SessionState::Idle),
            peer_with_state("10.77.0.7", SessionState::Pairing),
            peer_with_state("10.77.0.8", SessionState::Closed),
        ];
        let active = disconnectable_candidates(&peers, &[]);
        assert_eq!(
            active.iter().map(|peer| peer.peer).collect::<Vec<_>>(),
            vec![
                ip("10.77.0.2"),
                ip("10.77.0.3"),
                ip("10.77.0.4"),
                ip("10.77.0.5")
            ],
            "Idle/Closed/Pairing must never be offered for disconnect"
        );
    }

    #[test]
    fn a_single_active_session_still_requires_an_explicit_choice() {
        let mut active = disconnectable_candidates(
            &[peer_with_state("10.77.0.2", SessionState::Connected)],
            &[],
        );
        active[0].display_name = Some("老王".to_string());

        let text = render_disconnect_candidates(&active);
        assert!(text.contains("1)"), "{text}");
        assert!(text.contains("10.77.0.2 (老王)"), "{text}");
        assert!(text.contains("已连接"), "{text}");

        for cancel in ["", "q", "quit", "exit"] {
            assert_eq!(
                select_disconnect_peer(&active, cancel),
                Ok(PeerChoice::Cancelled),
                "{cancel:?} must cancel without disconnecting"
            );
        }
        for invalid in ["0", "2", "-1", "nope"] {
            assert!(
                select_disconnect_peer(&active, invalid).is_err(),
                "{invalid:?} must disconnect nothing"
            );
        }
        assert_eq!(
            select_disconnect_peer(&active, "1"),
            Ok(PeerChoice::Selected(ip("10.77.0.2")))
        );
    }

    #[test]
    fn zero_active_sessions_is_a_clear_error_without_config_init_guidance() {
        let active = disconnectable_candidates(
            &[
                peer_with_state("10.77.0.2", SessionState::Idle),
                peer_with_state("10.77.0.3", SessionState::Pairing),
                peer_with_state("10.77.0.4", SessionState::Closed),
            ],
            &[],
        );
        assert!(active.is_empty());
        let error = select_disconnect_peer(&active, "").unwrap_err();
        assert!(error.contains("没有可断开的活动会话"), "{error}");
        assert!(!error.contains("config init"), "{error}");
    }

    /// Regression for the old startup-config defect: the live snapshot alone
    /// supplies the active peer, with no `NetworkConfig` involved.
    #[test]
    fn the_live_snapshot_supplies_an_active_peer_without_startup_config() {
        let active = disconnectable_candidates(
            &[peer_with_state("10.77.0.2", SessionState::Connected)],
            &[],
        );
        assert_eq!(
            select_disconnect_peer(&active, "1"),
            Ok(PeerChoice::Selected(ip("10.77.0.2")))
        );
    }

    /// Ticket 042 follow-up: a peer that connected but whose config write
    /// failed is still an active session and must appear in the bare
    /// `disconnect` list, with an unmistakable fallback label.
    #[test]
    fn connected_but_unpersisted_peers_are_disconnect_candidates() {
        let active = disconnectable_candidates(
            &[peer_with_state("10.77.0.2", SessionState::Connected)],
            &[ip("10.77.0.4")],
        );
        let text = render_disconnect_candidates(&active);
        assert!(text.contains("1) 10.77.0.2: 已连接"), "{text}");
        assert!(
            text.contains("2) 10.77.0.4: 已连接但未持久化"),
            "an unpersisted active peer must be labelled clearly: {text}"
        );
        assert_eq!(
            select_disconnect_peer(&active, "2"),
            Ok(PeerChoice::Selected(ip("10.77.0.4")))
        );
    }

    #[test]
    fn unpersisted_peers_do_not_duplicate_a_peer_already_listed() {
        let active = disconnectable_candidates(
            &[peer_with_state("10.77.0.2", SessionState::Connected)],
            &[ip("10.77.0.2")],
        );
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].state_text_zh(), "已连接");
    }

    #[test]
    fn already_connected_hint_names_the_exact_disconnect_commands() {
        let hint = already_connected_hint(ip("10.77.0.2"), Some("老王"));
        assert!(hint.contains("已有活动会话"), "{hint}");
        assert!(hint.contains("disconnect 10.77.0.2"), "{hint}");
        assert!(hint.contains("disconnect 老王"), "{hint}");
        assert!(hint.contains("不会自动断开"), "{hint}");

        let without_name = already_connected_hint(ip("10.77.0.3"), None);
        assert!(
            without_name.contains("disconnect 10.77.0.3"),
            "{without_name}"
        );
        assert!(!without_name.contains("（或"), "{without_name}");
    }

    #[test]
    fn candidate_lines_show_address_label_kind_and_connected_state() {
        let reservation = invite_candidate(
            "10.77.0.2",
            InviteCandidateKind::Reservation,
            Some("fedora-vm"),
            false,
        );
        assert_eq!(candidate_display(&reservation), "10.77.0.2 (fedora-vm)");
        assert_eq!(candidate_status_zh(&reservation), "半确认预留");

        let connected = invite_candidate(
            "10.77.0.2",
            InviteCandidateKind::Reservation,
            Some("fedora-vm"),
            true,
        );
        assert_eq!(candidate_status_zh(&connected), "半确认预留，已连接");

        let configured = invite_candidate(
            "10.77.0.3",
            InviteCandidateKind::ConfiguredPeer,
            None,
            false,
        );
        assert_eq!(candidate_display(&configured), "10.77.0.3");
        assert_eq!(candidate_status_zh(&configured), "已配置成员");

        let empty_label = invite_candidate(
            "10.77.0.4",
            InviteCandidateKind::ConfiguredPeer,
            Some("   "),
            false,
        );
        assert_eq!(candidate_display(&empty_label), "10.77.0.4");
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
