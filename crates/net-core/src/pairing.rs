//! Manual pairing orchestration and the `p2pnet1` envelope (SPEC §9.1).
//!
//! The SDK's INVITE/REPLY text is wrapped in `p2pnet1:<base64(JSON)>` with a
//! JSON object `{"sdk": "<raw SDK text>", "ip": "<local virtual IP>"}`. The
//! envelope lets both sides detect a duplicate virtual IP before connecting
//! and lets each side verify that the peer IP matches the one it was asked to
//! pair with. It carries no extra capability and does not modify the SDK text.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use p2p_sdk::manual_pairing::UNLIMITED_INVITE_LIFETIME;
use p2p_sdk::peer_pin::ManualConfirmation;
use p2p_sdk::transport_session::ConnectedTransportPeer;
use p2p_sdk::{
    begin_creator, begin_joiner, DirectPeerError, PendingCreator, ReadyCreator, ReadyJoiner,
    TransportTuning,
};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::config::VirtualIp;
use crate::domain::PairingOrigin;
use crate::error::{NetError, PairingError, TransportError};

/// Prefix of every p2p-net pairing text.
pub const PAIRING_ENVELOPE_PREFIX: &str = "p2pnet1:";

const INTRODUCED_INVITE_VALIDITY_SECS: u64 = 1200;

/// Fixed `10.77.0` prefix of the v0.1 virtual network (SPEC §8.1).
const VIRTUAL_PREFIX: [u8; 3] = [10, 77, 0];

/// Format a virtual IP as its last octet (`.3`).
///
/// Ticket 026 shows addresses this way in human-facing pairing output; the
/// actor, the interactive CLI and the INVITE summary share this helper so the
/// format cannot drift.
pub fn dotted_octet(ip: VirtualIp) -> String {
    format!(".{}", ip.get().octets()[3])
}

/// Actionable error for a legacy INVITE whose optional `assigned_ip` differs
/// from the address this node registered with `config init`.
///
/// Ticket 034: the connection stage never allocates or recommends an address.
/// The joiner must keep its configured address and ask the inviter to
/// regenerate the INVITE for the same reserved address; it must never be told
/// to rewrite its own configuration. Both the actor and the CLI use this exact
/// text.
pub fn address_mismatch_message(assigned: VirtualIp, configured: VirtualIp) -> String {
    format!(
        "旧版 INVITE 携带的分配地址为 {}，但本机配置为 {}；连接阶段不分配地址，请让邀请方使用同一预留地址重新执行 invite，然后重试（不要修改本机地址）",
        dotted_octet(assigned),
        dotted_octet(configured)
    )
}

/// One address on the wire: the last octet of the fixed `10.77.0.0/24` subnet.
///
/// Ticket 026 drops the repeated `10.77.0` prefix from the pairwise envelope;
/// a value is serialized as the small integer (`1`, `2`, ...) and decoded back
/// into `10.77.0.<n>`. Decoding still accepts the legacy full-IP string
/// (`"10.77.0.1"`) and a dotted last octet (`".1"`) so INVITEs produced by
/// rc.4 keep working.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WireAddress(VirtualIp);

impl WireAddress {
    fn from_last_octet(last: u8) -> Result<Self, String> {
        let ip = VirtualIp::new(Ipv4Addr::new(
            VIRTUAL_PREFIX[0],
            VIRTUAL_PREFIX[1],
            VIRTUAL_PREFIX[2],
            last,
        ))
        .map_err(|error| error.to_string())?;
        Ok(Self(ip))
    }
}

impl Serialize for WireAddress {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let octets = self.0.get().octets();
        if octets[..3] == VIRTUAL_PREFIX {
            // v0.1 is fixed to 10.77.0.0/24; only the last octet is carried.
            serializer.serialize_u8(octets[3])
        } else {
            // Defensive fallback for a malformed/non-v0.1 address used in
            // tests: keep the full text so validation can still reject it.
            serializer.serialize_str(&self.0.to_string())
        }
    }
}

impl<'de> Deserialize<'de> for WireAddress {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct AddressVisitor;

        impl serde::de::Visitor<'_> for AddressVisitor {
            type Value = WireAddress;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a last-octet number, a dotted octet or a virtual IP")
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                let last = u8::try_from(value)
                    .map_err(|_| E::custom(format!("address octet {value} is out of range")))?;
                WireAddress::from_last_octet(last).map_err(E::custom)
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                let last = u8::try_from(value)
                    .map_err(|_| E::custom(format!("address octet {value} is out of range")))?;
                WireAddress::from_last_octet(last).map_err(E::custom)
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                parse_wire_address(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_any(AddressVisitor)
    }
}

