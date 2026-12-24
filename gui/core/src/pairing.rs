//! Add-member, pairing orchestration and peer rows (ticket 059).
//!
//! Everything here is Tauri-free and runs on Linux. The Tauri shell only wires
//! [`PairingBackend`] to the one live engine pipe session (ticket 058); this
//! module owns:
//!
//! * peer rows and their row-level actions (SPEC §18.7.3);
//! * the explicit reservation choice and receipt/INVITE self-address
//!   validation (SPEC §18.7.5);
//! * the command sequence, including the automatic comparison-code
//!   confirmation with no 6-digit prompt and no application timeout.
//!
//! One-time texts (`p2pjoin1:`, `p2pack1:`, connection INVITE/REPLY) never
//! appear in [`PeerRow`], [`ReservationRow`] or any snapshot type. They reach
//! the webview only through the engine event stream and are owned by the
//! frontend model.

use std::sync::Arc;

use async_trait::async_trait;
use net_core::config::VirtualIp;
use net_core::credential::JoinReceipt;
use net_core::domain::{Command, InviteCandidate, PairAction, SessionState};
use net_core::embedded::CommandResult;
use net_core::error::UiError;
use net_core::pairing::{address_mismatch_message, decode_envelope};
use net_core::reservation::ReserveMode;
use serde::Serialize;

/// Add-member entry choice. There is deliberately no `Default`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddMemberMethod {
    /// Create/reuse a reservation and hand out `p2pjoin1:`.
    InviteNew,
    /// Paste a connection INVITE and generate a REPLY.
    PasteInvite,
}

impl AddMemberMethod {
    /// Parse the frontend string; unknown values are rejected, never defaulted.
    pub fn parse(raw: &str) -> Result<Self, UiError> {
        match raw.trim() {
            "invite" => Ok(Self::InviteNew),
            "paste_invite" => Ok(Self::PasteInvite),
            other => Err(UiError::new(
                "pairing.invalid_method",
                "pairing",
                "请显式选择邀请新成员或粘贴连接邀请",
                Some(format!("未知方式：{other}")),
            )),
        }
    }
}

/// Parse the frontend reserve mode.
pub fn parse_reserve_mode(raw: &str) -> Result<ReserveMode, UiError> {
    match raw.trim() {
        "bare" => Ok(ReserveMode::Bare),
        "new" => Ok(ReserveMode::New),
        value if value.starts_with("at:") => {
            value[3..].parse().map(ReserveMode::At).map_err(|_| {
                UiError::new(
                    "pairing.invalid_address",
                    "pairing",
                    "请改选有效的虚拟地址",
                    None,
                )
            })
        }
        other => Err(UiError::new(
            "pairing.invalid_reserve_mode",
            "pairing",
            "预留方式无效",
            Some(format!("未知方式：{other}")),
        )),
    }
}

/// Row-level action (SPEC §18.7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerAction {
    /// Start a fresh pairing for this address.
    Reprime,
    /// Cancel an in-progress pairing; the reservation stays.
    CancelPairing,
    /// Close an active session (second confirmation in the UI).
    Disconnect,
}

impl PeerAction {
    /// Stable string used by the frontend.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reprime => "reprime",
            Self::CancelPairing => "cancel_pairing",
            Self::Disconnect => "disconnect",
        }
    }
}

/// Actions allowed for one peer sub-state.
pub fn peer_actions(state: SessionState) -> Vec<PeerAction> {
    match state {
        SessionState::Idle | SessionState::Failed | SessionState::Closed => {
            vec![PeerAction::Reprime]
        }
        SessionState::Pairing | SessionState::Connecting => vec![PeerAction::CancelPairing],
        SessionState::Connected | SessionState::Reconnecting => vec![PeerAction::Disconnect],
    }
}

