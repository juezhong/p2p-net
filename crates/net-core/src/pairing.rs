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

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use p2p_sdk::peer_pin::ManualConfirmation;
use p2p_sdk::transport_session::ConnectedTransportPeer;
use p2p_sdk::{
    begin_creator, begin_joiner, DirectPeerError, PendingCreator, ReadyCreator, ReadyJoiner,
    TransportTuning,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::config::VirtualIp;
use crate::error::{NetError, PairingError, TransportError};

/// Prefix of every p2p-net pairing text.
pub const PAIRING_ENVELOPE_PREFIX: &str = "p2pnet1:";

/// How long a generated INVITE/REPLY text stays valid, in seconds.
///
/// This bounds the SDK signaling text only. Manual pairing has no
/// application-level timeout: the actor keeps the session until the user
/// cancels it, the engine stops, or the connection succeeds/fails.
const INVITE_VALIDITY_SECS: u64 = 1200;

/// Prefix/magic of the v2 SDK INVITE and REPLY wire formats.
///
/// Used only to pre-check a pasted REPLY before the SDK consumes its
/// one-time creator state; the SDK remains the authority on the payload.
const INVITE_V2_PREFIX: &str = "P2PR-INV2-";
const REPLY_V2_PREFIX: &str = "P2PR-REP2-";
const REPLY_MAGIC_V2: &[u8; 4] = b"P2R2";
const HASH_LENGTH: usize = 32;
const PROOF_LENGTH: usize = 32;

/// Fixed `10.77.0` prefix of the v0.1 virtual network (SPEC §8.1).
const VIRTUAL_PREFIX: [u8; 3] = [10, 77, 0];

/// SHA-256 of a raw v2 SDK INVITE packet, used to bind a REPLY to this INVITE.
fn offer_hash_from_invite(sdk_invite: &str) -> Option<[u8; 32]> {
    let raw = sdk_invite.strip_prefix(INVITE_V2_PREFIX)?;
    let packet = URL_SAFE_NO_PAD.decode(raw).ok()?;
    Some(Sha256::digest(packet).into())
}

/// Check a raw SDK REPLY before it is handed to the SDK.
///
/// `PendingCreator::receive_reply_now` consumes the one-time creator state
/// even when it returns an error, so a malformed, truncated or foreign REPLY
/// must be rejected here while the session can still be retried. The v2 wire
/// format ends with `offer_hash ‖ proof`; comparing the hash proves the reply
/// was produced for this INVITE.
fn validate_sdk_reply(sdk_reply: &str, offer_hash: Option<[u8; 32]>) -> Result<(), PairingError> {
    let raw = sdk_reply.strip_prefix(REPLY_V2_PREFIX).ok_or_else(|| {
        PairingError::InvalidText("REPLY 不是有效的 SDK 回复文本（前缀不匹配）".into())
    })?;
    let packet = URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| PairingError::InvalidText("REPLY base64 无效或已截断".into()))?;
    if packet.len() < 4 + 2 + 2 + HASH_LENGTH + PROOF_LENGTH || !packet.starts_with(REPLY_MAGIC_V2)
    {
        return Err(PairingError::InvalidText("REPLY 结构无效或已截断".into()));
    }
    if let Some(expected) = offer_hash {
        let start = packet.len() - HASH_LENGTH - PROOF_LENGTH;
        if packet[start..start + HASH_LENGTH] != expected[..] {
            return Err(PairingError::InvalidText(
                "REPLY 与本次 INVITE 不匹配（可能来自另一份 INVITE）；请重新粘贴".into(),
            ));
        }
    }
    Ok(())
}

/// Format a virtual IP as its last octet (`.3`).
///
/// Ticket 026 shows addresses this way in human-facing pairing output; the
/// actor, the interactive CLI and the INVITE summary share this helper so the
/// format cannot drift.
pub fn dotted_octet(ip: VirtualIp) -> String {
    format!(".{}", ip.get().octets()[3])
}