/// Decode a wire address from a JSON number, a dotted octet (`".3"`), a bare
/// octet (`"3"`) or a legacy full virtual IP (`"10.77.0.3"`).
fn parse_wire_address(text: &str) -> Result<WireAddress, String> {
    let text = text.trim();
    let last = if let Some(rest) = text.strip_prefix('.') {
        rest.parse::<u8>()
            .map_err(|_| format!("invalid address octet {text:?}"))?
    } else if let Ok(addr) = text.parse::<Ipv4Addr>() {
        if addr.octets()[..3] != VIRTUAL_PREFIX {
            return Err(format!(
                "address {addr} is outside the fixed 10.77.0.0/24 v0.1 network"
            ));
        }
        addr.octets()[3]
    } else {
        text.parse::<u8>()
            .map_err(|_| format!("invalid address {text:?}"))?
    };
    WireAddress::from_last_octet(last)
}

/// JSON payload carried inside the envelope (wire form).
///
/// Ticket 020 adds the optional `assigned_ip` and `roster` fields. Ticket 026
/// switches the address fields to last-octet encoding (see [`WireAddress`]);
/// both fields are still omitted for legacy envelopes.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireEnvelope {
    /// Raw SDK INVITE or REPLY text.
    sdk: String,
    /// Virtual IP of the side that generated this text.
    ip: WireAddress,
    /// Address the creator assigned to the joining side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    assigned_ip: Option<WireAddress>,
    /// Creator's address book, including the creator itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    roster: Option<Vec<WireAddress>>,
}

/// Decoded `p2pnet1` envelope (v2, or a legacy envelope without the new
/// fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingEnvelope {
    /// Raw SDK INVITE or REPLY text.
    pub sdk: String,
    /// Virtual IP of the side that generated this text.
    pub ip: VirtualIp,
    /// Address assigned to the joining side (v2 only).
    pub assigned_ip: Option<VirtualIp>,
    /// Creator's address book (v2 only).
    pub roster: Option<Vec<VirtualIp>>,
}

impl PairingEnvelope {
    /// Validate a pairing envelope against SPEC §9.1.
    ///
    /// Three shapes are accepted:
    ///
    /// * legacy (both fields absent): decode-only backwards compatibility;
    /// * legacy v2 (`assigned_ip` + `roster`): the old connection-stage INVITE
    ///   that still recommended a configuration address;
    /// * ticket 034 (`roster` only): the new connection-stage INVITE. It never
    ///   carries or recommends a configuration address; the joiner keeps the
    ///   address already written by `config init`.
    ///
    /// Every roster must have unique entries inside the creator's /24 and name
    /// the creator. A legacy v2 `assigned_ip` must be a distinct host in the
    /// same /24 and appear in the roster.
    pub fn validate(&self) -> Result<(), PairingError> {
        let Some(roster) = &self.roster else {
            return match self.assigned_ip {
                None => Ok(()),
                Some(_) => Err(PairingError::InvalidText(
                    "assigned_ip requires a roster".to_string(),
                )),
            };
        };

        let mut seen: Vec<VirtualIp> = Vec::with_capacity(roster.len());
        for entry in roster {
            if !self.ip.is_same_subnet(*entry) {
                return Err(PairingError::InvalidText(format!(
                    "roster entry {entry} is outside the creator's /24"
                )));
            }
            if seen.contains(entry) {
                return Err(PairingError::InvalidText(format!(
                    "duplicate roster entry {entry}"
                )));
            }
            seen.push(*entry);
        }
        if !seen.contains(&self.ip) {
            return Err(PairingError::InvalidText(
                "roster does not include the creator's virtual IP".to_string(),
            ));
        }

        if let Some(assigned) = self.assigned_ip {
            if !self.ip.is_same_subnet(assigned) {
                return Err(PairingError::InvalidText(format!(
                    "assigned IP {assigned} is outside the creator's /24"
                )));
            }
            if assigned == self.ip {
                return Err(PairingError::Conflict(self.ip));
            }
            // Legacy v2 encoders registered the joiner before building the
            // book, so the assigned address must appear in the roster.
            if !seen.contains(&assigned) {
                return Err(PairingError::InvalidText(
                    "roster does not include the assigned address".to_string(),
                ));
            }
        }
        Ok(())
    }

    /// Whether this is a legacy envelope with no v2 fields.
    pub fn is_legacy(&self) -> bool {
        self.assigned_ip.is_none() && self.roster.is_none()
    }
}

fn encode_envelope(envelope: PairingEnvelope) -> String {
    let wire = WireEnvelope {
        sdk: envelope.sdk,
        ip: WireAddress(envelope.ip),
        assigned_ip: envelope.assigned_ip.map(WireAddress),
        roster: envelope
            .roster
            .map(|roster| roster.into_iter().map(WireAddress).collect()),
    };
    let json = serde_json::to_vec(&wire).expect("pairing envelope is always serializable");
    format!("{PAIRING_ENVELOPE_PREFIX}{}", STANDARD.encode(json))
}