/// One peer line for the running console. Contains statistics only; never a
/// one-time pairing text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeerRow {
    /// Peer virtual IP.
    pub ip: String,
    /// Local label / learned display name.
    pub label: Option<String>,
    /// `idle`/`pairing`/`connecting`/`connected`/`reconnecting`/`failed`/`closed`.
    pub state: String,
    /// Current RTT in milliseconds, when a link exists.
    pub rtt_ms: Option<u32>,
    /// Packets successfully sent.
    #[serde(serialize_with = "crate::engine::serialize_counter")]
    pub sent_packets: u64,
    /// Packets received.
    #[serde(serialize_with = "crate::engine::serialize_counter")]
    pub received_packets: u64,
    /// Bytes successfully sent.
    #[serde(serialize_with = "crate::engine::serialize_counter")]
    pub sent_bytes: u64,
    /// Bytes received.
    #[serde(serialize_with = "crate::engine::serialize_counter")]
    pub received_bytes: u64,
    /// Sum of per-link drop counters.
    #[serde(serialize_with = "crate::engine::serialize_counter")]
    pub drop_total: u64,
    /// Effective MTU for this link.
    pub effective_mtu: u16,
    /// Terminal failure for a `failed` row.
    pub last_failure: Option<UiError>,
    /// Most recent graceful-leave reason (`shutdown`/`disconnect`/`remote_closed`).
    pub remote_left: Option<String>,
    /// Connected but the address-book write failed.
    pub unpersisted: bool,
    /// Row-level actions for this sub-state.
    pub actions: Vec<PeerAction>,
}

/// One reservation shown by the inviter step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReservationRow {
    pub epoch: String,
    /// Assigned address.
    pub assigned: String,
    /// Owner/inviter.
    pub inviter: String,
    /// `offered`/`acknowledged`/`released`.
    pub state: String,
    /// Session state for this address.
    pub session: String,
    /// Whether this node owns the reservation.
    pub owner: bool,
    /// Whether the state was written to `reservations.toml`.
    pub persisted: bool,
    /// Offline write waiting for the engine's first broadcast.
    pub pending_broadcast: bool,
}

/// Global session overview derived from peer rows. The engine phase stays
/// `running`: one failed peer never turns the whole app into an engine error
/// (SPEC §18.7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionOverview {
    /// No configured/active members.
    #[default]
    NoMembers,
    /// At least one member is pairing or connecting.
    Connecting,
    /// At least one connected peer, none reconnecting/failed.
    Connected,
    /// Some connected peers, plus reconnecting/failed rows.
    PartialReconnect,
    /// Every active session is reconnecting.
    Reconnecting,
    /// Only failed/closed rows remain.
    MembersFailed,
}

/// Derive the running-console session overview from peer rows.
///
/// A single failed or reconnecting peer only refines this overview; it never
/// escalates the global engine phase.
pub fn session_overview(peers: &[PeerRow]) -> SessionOverview {
    let connected = peers.iter().filter(|row| row.state == "connected").count();
    let reconnecting = peers
        .iter()
        .filter(|row| row.state == "reconnecting")
        .count();
    let failed = peers
        .iter()
        .filter(|row| matches!(row.state.as_str(), "failed" | "closed"))
        .count();
    let connecting = peers
        .iter()
        .filter(|row| matches!(row.state.as_str(), "pairing" | "connecting"))
        .count();
    if connected > 0 {
        if reconnecting > 0 || failed > 0 {
            SessionOverview::PartialReconnect
        } else {
            SessionOverview::Connected
        }
    } else if reconnecting > 0 {
        SessionOverview::Reconnecting
    } else if failed > 0 {
        SessionOverview::MembersFailed
    } else if connecting > 0 {
        SessionOverview::Connecting
    } else {
        SessionOverview::NoMembers
    }
}