/// Actionable error for an INVITE that assigns a different address than the
/// one this node registered with `config init`.
///
/// The running engine snapshots the configuration at startup, so editing the
/// file alone has no effect: the user must stop the engine, run
/// `config set-address`, and restart (SPEC §9.1). Both the actor and the CLI
/// use this exact text.
pub fn address_mismatch_message(assigned: VirtualIp, configured: VirtualIp) -> String {
    format!(
        "INVITE 分配给 {}，但本机配置为 {}；请退出正在运行的引擎，运行 config set-address {}，然后重新启动 p2p-net 再重试",
        dotted_octet(assigned),
        dotted_octet(configured),
        assigned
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
    /// Validate a v2 envelope against SPEC §9.1.
    ///
    /// Legacy envelopes (both fields absent) are valid. A v2 envelope must
    /// carry both fields, keep every roster entry unique and inside the
    /// creator's /24, include the creator, and assign a distinct host address
    /// in the same /24. The assigned address may appear in the roster: the
    /// creator registers the joiner before building the book (SPEC example).
    pub fn validate(&self) -> Result<(), PairingError> {
        match (&self.assigned_ip, &self.roster) {
            (None, None) => Ok(()),
            (Some(assigned), Some(roster)) => {
                if !self.ip.is_same_subnet(*assigned) {
                    return Err(PairingError::InvalidText(format!(
                        "assigned IP {assigned} is outside the creator's /24"
                    )));
                }
                if *assigned == self.ip {
                    return Err(PairingError::Conflict(self.ip));
                }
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
                // Ticket 026: the address book must also name the freshly
                // assigned slot so the joiner imports a complete roster.
                if !seen.contains(assigned) {
                    return Err(PairingError::InvalidText(
                        "roster does not include the assigned address".to_string(),
                    ));
                }
                Ok(())
            }
            _ => Err(PairingError::InvalidText(
                "assigned_ip and roster must appear together".to_string(),
            )),
        }
    }

    /// Whether this is a legacy envelope with no v2 fields.
    pub fn is_legacy(&self) -> bool {
        self.assigned_ip.is_none() && self.roster.is_none()
    }

    /// Human-readable last-octet summary shown next to a generated INVITE
    /// (ticket 026):
    ///
    /// ```text
    /// 本机: .1
    /// 已用: .1, .2
    /// 给你的地址: .3
    /// ```
    ///
    /// Returns `None` for a legacy envelope that has no assigned address.
    pub fn address_summary(&self) -> Option<String> {
        let assigned = self.assigned_ip?;
        let roster = self.roster.as_deref()?;
        let used = roster
            .iter()
            .map(|ip| dotted_octet(*ip))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "本机: {}\n已用: {}\n给你的地址: {}",
            dotted_octet(self.ip),
            used,
            dotted_octet(assigned)
        ))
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

/// Wrap raw SDK INVITE text in a v2 envelope carrying the assigned address
/// and the creator's address book (SPEC §9.1).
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
/// A v2 envelope must assign exactly this side's virtual IP.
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
            return Err(PairingError::InvalidText(format!(
                "assigned IP {assigned} does not match this node's virtual IP {self_ip}"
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
    /// SHA-256 of this side's v2 INVITE packet (creator only). Used to reject
    /// a REPLY for another INVITE before the SDK consumes its one-time state.
    offer_hash: Option<[u8; 32]>,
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
        let (pending, invite) =
            begin_creator(local_interfaces, stun, unix_now()?, INVITE_VALIDITY_SECS)
                .await
                .map_err(map_direct_peer_error)?;
        let text = encode_pairing_text(&invite, self_ip);
        let pairing = Self {
            peer,
            self_ip,
            state: Some(State::AwaitingReply(pending)),
            confirmation: None,
            comparison_code: None,
            offer_hash: offer_hash_from_invite(&invite),
        };
        Ok((pairing, text))
    }

    /// Generate a v2 INVITE assigning `assigned_ip` to the joiner, using
    /// automatic interface and STUN discovery.
    pub async fn create_assigning(
        peer: VirtualIp,
        self_ip: VirtualIp,
        assigned_ip: VirtualIp,
        roster: Vec<VirtualIp>,
    ) -> Result<(Self, String), NetError> {
        let interfaces = discover_local_interfaces()?;
        let stun = p2p_sdk::direct_peer::discover_default_stun().await;
        Self::create_assigning_with(peer, self_ip, assigned_ip, roster, &interfaces, &stun).await
    }

    /// Generate a v2 INVITE with explicit local interfaces and STUN servers.
    pub async fn create_assigning_with(
        peer: VirtualIp,
        self_ip: VirtualIp,
        assigned_ip: VirtualIp,
        roster: Vec<VirtualIp>,
        local_interfaces: &[SocketAddr],
        stun: &[SocketAddr],
    ) -> Result<(Self, String), NetError> {
        // Validate the v2 fields before touching the network.
        PairingEnvelope {
            sdk: String::new(),
            ip: self_ip,
            assigned_ip: Some(assigned_ip),
            roster: Some(roster.clone()),
        }
        .validate()?;
        let (pending, invite) =
            begin_creator(local_interfaces, stun, unix_now()?, INVITE_VALIDITY_SECS)
                .await
                .map_err(map_direct_peer_error)?;
        let text = encode_invite_v2(&invite, self_ip, assigned_ip, &roster);
        let pairing = Self {
            peer,
            self_ip,
            state: Some(State::AwaitingReply(pending)),
            confirmation: None,
            comparison_code: None,
            offer_hash: offer_hash_from_invite(&invite),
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
            offer_hash: None,
        };
        pairing.finish_ready()?;
        Ok((pairing, text))
    }

    /// Consume the peer's REPLY on the creating side.
    pub fn submit_reply(&mut self, reply: &str) -> Result<(), NetError> {
        let state = self.state.take().ok_or_else(not_ready)?;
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
                // The SDK consumes `pending` even on failure, so every check
                // that can be made without it runs first. A malformed,
                // truncated or foreign REPLY leaves the session retryable.
                if let Err(err) = validate_sdk_reply(&sdk_reply.sdk, self.offer_hash) {
                    self.state = Some(State::AwaitingReply(pending));
                    return Err(err.into());
                }
                let ready = pending
                    .receive_reply_now(&sdk_reply.sdk)
                    .map_err(map_direct_peer_error)?;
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
    fn address_summary_uses_last_octets_and_includes_everyone() {
        let envelope = decode_envelope(&v2()).expect("valid v2 envelope");
        assert_eq!(
            envelope.address_summary().as_deref(),
            Some("本机: .1\n已用: .1, .2, .4\n给你的地址: .4")
        );
        let legacy = decode_envelope(&encode_pairing_text("sdk", ip("10.77.0.1"))).expect("legacy");
        assert_eq!(legacy.address_summary(), None);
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
    fn v2_assigned_and_roster_must_appear_together() {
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
            roster: Some(vec![ip("10.77.0.1")]),
        };
        assert!(roster_only.validate().is_err());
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
        assert!(message.contains("INVITE 分配给 .3"), "{message}");
        assert!(message.contains("本机配置为 .2"), "{message}");
        assert!(message.contains("退出正在运行的引擎"), "{message}");
        assert!(
            message.contains("config set-address 10.77.0.3"),
            "{message}"
        );
        assert!(message.contains("重新启动"), "{message}");
    }

    fn synthetic_invite(packet: &[u8]) -> String {
        format!("{INVITE_V2_PREFIX}{}", URL_SAFE_NO_PAD.encode(packet))
    }

    /// Build a v2 REPLY-shaped packet whose final `offer_hash ‖ proof` tail is
    /// `offer_hash`. Internal sections are opaque to the pre-check.
    fn synthetic_reply(offer_hash: [u8; HASH_LENGTH]) -> String {
        let mut packet = REPLY_MAGIC_V2.to_vec();
        packet.extend_from_slice(&1u16.to_be_bytes());
        packet.push(b'x');
        packet.extend_from_slice(&1u16.to_be_bytes());
        packet.push(b'y');
        packet.extend_from_slice(&[0u8; 8]); // opaque certificate block
        packet.extend_from_slice(&offer_hash);
        packet.extend_from_slice(&[0u8; PROOF_LENGTH]);
        format!("{REPLY_V2_PREFIX}{}", URL_SAFE_NO_PAD.encode(packet))
    }

    #[test]
    fn offer_hash_is_derived_from_the_raw_sdk_invite_packet() {
        let packet = b"P2I2some-invite-bytes";
        let invite = synthetic_invite(packet);
        let expected: [u8; 32] = Sha256::digest(packet).into();
        assert_eq!(offer_hash_from_invite(&invite), Some(expected));
        assert_eq!(offer_hash_from_invite("not-an-invite"), None);
    }

    #[test]
    fn sdk_reply_precheck_accepts_a_matching_reply() {
        let invite = synthetic_invite(b"P2I2offer");
        let hash = offer_hash_from_invite(&invite).expect("offer hash");
        validate_sdk_reply(&synthetic_reply(hash), Some(hash)).expect("matching reply");
    }

    #[test]
    fn sdk_reply_precheck_rejects_truncated_or_foreign_text() {
        let invite = synthetic_invite(b"P2I2offer");
        let hash = offer_hash_from_invite(&invite).expect("offer hash");

        // A REPLY for another INVITE carries a different offer hash.
        let foreign = synthetic_reply([7u8; HASH_LENGTH]);
        let err = validate_sdk_reply(&foreign, Some(hash)).unwrap_err();
        assert!(matches!(err, PairingError::InvalidText(_)), "{err:?}");
        assert!(err.to_string().contains("不匹配"), "{err}");

        // Garbage, truncation and a wrong wire version are rejected before
        // the SDK consumes the one-time creator state.
        for text in [
            "not-a-reply".to_string(),
            format!("{REPLY_V2_PREFIX}!!!not-base64!!!"),
            format!("{REPLY_V2_PREFIX}{}", URL_SAFE_NO_PAD.encode(b"P2R2")),
            format!("P2PR-REP1-{}", URL_SAFE_NO_PAD.encode(b"P2PAxxxx")),
            synthetic_reply(hash)[..REPLY_V2_PREFIX.len() + 4].to_string(),
        ] {
            assert!(
                validate_sdk_reply(&text, Some(hash)).is_err(),
                "must reject {text:?}"
            );
        }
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