/// Wrap raw SDK pairing text in the legacy `p2pnet1` envelope (`sdk` + `ip`).
pub fn encode_pairing_text(sdk_text: &str, ip: VirtualIp) -> String {
    encode_envelope(PairingEnvelope {
        sdk: sdk_text.to_owned(),
        ip,
        assigned_ip: None,
        roster: None,
    })
}

/// Wrap raw SDK INVITE text in the ticket 034 connection-stage envelope: the
/// creator's address book only, with **no** `assigned_ip`.
///
/// The joiner already has its address from `config init`; the roster lets it
/// verify the inviter, the same `/24`, deduplication and that both sides are
/// named, without recommending a configuration address.
pub fn encode_invite_roster(sdk_text: &str, ip: VirtualIp, roster: &[VirtualIp]) -> String {
    encode_envelope(PairingEnvelope {
        sdk: sdk_text.to_owned(),
        ip,
        assigned_ip: None,
        roster: Some(roster.to_vec()),
    })
}

/// Wrap raw SDK INVITE text in the **legacy** v2 envelope that still carries
/// `assigned_ip`. Kept for decoding compatibility tests and for rc.6 peers;
/// new local INVITEs use [`encode_invite_roster`] (ticket 034).
pub fn encode_invite_v2(
    sdk_text: &str,
    ip: VirtualIp,
    assigned_ip: VirtualIp,
    roster: &[VirtualIp],
) -> String {
    encode_envelope(PairingEnvelope {
        sdk: sdk_text.to_owned(),
        ip,
        assigned_ip: Some(assigned_ip),
        roster: Some(roster.to_vec()),
    })
}

/// Decode a `p2pnet1` envelope, keeping the v2 fields when present.
///
/// A wrong prefix, invalid base64, malformed JSON and an invalid virtual IP
/// all map to [`PairingError::InvalidText`].
pub fn decode_envelope(text: &str) -> Result<PairingEnvelope, PairingError> {
    let encoded = text.strip_prefix(PAIRING_ENVELOPE_PREFIX).ok_or_else(|| {
        PairingError::InvalidText(format!("missing {PAIRING_ENVELOPE_PREFIX} prefix"))
    })?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|err| PairingError::InvalidText(format!("invalid base64: {err}")))?;
    let wire: WireEnvelope = serde_json::from_slice(&bytes)
        .map_err(|err| PairingError::InvalidText(format!("invalid JSON: {err}")))?;
    Ok(PairingEnvelope {
        sdk: wire.sdk,
        ip: wire.ip.0,
        assigned_ip: wire.assigned_ip.map(|address| address.0),
        roster: wire
            .roster
            .map(|roster| roster.into_iter().map(|address| address.0).collect()),
    })
}

/// Decode a `p2pnet1` envelope into `(raw SDK text, sender virtual IP)`.
pub fn decode_pairing_text(text: &str) -> Result<(String, VirtualIp), PairingError> {
    let envelope = decode_envelope(text)?;
    Ok((envelope.sdk, envelope.ip))
}

/// Decode an envelope and check it against this side's virtual IP and the peer
/// IP the user asked to pair with.
///
/// A roster-bearing INVITE must name this side's configured address (the
/// connection stage never changes it). A legacy v2 envelope must assign
/// exactly this side's virtual IP; a fully legacy envelope carries no address
/// at all and is checked by the caller against the old derivation rule.
fn decode_for_peer(
    text: &str,
    self_ip: VirtualIp,
    peer: VirtualIp,
) -> Result<PairingEnvelope, PairingError> {
    let envelope = decode_envelope(text)?;
    envelope.validate()?;
    if envelope.ip == self_ip {
        return Err(PairingError::Conflict(envelope.ip));
    }
    if envelope.ip != peer {
        return Err(PairingError::PeerMismatch {
            expected: peer,
            actual: envelope.ip,
        });
    }
    if let Some(assigned) = envelope.assigned_ip {
        if assigned != self_ip {
            return Err(PairingError::InvalidText(address_mismatch_message(
                assigned, self_ip,
            )));
        }
    }
    if let Some(roster) = &envelope.roster {
        if !roster.contains(&self_ip) {
            return Err(PairingError::InvalidText(format!(
                "INVITE 的地址簿不包含本机配置地址 {self_ip}；连接阶段不分配地址，请让邀请方使用同一预留地址重新 invite"
            )));
        }
    }
    Ok(envelope)
}

/// In-progress pairing session for one peer.
///
/// SDK types stay private: callers only see the envelope text, the comparison
/// code and, after [`Pairing::connect`], an authenticated transport peer.
pub struct Pairing {
    peer: VirtualIp,
    self_ip: VirtualIp,
    state: Option<State>,
    confirmation: Option<ManualConfirmation>,
    comparison_code: Option<String>,
}

enum State {
    AwaitingReply(PendingCreator),
    ReadyCreator(ReadyCreator),
    ReadyJoiner(ReadyJoiner),
}