/// Stable lowercase state name for the frontend.
pub fn session_state_str(state: SessionState) -> &'static str {
    match state {
        SessionState::Idle => "idle",
        SessionState::Pairing => "pairing",
        SessionState::Connecting => "connecting",
        SessionState::Connected => "connected",
        SessionState::Reconnecting => "reconnecting",
        SessionState::Failed => "failed",
        SessionState::Closed => "closed",
    }
}

/// Build one row per configured peer, preserving configuration order.
pub fn peer_rows(snapshot: &net_core::embedded::EngineSnapshot) -> Vec<PeerRow> {
    let status = &snapshot.status;
    status
        .peers
        .iter()
        .map(|peer| {
            let stats = &peer.stats;
            PeerRow {
                ip: peer.peer.to_string(),
                label: peer.display_name.clone(),
                state: session_state_str(peer.state).to_string(),
                rtt_ms: peer.rtt_ms.map(|rtt| rtt.round() as u32),
                sent_packets: stats.sent_packets,
                received_packets: stats.received_packets,
                sent_bytes: stats.sent_bytes,
                received_bytes: stats.received_bytes,
                drop_total: stats
                    .drop_queue_full
                    .saturating_add(stats.drop_too_large)
                    .saturating_add(stats.drop_invalid)
                    .saturating_add(stats.drop_reconnecting),
                effective_mtu: stats.effective_mtu,
                last_failure: peer.last_failure.as_ref().map(|error| error.ui()),
                remote_left: peer.remote_left.map(|reason| reason.as_str().to_string()),
                unpersisted: status.unpersisted_peers.contains(&peer.peer),
                actions: peer_actions(peer.state),
            }
        })
        .collect()
}

/// Build one row per reservation reported by the engine.
pub fn reservation_rows(snapshot: &net_core::embedded::EngineSnapshot) -> Vec<ReservationRow> {
    snapshot
        .status
        .reservations
        .iter()
        .map(|entry| ReservationRow {
            epoch: entry.epoch.to_string(),
            assigned: entry.peer.to_string(),
            inviter: entry.inviter.to_string(),
            state: entry.state.as_str().to_string(),
            session: session_state_str(entry.session).to_string(),
            owner: entry.owner,
            persisted: entry.persisted,
            pending_broadcast: entry.pending_broadcast,
        })
        .collect()
}

/// Active local (owner) reservations, the only valid "existing" choices.
pub fn local_active_reservations(rows: &[ReservationRow]) -> Vec<&ReservationRow> {
    rows.iter()
        .filter(|row| row.owner && row.state != "released")
        .collect()
}

/// Validate an explicit reservation choice. Even a single candidate must be
/// selected by the user; this function never falls back to the first entry.
pub fn ensure_reservation_selected(
    rows: &[ReservationRow],
    selected: Option<&str>,
) -> Result<String, UiError> {
    let selected = selected.map(str::trim).filter(|value| !value.is_empty());
    let Some(selected) = selected else {
        return Err(UiError::new(
            "pairing.reservation_required",
            "pairing",
            "请显式选择一条预留或新建预留",
            None,
        ));
    };
    let candidates = local_active_reservations(rows);
    if candidates.iter().any(|row| row.assigned == selected) {
        Ok(selected.to_string())
    } else {
        Err(UiError::new(
            "pairing.reservation_required",
            "pairing",
            "所选预留不存在、已释放或不属于本机",
            Some(selected.to_string()),
        ))
    }
}