/// Run `$body` with the ready-side value, regardless of creator/joiner role.
///
/// Both ready types expose the same methods, so this removes the duplicated
/// match arms in [`Pairing::finish_ready`] and [`Pairing::connect`].
macro_rules! with_ready {
    ($state:expr, |$ready:ident| $body:expr) => {
        match $state {
            State::ReadyCreator($ready) => $body,
            State::ReadyJoiner($ready) => $body,
            State::AwaitingReply(_) => return Err(not_ready()),
        }
    };
}

impl Pairing {
    /// Generate this side's INVITE using automatic interface and STUN discovery.
    pub async fn create(peer: VirtualIp, self_ip: VirtualIp) -> Result<(Self, String), NetError> {
        let interfaces = discover_local_interfaces()?;
        let stun = p2p_sdk::direct_peer::discover_default_stun().await;
        Self::create_with(peer, self_ip, &interfaces, &stun).await
    }

    /// Join a peer's INVITE using automatic interface and STUN discovery.
    pub async fn join(
        invite: &str,
        peer: VirtualIp,
        self_ip: VirtualIp,
    ) -> Result<(Self, String), NetError> {
        let interfaces = discover_local_interfaces()?;
        let stun = p2p_sdk::direct_peer::discover_default_stun().await;
        Self::join_with(invite, peer, self_ip, &interfaces, &stun).await
    }

    /// Generate an INVITE with explicit local interfaces and STUN servers.
    pub async fn create_with(
        peer: VirtualIp,
        self_ip: VirtualIp,
        local_interfaces: &[SocketAddr],
        stun: &[SocketAddr],
    ) -> Result<(Self, String), NetError> {
        Self::create_invite(
            peer,
            self_ip,
            None,
            PairingOrigin::Manual,
            local_interfaces,
            stun,
        )
        .await
    }

    /// Generate a ticket 034 connection-stage INVITE carrying the creator's
    /// roster (and no configuration address), using automatic interface and
    /// STUN discovery.
    pub async fn create_with_roster(
        peer: VirtualIp,
        self_ip: VirtualIp,
        roster: Vec<VirtualIp>,
    ) -> Result<(Self, String), NetError> {
        Self::create_for_origin(peer, self_ip, roster, PairingOrigin::Manual).await
    }

    pub(crate) async fn create_for_origin(
        peer: VirtualIp,
        self_ip: VirtualIp,
        roster: Vec<VirtualIp>,
        origin: PairingOrigin,
    ) -> Result<(Self, String), NetError> {
        let interfaces = discover_local_interfaces()?;
        let stun = p2p_sdk::direct_peer::discover_default_stun().await;
        Self::create_invite(peer, self_ip, Some(roster), origin, &interfaces, &stun).await
    }

    /// Generate a roster-only INVITE with explicit local interfaces and STUN.
    pub async fn create_with_roster_with(
        peer: VirtualIp,
        self_ip: VirtualIp,
        roster: Vec<VirtualIp>,
        local_interfaces: &[SocketAddr],
        stun: &[SocketAddr],
    ) -> Result<(Self, String), NetError> {
        Self::create_invite(
            peer,
            self_ip,
            Some(roster),
            PairingOrigin::Manual,
            local_interfaces,
            stun,
        )
        .await
    }

    async fn create_invite(
        peer: VirtualIp,
        self_ip: VirtualIp,
        roster: Option<Vec<VirtualIp>>,
        origin: PairingOrigin,
        local_interfaces: &[SocketAddr],
        stun: &[SocketAddr],
    ) -> Result<(Self, String), NetError> {
        // Validate the roster before touching the network.
        let envelope = PairingEnvelope {
            sdk: String::new(),
            ip: self_ip,
            assigned_ip: None,
            roster,
        };
        envelope.validate()?;
        let lifetime = match origin {
            PairingOrigin::Manual => UNLIMITED_INVITE_LIFETIME,
            PairingOrigin::Introduced => INTRODUCED_INVITE_VALIDITY_SECS,
        };
        let (pending, invite) = begin_creator(local_interfaces, stun, unix_now()?, lifetime)
            .await
            .map_err(map_direct_peer_error)?;
        let text = match envelope.roster {
            Some(roster) => encode_invite_roster(&invite, self_ip, &roster),
            None => encode_pairing_text(&invite, self_ip),
        };
        let pairing = Self {
            peer,
            self_ip,
            state: Some(State::AwaitingReply(pending)),
            confirmation: None,
            comparison_code: None,
        };
        Ok((pairing, text))
    }

    /// Join an INVITE with explicit local interfaces and STUN servers.
    pub async fn join_with(
        invite: &str,
        peer: VirtualIp,
        self_ip: VirtualIp,
        local_interfaces: &[SocketAddr],
        stun: &[SocketAddr],
    ) -> Result<(Self, String), NetError> {
        let envelope = decode_for_peer(invite, self_ip, peer)?;
        if envelope.is_legacy() {
            warn!(
                event = "legacy_invite",
                category = "pairing",
                "legacy INVITE without assigned_ip/roster; the local configured address must already match the legacy derivation"
            );
        }
        let sdk_invite = envelope.sdk;
        let (ready, reply) = begin_joiner(&sdk_invite, local_interfaces, stun, unix_now()?)
            .await
            .map_err(map_direct_peer_error)?;
        let text = encode_pairing_text(&reply, self_ip);
        let mut pairing = Self {
            peer,
            self_ip,
            state: Some(State::ReadyJoiner(ready)),
            confirmation: None,
            comparison_code: None,
        };
        pairing.finish_ready()?;
        Ok((pairing, text))
    }

    /// Consume the peer's REPLY on the creating side.
    ///
    /// Envelope/peer-mismatch errors leave the pending creator intact and the
    /// text can be pasted again. The SDK's `receive_reply_now` consumes its
    /// one-time creator state even when it fails, so a REPLY the SDK rejects
    /// cannot be retried against the same INVITE: the caller must generate a
    /// fresh INVITE.
    pub fn submit_reply(&mut self, reply: &str) -> Result<(), NetError> {
        let Some(state) = self.state.take() else {
            return Err(fresh_invite_required());
        };
        match state {
            State::AwaitingReply(pending) => {
                let sdk_reply = match decode_for_peer(reply, self.self_ip, self.peer) {
                    Ok(sdk_reply) => sdk_reply,
                    Err(err) => {
                        // Keep the pending creator so a corrected text can be
                        // submitted without restarting the whole flow.
                        self.state = Some(State::AwaitingReply(pending));
                        return Err(err.into());
                    }
                };
                let ready = match pending.receive_reply_now(&sdk_reply.sdk) {
                    Ok(ready) => ready,
                    Err(error) => {
                        // The SDK consumed `pending`; there is no state left to
                        // retry. Report the truth instead of leaving the user
                        // with a misleading "pairing is not ready" on the next
                        // paste.
                        self.state = None;
                        warn!(
                            event = "sdk_reply_rejected",
                            category = "pairing",
                            error = %map_direct_peer_error(error),
                            "SDK rejected the REPLY; a fresh INVITE is required"
                        );
                        return Err(fresh_invite_required());
                    }
                };
                self.state = Some(State::ReadyCreator(ready));
                self.finish_ready()
            }
            other => {
                self.state = Some(other);
                Err(not_ready())
            }
        }
    }

    /// Six-digit comparison code, available once both sides are ready.
    pub fn comparison_code(&self) -> Option<&str> {
        self.comparison_code.as_deref()
    }

    /// Confirm the comparison code this side is displaying.
    ///
    /// The human check happens in the CLI (`--confirm`); this method only
    /// records the decision so [`Pairing::connect`] may proceed.
    pub fn confirm(&mut self) -> Result<(), NetError> {
        let (Some(confirmation), Some(code)) =
            (self.confirmation.as_mut(), self.comparison_code.as_deref())
        else {
            return Err(not_ready());
        };
        confirmation
            .confirm(code)
            .map_err(|_| NetError::Pairing(PairingError::CodeMismatch))
    }

    /// Establish the authenticated transport after the comparison code is
    /// confirmed.
    pub async fn connect(
        self,
        tuning: TransportTuning,
    ) -> Result<Arc<ConnectedTransportPeer>, NetError> {
        let Pairing {
            state,
            confirmation,
            ..
        } = self;
        let state = state.ok_or_else(not_ready)?;
        let confirmation = confirmation.ok_or_else(not_ready)?;
        let ready = with_ready!(state, |ready| ready
            .connect_transport_now_with_tuning(&confirmation, tuning)
            .await);
        Ok(Arc::new(ready.map_err(map_direct_peer_error)?))
    }

    fn finish_ready(&mut self) -> Result<(), NetError> {
        let state = self.state.as_ref().ok_or_else(not_ready)?;
        let (code, confirmation) = with_ready!(state, |ready| {
            (
                ready.comparison_code(),
                ready.confirmation().map_err(map_direct_peer_error)?,
            )
        });
        self.comparison_code = Some(code);
        self.confirmation = Some(confirmation);
        Ok(())
    }
}

/// Map an SDK pairing/connection failure onto the stable `net-core` model.
fn map_direct_peer_error(error: DirectPeerError) -> NetError {
    match error {
        DirectPeerError::Confirmation => PairingError::CodeMismatch.into(),
        DirectPeerError::ManualSignal => {
            PairingError::InvalidText("invalid SDK pairing text".into()).into()
        }
        DirectPeerError::NoDirectPath => TransportError::NoDirectPath.into(),
        _ => TransportError::LinkClosed.into(),
    }
}

fn not_ready() -> NetError {
    PairingError::InvalidText("pairing is not ready".into()).into()
}

/// The SDK consumed this INVITE's one-time creator state.
fn fresh_invite_required() -> NetError {
    PairingError::FreshInviteRequired.into()
}