/// Validate a pasted `p2pack1:` receipt against the explicitly chosen
/// reservation. A receipt for another address must never silently override
/// the choice.
pub fn validate_receipt_for_reservation(
    receipt_text: &str,
    expected: VirtualIp,
    local_ip: VirtualIp,
) -> Result<JoinReceipt, UiError> {
    let receipt = JoinReceipt::decode(receipt_text).map_err(|error| {
        UiError::new(
            "pairing.invalid_receipt",
            "pairing",
            "回执无效，请确认粘贴的是 p2pack1: 回执",
            Some(error.to_string()),
        )
    })?;
    if receipt.assigned() != expected {
        return Err(UiError::new(
            "pairing.receipt_mismatch",
            "pairing",
            "回执地址与所选预留不一致，未确认任何回执",
            Some(format!(
                "回执属于 {}，选择的是 {}",
                receipt.assigned(),
                expected
            )),
        ));
    }
    if receipt.inviter() != local_ip {
        return Err(UiError::new(
            "pairing.receipt_mismatch",
            "pairing",
            "回执的邀请方不是本机，未确认任何回执",
            Some(format!(
                "回执邀请方 {}，本机 {}",
                receipt.inviter(),
                local_ip
            )),
        ));
    }
    Ok(receipt)
}

/// Validate a pasted connection INVITE against this node's fixed address.
///
/// A mismatch is actionable: the inviter must regenerate the INVITE for the
/// same reservation; this node never changes its own address. Returns the
/// remote inviter address expected by `Pair::JoinInvite`.
pub fn validate_join_invite(invite: &str, local_ip: VirtualIp) -> Result<VirtualIp, UiError> {
    let envelope = decode_envelope(invite.trim()).map_err(|error| {
        UiError::new(
            "pairing.invalid_invite",
            "pairing",
            "连接 INVITE 无效，请确认粘贴的是 p2pnet1: 邀请",
            Some(error.to_string()),
        )
    })?;
    envelope.validate().map_err(|error| {
        UiError::new(
            "pairing.invalid_invite",
            "pairing",
            "连接 INVITE 无效，请确认粘贴的是 p2pnet1: 邀请",
            Some(error.to_string()),
        )
    })?;
    if envelope.ip == local_ip {
        return Err(UiError::new(
            "pairing.conflict",
            "pairing",
            "INVITE 中的邀请方地址与本机相同",
            Some(format!("双方都使用 {local_ip}")),
        ));
    }
    if let Some(assigned) = envelope.assigned_ip {
        if assigned != local_ip {
            return Err(UiError::new(
                "pairing.address_mismatch",
                "pairing",
                "本机地址与 INVITE 不一致；请让邀请方用同一预留地址重新生成",
                Some(address_mismatch_message(assigned, local_ip)),
            ));
        }
    }
    if let Some(roster) = &envelope.roster {
        if !roster.contains(&local_ip) {
            return Err(UiError::new(
                "pairing.address_mismatch",
                "pairing",
                "INVITE 的地址簿不包含本机地址；请让邀请方用同一预留地址重新生成",
                Some(format!("本机配置地址为 {local_ip}")),
            ));
        }
    }
    Ok(envelope.ip)
}

/// Whether a failed REPLY submission may be retried by pasting again.
///
/// Mirrors the CLI: malformed/foreign text keeps the pairing session alive,
/// while a missing session or an already-connected peer is terminal.
pub fn is_retryable_reply_error(error: &UiError) -> bool {
    matches!(
        error.code.as_str(),
        "pairing.invalid_text"
            | "pairing.peer_mismatch"
            | "pairing.conflict"
            | "pairing.code_mismatch"
    )
}

/// The tiny engine command surface the pairing flows need. The live
/// implementation is the ticket 058 pipe session; tests use a recording mock.
#[async_trait]
pub trait PairingBackend: Send + Sync {
    /// Send one serialized command.
    async fn request(&self, command: Command) -> Result<CommandResult, UiError>;
}

/// High-level add-member command sequences over one [`PairingBackend`].
pub struct PairingService {
    backend: Arc<dyn PairingBackend>,
}

impl PairingService {
    /// Build the service around the live session or a mock.
    pub fn new(backend: Arc<dyn PairingBackend>) -> Self {
        Self { backend }
    }

    /// Config-stage reservation (`Reserve`/`ReserveNew`).
    pub async fn reserve(&self, mode: ReserveMode) -> Result<CommandResult, UiError> {
        let command = match mode {
            ReserveMode::Bare => Command::Reserve,
            ReserveMode::New => Command::ReserveNew,
            ReserveMode::At(peer) => Command::ReserveAt { peer },
        };
        self.backend.request(command).await
    }