fn unix_now() -> Result<u64, NetError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| NetError::Internal("system clock is before the Unix epoch".into()))
}

/// Enumerate usable local interfaces for the production pairing path.
///
/// The SDK caps active interfaces at `MAX_ACTIVE_INTERFACES` and prefers an
/// IPv6/IPv4 mix, so results are interleaved before truncation.
fn discover_local_interfaces() -> Result<Vec<SocketAddr>, NetError> {
    use p2p_sdk::multi_interface::MAX_ACTIVE_INTERFACES;

    let addresses = p2p_sdk::local_network::local_addresses()
        .map_err(|err| NetError::Internal(format!("local interface discovery failed: {err}")))?;
    let mut v6 = Vec::new();
    let mut v4 = Vec::new();
    for address in addresses {
        if address.is_ipv6() {
            v6.push(address);
        } else {
            v4.push(address);
        }
    }
    let mut v6 = v6.into_iter();
    let mut v4 = v4.into_iter();
    let mut selected = Vec::new();
    while selected.len() < MAX_ACTIVE_INTERFACES {
        let mut progress = false;
        if let Some(ip) = v6.next() {
            selected.push(SocketAddr::new(ip, 0));
            progress = true;
        }
        if selected.len() < MAX_ACTIVE_INTERFACES {
            if let Some(ip) = v4.next() {
                selected.push(SocketAddr::new(ip, 0));
                progress = true;
            }
        }
        if !progress {
            break;
        }
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid test virtual ip")
    }

    #[tokio::test]
    async fn introduced_invites_keep_their_finite_lifetime() {
        use p2p_sdk::manual_ice_v2::inspect_invite_with_certificate;

        let owner = ip("10.77.0.1");
        let friend = ip("10.77.0.2");
        let before = unix_now().unwrap();
        let (_creator, invite) = Pairing::create_invite(
            friend,
            owner,
            Some(vec![owner, friend]),
            PairingOrigin::Introduced,
            &["127.0.0.1:0".parse().unwrap()],
            &[],
        )
        .await
        .unwrap();
        let sdk = decode_envelope(&invite).unwrap().sdk;
        assert!(inspect_invite_with_certificate(&sdk, before + 1199).is_ok());
        assert!(inspect_invite_with_certificate(&sdk, unix_now().unwrap() + 1200).is_err());
    }

    fn v2() -> String {
        encode_invite_v2(
            "INVITE-raw-text",
            ip("10.77.0.1"),
            ip("10.77.0.4"),
            &[ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.4")],
        )
    }

    #[test]
    fn v2_envelope_roundtrips_assigned_ip_and_roster() {
        let envelope = decode_envelope(&v2()).expect("valid v2 envelope");
        assert_eq!(envelope.sdk, "INVITE-raw-text");
        assert_eq!(envelope.ip, ip("10.77.0.1"));
        assert_eq!(envelope.assigned_ip, Some(ip("10.77.0.4")));
        assert_eq!(
            envelope.roster,
            Some(vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.4")])
        );
        envelope.validate().expect("valid envelope");
    }

    #[test]
    fn v2_json_shape_is_stable() {
        let text = v2();
        let payload = text
            .strip_prefix(PAIRING_ENVELOPE_PREFIX)
            .expect("prefix present");
        let bytes = STANDARD.decode(payload).expect("valid base64");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("valid json");
        // Ticket 026: only the last octet is carried on the wire.
        assert_eq!(
            value,
            serde_json::json!({
                "sdk": "INVITE-raw-text",
                "ip": 1,
                "assigned_ip": 4,
                "roster": [1, 2, 4]
            })
        );
    }

    #[test]
    fn legacy_full_ip_and_dotted_octet_addresses_still_decode() {
        let payload = br#"{"sdk":"legacy","ip":"10.77.0.1","assigned_ip":".4","roster":["10.77.0.1","10.77.0.2",4]}"#;
        let text = format!("{PAIRING_ENVELOPE_PREFIX}{}", STANDARD.encode(payload));
        let envelope = decode_envelope(&text).expect("mixed wire forms decode");
        assert_eq!(envelope.ip, ip("10.77.0.1"));
        assert_eq!(envelope.assigned_ip, Some(ip("10.77.0.4")));
        assert_eq!(
            envelope.roster,
            Some(vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.4")])
        );
        envelope.validate().expect("valid envelope");
    }

    #[test]
    fn a_full_ip_outside_10_77_0_is_rejected() {
        let payload = br#"{"sdk":"legacy","ip":"10.88.0.1"}"#;
        let text = format!("{PAIRING_ENVELOPE_PREFIX}{}", STANDARD.encode(payload));
        let err = decode_envelope(&text).unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn ticket_034_invite_carries_roster_but_no_assigned_address() {
        let roster = [ip("10.77.0.1"), ip("10.77.0.2")];
        let text = encode_invite_roster("INVITE-raw-text", ip("10.77.0.1"), &roster);
        let envelope = decode_envelope(&text).expect("valid roster envelope");
        assert_eq!(envelope.ip, ip("10.77.0.1"));
        assert_eq!(envelope.assigned_ip, None, "no configuration address");
        assert_eq!(envelope.roster, Some(roster.to_vec()));
        assert!(!envelope.is_legacy());
        envelope.validate().expect("roster-only envelope is valid");

        let payload = text
            .strip_prefix(PAIRING_ENVELOPE_PREFIX)
            .expect("prefix present");
        let bytes = STANDARD.decode(payload).expect("valid base64");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("valid json");
        assert_eq!(
            value,
            serde_json::json!({"sdk": "INVITE-raw-text", "ip": 1, "roster": [1, 2]}),
            "the new wire envelope must not contain assigned_ip"
        );
    }

    #[test]
    fn legacy_envelopes_decode_without_the_v2_fields() {
        let envelope =
            decode_envelope(&encode_pairing_text("sdk", ip("10.77.0.1"))).expect("legacy");
        assert_eq!(envelope.assigned_ip, None);
        assert_eq!(envelope.roster, None);
        envelope.validate().expect("legacy envelope is valid");
    }

    #[test]
    fn v2_validation_rejects_duplicate_roster_entries() {
        let envelope = PairingEnvelope {
            sdk: "sdk".into(),
            ip: ip("10.77.0.1"),
            assigned_ip: Some(ip("10.77.0.4")),
            roster: Some(vec![ip("10.77.0.1"), ip("10.77.0.1")]),
        };
        assert!(matches!(
            envelope.validate(),
            Err(PairingError::InvalidText(_))
        ));
    }

    #[test]
    fn v2_validation_requires_the_roster_to_include_the_creator() {
        let envelope = PairingEnvelope {
            sdk: "sdk".into(),
            ip: ip("10.77.0.1"),
            assigned_ip: Some(ip("10.77.0.4")),
            roster: Some(vec![ip("10.77.0.2"), ip("10.77.0.4")]),
        };
        assert!(matches!(
            envelope.validate(),
            Err(PairingError::InvalidText(_))
        ));
    }

    #[test]
    fn v2_validation_rejects_invalid_assigned_addresses() {
        // Equal to the creator.
        let equal = PairingEnvelope {
            sdk: "sdk".into(),
            ip: ip("10.77.0.1"),
            assigned_ip: Some(ip("10.77.0.1")),
            roster: Some(vec![ip("10.77.0.1")]),
        };
        assert!(equal.validate().is_err());

        // Outside the /24.
        let outside = PairingEnvelope {
            sdk: "sdk".into(),
            ip: ip("10.77.0.1"),
            assigned_ip: Some(ip("10.88.0.4")),
            roster: Some(vec![ip("10.77.0.1")]),
        };
        assert!(outside.validate().is_err());
    }

    #[test]
    fn assigned_ip_without_a_roster_is_invalid_but_roster_only_is_valid() {
        let assigned_only = PairingEnvelope {
            sdk: "sdk".into(),
            ip: ip("10.77.0.1"),
            assigned_ip: Some(ip("10.77.0.4")),
            roster: None,
        };
        assert!(assigned_only.validate().is_err());

        let roster_only = PairingEnvelope {
            sdk: "sdk".into(),
            ip: ip("10.77.0.1"),
            assigned_ip: None,
            roster: Some(vec![ip("10.77.0.1"), ip("10.77.0.2")]),
        };
        roster_only
            .validate()
            .expect("ticket 034 roster-only envelope is valid");
    }

    #[test]
    fn v2_validation_rejects_a_roster_entry_outside_the_subnet() {
        let envelope = PairingEnvelope {
            sdk: "sdk".into(),
            ip: ip("10.77.0.1"),
            assigned_ip: Some(ip("10.77.0.4")),
            roster: Some(vec![ip("10.77.0.1"), ip("10.88.0.2")]),
        };
        assert!(envelope.validate().is_err());
    }

    #[test]
    fn v2_reserved_assigned_address_may_appear_in_the_roster() {
        // SPEC §9.1 example: the creator registers the assigned peer before
        // building the roster, so `.4` appears there as its own reserved slot.
        let envelope = PairingEnvelope {
            sdk: "sdk".into(),
            ip: ip("10.77.0.1"),
            assigned_ip: Some(ip("10.77.0.4")),
            roster: Some(vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.4")]),
        };
        envelope.validate().expect("reserved address is allowed");
    }

    #[test]
    fn envelope_roundtrips() {
        let self_ip = ip("10.77.0.1");
        let text = encode_pairing_text("INVITE-raw-text", self_ip);
        assert!(text.starts_with(PAIRING_ENVELOPE_PREFIX));
        let (sdk, decoded_ip) = decode_pairing_text(&text).expect("valid envelope");
        assert_eq!(sdk, "INVITE-raw-text");
        assert_eq!(decoded_ip, self_ip);
    }

    #[test]
    fn envelope_json_shape_is_stable() {
        let text = encode_pairing_text("sdk-text", ip("10.77.0.2"));
        let payload = text
            .strip_prefix(PAIRING_ENVELOPE_PREFIX)
            .expect("prefix present");
        let bytes = STANDARD.decode(payload).expect("valid base64");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("valid json");
        assert_eq!(value, serde_json::json!({"sdk": "sdk-text", "ip": 2}));
    }

    #[test]
    fn missing_prefix_is_invalid_text() {
        let err = decode_pairing_text("not-a-p2pnet-envelope").unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn bad_base64_is_invalid_text() {
        let err = decode_pairing_text("p2pnet1:not base64!!").unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn bad_json_is_invalid_text() {
        let text = format!("{PAIRING_ENVELOPE_PREFIX}{}", STANDARD.encode(b"not json"));
        let err = decode_pairing_text(&text).unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn invalid_virtual_ip_is_invalid_text() {
        let json = br#"{"sdk":"x","ip":"not-an-ip"}"#;
        let text = format!("{PAIRING_ENVELOPE_PREFIX}{}", STANDARD.encode(json));
        let err = decode_pairing_text(&text).unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
    }

    #[test]
    fn peer_using_our_ip_is_a_conflict() {
        let self_ip = ip("10.77.0.1");
        let text = encode_pairing_text("sdk", self_ip);
        let err = decode_for_peer(&text, self_ip, ip("10.77.0.2")).unwrap_err();
        assert!(matches!(err, PairingError::Conflict(found) if found == self_ip));
    }

    #[test]
    fn peer_ip_mismatch_is_reported() {
        let text = encode_pairing_text("sdk", ip("10.77.0.9"));
        let err = decode_for_peer(&text, ip("10.77.0.1"), ip("10.77.0.2")).unwrap_err();
        assert!(matches!(
            err,
            PairingError::PeerMismatch { expected, actual }
                if expected == ip("10.77.0.2") && actual == ip("10.77.0.9")
        ));
    }

    #[test]
    fn matching_peer_returns_the_raw_sdk_text() {
        let self_ip = ip("10.77.0.1");
        let peer = ip("10.77.0.2");
        let text = encode_pairing_text("sdk-text", peer);
        assert_eq!(
            decode_for_peer(&text, self_ip, peer).unwrap().sdk,
            "sdk-text"
        );
    }

    #[test]
    fn dotted_octet_and_the_mismatch_message_are_shared() {
        assert_eq!(dotted_octet(ip("10.77.0.1")), ".1");
        assert_eq!(dotted_octet(ip("10.77.0.254")), ".254");

        let message = address_mismatch_message(ip("10.77.0.3"), ip("10.77.0.2"));
        assert!(message.contains("旧版 INVITE"), "{message}");
        assert!(message.contains("分配地址为 .3"), "{message}");
        assert!(message.contains("本机配置为 .2"), "{message}");
        assert!(message.contains("连接阶段不分配地址"), "{message}");
        assert!(message.contains("重新执行 invite"), "{message}");
        assert!(!message.contains("config set-address"), "{message}");
        assert!(!message.contains("修改本机配置"), "{message}");
    }

    #[test]
    fn a_roster_only_invite_must_name_the_local_address() {
        let text =
            encode_invite_roster("sdk", ip("10.77.0.1"), &[ip("10.77.0.1"), ip("10.77.0.3")]);
        let err = decode_for_peer(&text, ip("10.77.0.2"), ip("10.77.0.1")).unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
        assert!(err.to_string().contains("不包含本机配置地址"), "{err}");
        assert!(!err.to_string().contains("config set-address"), "{err}");
    }

    #[test]
    fn a_consumed_sdk_invite_requires_a_fresh_invite() {
        let error = fresh_invite_required();
        assert_eq!(error.exit_code(), 5);
        assert!(
            error.to_string().contains("新的 INVITE"),
            "the user must be told to generate a fresh INVITE: {error}"
        );
        assert!(
            !error.to_string().contains("pairing is not ready"),
            "a consumed SDK state must not look like an unready session: {error}"
        );
    }

    #[test]
    fn direct_peer_errors_map_to_stable_categories() {
        assert_eq!(
            map_direct_peer_error(DirectPeerError::NoDirectPath),
            NetError::Transport(TransportError::NoDirectPath)
        );
        assert_eq!(
            map_direct_peer_error(DirectPeerError::Confirmation),
            NetError::Pairing(PairingError::CodeMismatch)
        );
        assert!(matches!(
            map_direct_peer_error(DirectPeerError::ManualSignal),
            NetError::Pairing(PairingError::InvalidText(_))
        ));
        // Any other SDK failure is a closed link, never a fabricated
        // `NoDirectPath` (SPEC §6.5).
        assert_eq!(
            map_direct_peer_error(DirectPeerError::IceCheck),
            NetError::Transport(TransportError::LinkClosed)
        );
    }
}