    /// Acknowledge a receipt only after the address-ownership check.
    pub async fn acknowledge(
        &self,
        receipt: &str,
        expected: VirtualIp,
        local_ip: VirtualIp,
    ) -> Result<CommandResult, UiError> {
        validate_receipt_for_reservation(receipt, expected, local_ip)?;
        self.backend
            .request(Command::ReserveAccept {
                receipt: receipt.trim().to_string(),
            })
            .await
    }

    /// Connection-stage INVITE reusing an existing address (never allocates).
    pub async fn create_invite(&self, peer: VirtualIp) -> Result<CommandResult, UiError> {
        self.backend
            .request(Command::Pair {
                peer,
                action: PairAction::CreateInvite,
            })
            .await
    }

    /// Joiner: validate the INVITE against the fixed local address, start the
    /// join, then auto-confirm the comparison code.
    pub async fn join_invite(
        &self,
        invite: &str,
        local_ip: VirtualIp,
    ) -> Result<CommandResult, UiError> {
        let peer = validate_join_invite(invite, local_ip)?;
        let mut result = self
            .backend
            .request(Command::Pair {
                peer,
                action: PairAction::JoinInvite {
                    invite: invite.trim().to_string(),
                },
            })
            .await?;
        if result.error.is_some() {
            return Ok(result);
        }
        if let Err(error) = self.confirm(peer).await {
            result.error = Some(error);
        }
        Ok(result)
    }

    /// Inviter: submit the joiner's REPLY, then auto-confirm.
    ///
    /// A retryable text error leaves the pairing session alive and is returned
    /// untouched; the frontend keeps the paste field open.
    pub async fn submit_reply(
        &self,
        peer: VirtualIp,
        reply: &str,
    ) -> Result<CommandResult, UiError> {
        let mut result = self
            .backend
            .request(Command::Pair {
                peer,
                action: PairAction::SubmitReply {
                    reply: reply.trim().to_string(),
                },
            })
            .await?;
        if result.error.is_some() {
            return Ok(result);
        }
        if let Err(error) = self.confirm(peer).await {
            result.error = Some(error);
        }
        Ok(result)
    }

    /// Cancel pairing. Never releases the reservation (SPEC §18.7.5).
    pub async fn cancel_pairing(&self, peer: VirtualIp) -> Result<CommandResult, UiError> {
        self.backend.request(Command::CancelPairing { peer }).await
    }

    /// Explicitly release one owner reservation (used by the lost-credential
    /// recovery action). The engine is the only online writer.
    pub async fn cancel_reservation(
        &self,
        peer: VirtualIp,
        epoch: u64,
    ) -> Result<CommandResult, UiError> {
        self.backend
            .request(Command::RevokeInvitation { peer, epoch })
            .await
    }

    /// Close one session; other peers and the TUN stay untouched.
    pub async fn disconnect(&self, peer: VirtualIp) -> Result<CommandResult, UiError> {
        self.backend.request(Command::Disconnect { peer }).await
    }

    /// Close every session, keeping the engine and TUN alive.
    pub async fn disconnect_all(&self) -> Result<CommandResult, UiError> {
        self.backend.request(Command::DisconnectAll).await
    }

    async fn confirm(&self, peer: VirtualIp) -> Result<(), UiError> {
        let result = self
            .backend
            .request(Command::Pair {
                peer,
                action: PairAction::Confirm { accept: true },
            })
            .await?;
        match result.error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// Read-only invite candidates (used by the advanced manual escape hatch).
pub fn candidate_addresses(candidates: &[InviteCandidate]) -> Vec<String> {
    candidates
        .iter()
        .map(|candidate| candidate.peer.to_string())
        .collect()
}

#[cfg(test)]
mod tests;
