//! Peer-introduction control protocol (ticket 021, SPEC §9.6).
//!
//! Introduction runs on the already authenticated managed QUIC link of each
//! peer: every message is one bidirectional stream carrying a `u32`
//! big-endian length prefix followed by a JSON document of at most
//! [`MAX_CONTROL_FRAME_BYTES`]. The DATAGRAM data plane is untouched.
//!
//! This module is transport free: it owns the wire types, frame codec, replay
//! deduplication and the pure validation/routing rules. [`crate::sdk_link`]
//! provides the QUIC transport through [`ControlTransport`].

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::config::VirtualIp;
use crate::credential::JoinNonce;
pub use crate::domain::GoingAwayReason;
use crate::member_identity::{PublicMember, RemovalRecord};
use crate::pairing::{decode_envelope, PairingEnvelope};
use crate::reservation::{
    validate_addresses, validate_host_address, validate_roster, Reservation, ReservationState,
    DEFAULT_TTL, MAX_TTL,
};

/// Current control protocol version.
pub const CONTROL_VERSION: u8 = 1;

/// Maximum JSON payload of one control frame (SPEC §9.6.1).
pub const MAX_CONTROL_FRAME_BYTES: usize = 64 * 1024;

/// Size of the big-endian length prefix.
pub const LENGTH_PREFIX_BYTES: usize = 4;

/// Largest frame including the length prefix.
pub const MAX_CONTROL_WIRE_BYTES: usize = MAX_CONTROL_FRAME_BYTES + LENGTH_PREFIX_BYTES;

/// Default number of `(from, msg_id)` pairs remembered for replay rejection.
pub const DEFAULT_DEDUP_CAPACITY: usize = 512;

/// Control-channel message body (SPEC §9.6.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlBody {
    /// Sender's address book; the receiver merges it (ticket 020).
    Roster {
        /// Every virtual IP the sender knows, including itself.
        members: Vec<VirtualIp>,
        /// Monotonic sender-side roster epoch.
        epoch: u64,
        /// Optional display-only names per member IP (ticket 039).
        ///
        /// Never an identity: names may collide and are ignored for trust,
        /// routing, address allocation and membership. `default` keeps old
        /// messages decodable; `skip_serializing_if` keeps old JSON stable.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        names: BTreeMap<VirtualIp, String>,
        /// Member-identity directory (ticket 18): `(id, address)` pairs only.
        ///
        /// This is the stable-identity half of the roster sync. A note (个人
        /// 备注), ban list or invite secret never appears here: [`PublicMember`]
        /// has no such field, so the type cannot carry one. Absent on old
        /// messages defaults to empty; `skip_serializing_if` keeps old JSON
        /// stable when there is nothing to advertise.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        directory: Vec<PublicMember>,
        /// Membership policy (ticket 22): the network creator, the invite
        /// permission and removal/leave records. Absent on old messages
        /// defaults to the open policy; `skip_serializing_if` keeps old JSON
        /// stable when nothing is set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        creator: Option<String>,
        #[serde(default = "crate::member_identity::default_invite_open")]
        invite_open: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removals: Vec<RemovalRecord>,
    },
    /// A creator's invitation for `to`, normally forwarded by an introducer.
    PairOffer {
        /// Correlates the offer, answer and commit.
        session_id: String,
        /// `p2pnet1` INVITE text.
        invite: String,
        /// Creator's address book, including the target.
        roster: Vec<VirtualIp>,
        /// Creator's authenticated member identity (hex, ticket 24).
        ///
        /// Carried so the target can verify who is creating, independently of
        /// the introducer's word. Absent on old messages (empty string) keeps
        /// the wire backward-compatible.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        creator_id: String,
        /// Target's authenticated member identity (hex, ticket 24).
        ///
        /// The target uses this to verify the offer is addressed to its own
        /// identity, so a coordinator cannot silently redirect an offer to a
        /// different device. Absent on old messages defaults to empty.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        target_id: String,
    },
    /// The target's reply, forwarded back to the creator.
    PairAnswer {
        /// Session correlation id from the offer.
        session_id: String,
        /// `p2pnet1` REPLY text.
        reply: String,
    },
    /// Creator tells the target its reply was accepted and both may connect.
    PairCommit {
        /// Session correlation id from the offer.
        session_id: String,
    },
    /// Either side rejects an offer/answer with a human-readable reason.
    PairReject {
        /// Session correlation id from the offer.
        session_id: String,
        /// Redaction-safe rejection reason.
        reason: String,
    },
    /// Config-stage address reservation broadcast (ticket 033).
    ///
    /// This does **not** create a member or modify the roster: it only tells
    /// connected members to keep an address out of the allocation pool.
    AddressReservation {
        /// Monotonic reservation state.
        state: ReservationState,
        /// Owner/inviter that generated the reservation.
        inviter: VirtualIp,
        /// Address handed to the joiner.
        assigned: VirtualIp,
        /// Nonce shared with the short credential/receipt.
        ///
        /// Stored as a typed `JoinNonce`; the serde helper keeps the existing
        /// JSON array (`[u8; 8]`) wire shape.
        #[serde(with = "crate::credential::nonce_array")]
        nonce: JoinNonce,
        /// Optional hint roster; never merged into the peer table.
        #[serde(default)]
        roster: Vec<VirtualIp>,
        /// Owner-monotonic epoch; stale values are ignored.
        epoch: u64,
        /// Original broadcast source, for loop/duplicate detection.
        origin: VirtualIp,
        /// Hop limit; default 1. This is a count, never a time.
        #[serde(default = "default_reservation_ttl")]
        ttl: u8,
    },
    /// Sender is gracefully leaving this authenticated session (ticket 040).
    ///
    /// This is a direct, authenticated notice: it is never forwarded through an
    /// introducer and never carries application data. The receiver closes the
    /// sender's session instead of waiting for a reconnect.
    GoingAway {
        /// Why the sender is leaving. Absent on the wire defaults to
        /// `shutdown`, so a future/looser sender stays decodable.
        #[serde(default)]
        reason: GoingAwayReason,
    },
}

fn default_reservation_ttl() -> u8 {
    DEFAULT_TTL
}

/// One control message with the envelope fields required by SPEC §9.6.1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlMessage {
    /// Protocol version.
    pub version: u8,
    /// Sender-instance-unique message id used for `(from, msg_id)` replay
    /// rejection. Opaque to receivers; see SPEC §9.6.1.
    pub msg_id: String,
    /// Original author of the message (not the forwarding introducer).
    pub from: VirtualIp,
    /// Final recipient (not the forwarding introducer).
    pub to: VirtualIp,
    /// Message payload, flattened so JSON carries a top-level `kind`.
    #[serde(flatten)]
    pub body: ControlBody,
}

impl ControlMessage {
    /// Build a version-1 message.
    pub fn new(
        msg_id: impl Into<String>,
        from: VirtualIp,
        to: VirtualIp,
        body: ControlBody,
    ) -> Self {
        Self {
            version: CONTROL_VERSION,
            msg_id: msg_id.into(),
            from,
            to,
            body,
        }
    }

    /// Stable kind name carried on the wire.
    pub fn kind(&self) -> &'static str {
        self.body.kind_name()
    }

    /// Session id when the body carries one.
    pub fn session_id(&self) -> Option<&str> {
        match &self.body {
            ControlBody::PairOffer { session_id, .. }
            | ControlBody::PairAnswer { session_id, .. }
            | ControlBody::PairCommit { session_id }
            | ControlBody::PairReject { session_id, .. } => Some(session_id),
            ControlBody::Roster { .. }
            | ControlBody::AddressReservation { .. }
            | ControlBody::GoingAway { .. } => None,
        }
    }

    /// Whether this body may be forwarded for a different final recipient.
    pub fn is_forwardable(&self) -> bool {
        match &self.body {
            ControlBody::Roster { .. } => false,
            // A reservation may travel one or more hops while `ttl` lasts;
            // `ttl` is a hop count, not an expiry.
            ControlBody::AddressReservation { ttl, .. } => *ttl > 0,
            // A graceful leave is a direct, authenticated statement about this
            // very channel; an introducer must never relay it.
            ControlBody::GoingAway { .. } => false,
            _ => true,
        }
    }
}

/// Control-protocol error. A bad frame is counted and dropped; it never
/// reaches the DATAGRAM data plane.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ControlError {
    /// JSON payload exceeds [`MAX_CONTROL_FRAME_BYTES`].
    #[error("control frame is too large: {0} bytes (maximum {MAX_CONTROL_FRAME_BYTES})")]
    TooLarge(usize),
    /// Fewer than four bytes of length prefix.
    #[error("control frame is truncated")]
    Truncated,
    /// Declared length does not match the received bytes.
    #[error("control frame length mismatch: declared {declared}, received {actual}")]
    LengthMismatch {
        /// Length from the prefix.
        declared: usize,
        /// Bytes actually received after the prefix.
        actual: usize,
    },
    /// JSON could not be decoded.
    #[error("invalid control JSON: {0}")]
    InvalidJson(String),
    /// Unsupported protocol version.
    #[error("unsupported control protocol version {0}")]
    UnsupportedVersion(u8),
    /// Message is addressed to another node.
    #[error("control message is not addressed to this node")]
    NotForUs,
    /// Offer validation failed.
    #[error("invalid pair offer: {0}")]
    InvalidOffer(String),
    /// Message is malformed at the routing layer.
    #[error("invalid control message: {0}")]
    InvalidMessage(String),
}

impl From<serde_json::Error> for ControlError {
    fn from(error: serde_json::Error) -> Self {
        ControlError::InvalidJson(error.to_string())
    }
}

/// Encode one message as `u32 BE length || JSON`.
pub fn encode_frame(message: &ControlMessage) -> Result<Vec<u8>, ControlError> {
    let json = serde_json::to_vec(message)?;
    if json.len() > MAX_CONTROL_FRAME_BYTES {
        return Err(ControlError::TooLarge(json.len()));
    }
    let mut frame = Vec::with_capacity(LENGTH_PREFIX_BYTES + json.len());
    frame.extend_from_slice(&(json.len() as u32).to_be_bytes());
    frame.extend_from_slice(&json);
    Ok(frame)
}

/// Decode exactly one frame. Trailing or missing bytes are rejected.
pub fn decode_frame(frame: &[u8]) -> Result<ControlMessage, ControlError> {
    if frame.len() < LENGTH_PREFIX_BYTES {
        return Err(ControlError::Truncated);
    }
    let declared = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    if declared > MAX_CONTROL_FRAME_BYTES {
        return Err(ControlError::TooLarge(declared));
    }
    let actual = frame.len() - LENGTH_PREFIX_BYTES;
    if declared != actual {
        return Err(ControlError::LengthMismatch { declared, actual });
    }
    let message: ControlMessage = serde_json::from_slice(&frame[LENGTH_PREFIX_BYTES..])?;
    if message.version != CONTROL_VERSION {
        return Err(ControlError::UnsupportedVersion(message.version));
    }
    Ok(message)
}

/// Bounded `(from, msg_id)` replay filter.
#[derive(Debug)]
pub struct ControlDedup {
    seen: HashSet<(VirtualIp, String)>,
    order: VecDeque<(VirtualIp, String)>,
    capacity: usize,
}

impl ControlDedup {
    /// Create a filter remembering `capacity` message ids.
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            seen: HashSet::with_capacity(capacity),
            order: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Record a message id. Returns `true` the first time it is seen and
    /// `false` for a replay.
    pub fn record(&mut self, from: VirtualIp, msg_id: &str) -> bool {
        let key = (from, msg_id.to_owned());
        if !self.seen.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > self.capacity {
            if let Some(evicted) = self.order.pop_front() {
                self.seen.remove(&evicted);
            }
        }
        true
    }

    /// Forget every remembered id from `peer`.
    ///
    /// A new authenticated control channel starts a fresh replay history for
    /// that sender. This is defensive: [`ControlMessage`] ids are already
    /// unique per engine instance (ticket 044), so a legitimate restart is not
    /// a replay even before this cleanup.
    pub fn clear_peer(&mut self, peer: VirtualIp) {
        self.seen.retain(|(from, _)| *from != peer);
        self.order.retain(|(from, _)| *from != peer);
    }

    /// Number of remembered ids.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Whether the filter is empty.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

impl Default for ControlDedup {
    fn default() -> Self {
        Self::new(DEFAULT_DEDUP_CAPACITY)
    }
}

/// Deterministic creator rule: the smaller virtual IP initiates, the larger
/// waits (SPEC §9.6.3).
pub fn is_deterministic_creator(self_ip: VirtualIp, peer: VirtualIp) -> bool {
    self_ip.get() < peer.get()
}

/// Pick the introducer for `target` from connected peers.
///
/// When the target's roster is known, only a connected peer the target itself
/// lists is eligible; otherwise any connected peer may be asked (it will drop
/// the offer and reject if it has no link to the target).
pub fn select_introducer(
    target: VirtualIp,
    connected: &[VirtualIp],
    target_roster: Option<&[VirtualIp]>,
) -> Option<VirtualIp> {
    let mut candidates: Vec<VirtualIp> = connected
        .iter()
        .copied()
        .filter(|peer| *peer != target)
        .collect();
    candidates.sort_by_key(|peer| peer.get());
    match target_roster {
        Some(roster) => candidates
            .into_iter()
            .find(|candidate| roster.contains(candidate)),
        None => candidates.first().copied(),
    }
}

/// A `PairOffer` that passed target-side validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPairOffer {
    /// Original creator.
    pub creator: VirtualIp,
    /// Introducer that delivered the message.
    pub introducer: VirtualIp,
    /// Session correlation id.
    pub session_id: String,
    /// Validated INVITE text.
    pub invite: String,
    /// Creator's address book from the envelope.
    pub roster: Vec<VirtualIp>,
    /// Creator's authenticated member identity (empty on a legacy offer).
    pub creator_id: String,
    /// Target's authenticated member identity (empty on a legacy offer).
    pub target_id: String,
}

/// Validate a `PairOffer` at the target (SPEC §9.6.3).
///
/// The channel sender is the introducer (`channel_from`), while `message.from`
/// is the original creator. The offer, the INVITE envelope and the roster must
/// agree with each other; the roster must contain the creator and this node and
/// be mergeable (de-duplicated, same /24, within the peer cap). The target does
/// **not** need a symmetric pre-existing address book: members it does not yet
/// know are merged after acceptance. A mismatch is a protocol error the caller
/// turns into `PairReject`.
pub fn validate_pair_offer(
    message: &ControlMessage,
    channel_from: VirtualIp,
    self_ip: VirtualIp,
) -> Result<ValidatedPairOffer, ControlError> {
    if message.to != self_ip {
        return Err(ControlError::NotForUs);
    }
    let ControlBody::PairOffer {
        session_id,
        invite,
        roster,
        creator_id,
        target_id,
    } = &message.body
    else {
        return Err(ControlError::InvalidMessage(
            "expected a pair offer".to_string(),
        ));
    };
    if message.from == self_ip {
        return Err(ControlError::InvalidOffer(
            "creator cannot be this node".to_string(),
        ));
    }
    if channel_from == message.from {
        return Err(ControlError::InvalidOffer(
            "pair offer must arrive through an introducer".to_string(),
        ));
    }
    if session_id.is_empty() || session_id.len() > 128 {
        return Err(ControlError::InvalidOffer(
            "session id must be 1..=128 bytes".to_string(),
        ));
    }

    let envelope: PairingEnvelope = decode_envelope(invite)
        .map_err(|error| ControlError::InvalidOffer(format!("invalid invite: {error}")))?;
    envelope
        .validate()
        .map_err(|error| ControlError::InvalidOffer(format!("invalid envelope: {error}")))?;
    if envelope.ip != message.from {
        return Err(ControlError::InvalidOffer(format!(
            "envelope creator {} does not match offer from {}",
            envelope.ip, message.from
        )));
    }
    // Ticket 034: new connection-stage INVITEs carry no `assigned_ip`; the
    // target keeps the address already written by `config init`. A legacy v2
    // INVITE may still assign this node's address, but any other value is
    // rejected without ever suggesting that the target change its config.
    if let Some(assigned) = envelope.assigned_ip {
        if assigned != self_ip {
            return Err(ControlError::InvalidOffer(format!(
                "legacy offer assigns {assigned}, but this node is configured as {self_ip}; the inviter must re-invite the same reservation address"
            )));
        }
    }
    let envelope_roster = envelope.roster.clone().unwrap_or_default();
    if envelope_roster != *roster {
        return Err(ControlError::InvalidOffer(
            "offer roster differs from the invite roster".to_string(),
        ));
    }
    if roster.is_empty() || !roster.contains(&self_ip) || !roster.contains(&message.from) {
        return Err(ControlError::InvalidOffer(
            "roster must contain both the creator and this node".to_string(),
        ));
    }
    // `envelope.validate()` already rejected duplicates and out-of-subnet
    // members. Keep only what `merge_peers` can accept: the roster's own node
    // is ignored, so at most MAX_PEERS other members may remain.
    let peer_count = roster.iter().filter(|member| **member != self_ip).count();
    if peer_count > crate::config::MAX_PEERS {
        return Err(ControlError::InvalidOffer(format!(
            "roster has {peer_count} peers, above the limit of {}",
            crate::config::MAX_PEERS
        )));
    }

    Ok(ValidatedPairOffer {
        creator: message.from,
        introducer: channel_from,
        session_id: session_id.clone(),
        invite: invite.clone(),
        roster: roster.clone(),
        creator_id: creator_id.clone(),
        target_id: target_id.clone(),
    })
}

/// Validate a received `AddressReservation` and turn it into a remote
/// [`Reservation`] for the merge stage (ticket 033).
///
/// The message must be addressed to this node and arrive on an authenticated
/// control stream (the caller passes the authenticated `channel_from`). A
/// message that claims this node as its inviter is rejected: only the owner may
/// advance its own reservation. The roster is a validation hint and is never
/// merged into the peer table.
pub fn validate_address_reservation(
    message: &ControlMessage,
    self_ip: VirtualIp,
) -> Result<Reservation, ControlError> {
    if message.to != self_ip {
        return Err(ControlError::NotForUs);
    }
    let ControlBody::AddressReservation {
        state,
        inviter,
        assigned,
        nonce,
        roster,
        epoch,
        origin,
        ttl,
    } = &message.body
    else {
        return Err(ControlError::InvalidMessage(
            "expected an address reservation".to_string(),
        ));
    };
    if *inviter == self_ip {
        return Err(ControlError::InvalidMessage(
            "reservation claims this node as its inviter".to_string(),
        ));
    }
    if *assigned == self_ip {
        return Err(ControlError::InvalidMessage(
            "reservation assigns this node's own address".to_string(),
        ));
    }
    if *ttl > MAX_TTL {
        return Err(ControlError::InvalidMessage(format!(
            "reservation ttl {ttl} exceeds {MAX_TTL}"
        )));
    }
    validate_addresses(*inviter, *assigned)
        .map_err(|error| ControlError::InvalidMessage(error.to_string()))?;
    // `origin` is only a loop/duplicate hint but must still be a virtual host
    // in the fixed network.
    validate_host_address(*origin)
        .map_err(|error| ControlError::InvalidMessage(error.to_string()))?;
    validate_roster(roster, *inviter, *assigned)
        .map_err(|error| ControlError::InvalidMessage(error.to_string()))?;
    Ok(Reservation::new(
        *inviter, *assigned, *nonce, *state, false, *epoch, 0,
    ))
}

/// Transport-side control failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ControlSendError {
    /// No authenticated connection is currently usable.
    #[error("control channel is not connected")]
    Closed,
    /// Frame exceeds the protocol limit.
    #[error("control frame is too large")]
    TooLarge,
    /// QUIC stream or connection failure.
    #[error("control stream failed: {0}")]
    Io(String),
}

impl From<ControlError> for ControlSendError {
    fn from(error: ControlError) -> Self {
        match error {
            ControlError::TooLarge(_) => ControlSendError::TooLarge,
            other => ControlSendError::Io(other.to_string()),
        }
    }
}

impl fmt::Display for ControlBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind_name())
    }
}

impl ControlBody {
    /// Stable kind name shared by the wire form, logs and [`ControlMessage::kind`].
    pub fn kind_name(&self) -> &'static str {
        match self {
            ControlBody::Roster { .. } => "roster",
            ControlBody::PairOffer { .. } => "pair_offer",
            ControlBody::PairAnswer { .. } => "pair_answer",
            ControlBody::PairCommit { .. } => "pair_commit",
            ControlBody::PairReject { .. } => "pair_reject",
            ControlBody::AddressReservation { .. } => "address_reservation",
            ControlBody::GoingAway { .. } => "going_away",
        }
    }
}

/// Counters for one control channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ControlStats {
    /// Successfully sent frames.
    pub sent: u64,
    /// Send attempts that failed.
    pub send_failures: u64,
    /// Successfully decoded incoming frames.
    pub received: u64,
    /// Frames rejected for size, framing or JSON errors.
    pub malformed: u64,
    /// Incoming messages dropped because the bounded queue was full.
    #[serde(default)]
    pub dropped: u64,
}

/// One authenticated control transport to a single peer.
#[async_trait::async_trait]
pub trait ControlTransport: Send + Sync {
    /// Send one control frame; every call opens its own bidirectional stream.
    async fn send_control(&self, message: &ControlMessage) -> Result<(), ControlSendError>;

    /// Take the bounded incoming message receiver exactly once.
    ///
    /// The channel is bounded so a peer cannot make the process grow memory
    /// without limit; full queues drop and count messages.
    fn take_incoming(&self) -> Option<mpsc::Receiver<ControlMessage>>;

    /// Snapshot this channel's counters.
    fn stats(&self) -> ControlStats;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::member_identity::RemovalKind;

    fn ip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid test virtual ip")
    }

    fn roster_message(from: &str, to: &str, members: &[&str]) -> ControlMessage {
        ControlMessage::new(
            "m-roster",
            ip(from),
            ip(to),
            ControlBody::Roster {
                members: members.iter().map(|member| ip(member)).collect(),
                epoch: 7,
                names: BTreeMap::new(),
                directory: Vec::new(),
                creator: None,
                invite_open: true,
                removals: Vec::new(),
            },
        )
    }

    #[test]
    fn old_roster_without_a_names_map_still_decodes() {
        let json = r#"{
            "version": 1,
            "msg_id": "m-roster-old",
            "from": "10.77.0.1",
            "to": "10.77.0.2",
            "kind": "roster",
            "members": ["10.77.0.1", "10.77.0.2"],
            "epoch": 7
        }"#;
        let message: ControlMessage =
            serde_json::from_str(json).expect("an old roster without names decodes");
        match message.body {
            ControlBody::Roster {
                members,
                epoch,
                names,
                directory,
                creator,
                invite_open,
                removals,
            } => {
                assert_eq!(members, vec![ip("10.77.0.1"), ip("10.77.0.2")]);
                assert_eq!(epoch, 7);
                assert!(names.is_empty(), "absent names map defaults to empty");
                assert!(
                    directory.is_empty(),
                    "absent directory defaults to empty (old message)"
                );
                assert!(creator.is_none(), "absent creator defaults to none");
                assert!(invite_open, "absent invite_open defaults to open");
                assert!(removals.is_empty(), "absent removals defaults to empty");
            }
            other => panic!("expected a roster, got {other:?}"),
        }
    }

    #[test]
    fn roster_names_roundtrip_and_serialize_as_string_keys() {
        let mut names = BTreeMap::new();
        names.insert(ip("10.77.0.1"), "fedora-vm".to_string());
        let message = ControlMessage::new(
            "m-roster-names",
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            ControlBody::Roster {
                members: vec![ip("10.77.0.1"), ip("10.77.0.2")],
                epoch: 3,
                names: names.clone(),
                directory: Vec::new(),
                creator: None,
                invite_open: true,
                removals: Vec::new(),
            },
        );

        let frame = encode_frame(&message).expect("encode");
        assert_eq!(decode_frame(&frame).expect("decode"), message);
        let json: serde_json::Value = serde_json::to_value(&message).expect("json");
        assert_eq!(
            json.get("names").and_then(|value| value.get("10.77.0.1")),
            Some(&serde_json::Value::String("fedora-vm".to_string())),
            "names is a map keyed by virtual IP: {json}"
        );
    }

    #[test]
    fn roster_directory_roundtrips_without_a_note_field() {
        let directory = vec![PublicMember {
            id: "ab".repeat(32),
            address: ip("10.77.0.2"),
            inviter: None,
        }];
        let message = ControlMessage::new(
            "m-roster-directory",
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            ControlBody::Roster {
                members: vec![ip("10.77.0.1"), ip("10.77.0.2")],
                epoch: 9,
                names: BTreeMap::new(),
                directory: directory.clone(),
                creator: None,
                invite_open: true,
                removals: Vec::new(),
            },
        );

        assert_eq!(
            decode_frame(&encode_frame(&message).expect("encode")).expect("decode"),
            message
        );

        let json: serde_json::Value = serde_json::to_value(&message).expect("json");
        let entry = &json["directory"][0];
        assert_eq!(entry["id"], "ab".repeat(32));
        assert_eq!(entry["address"], "10.77.0.2");
        assert!(
            entry.get("note").is_none(),
            "a directory entry must not carry a note: {json}"
        );
    }

    #[test]
    fn roster_membership_policy_roundtrips_without_a_secret() {
        let creator = "cd".repeat(32);
        let message = ControlMessage::new(
            "m-roster-policy",
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            ControlBody::Roster {
                members: vec![ip("10.77.0.1"), ip("10.77.0.2")],
                epoch: 11,
                names: BTreeMap::new(),
                directory: Vec::new(),
                creator: Some(creator.clone()),
                invite_open: false,
                removals: vec![RemovalRecord {
                    id: "ef".repeat(32),
                    kind: RemovalKind::Removed,
                }],
            },
        );

        assert_eq!(
            decode_frame(&encode_frame(&message).expect("encode")).expect("decode"),
            message
        );

        let json: serde_json::Value = serde_json::to_value(&message).expect("json");
        assert_eq!(json["creator"], creator);
        assert_eq!(json["invite_open"], false);
        assert_eq!(json["removals"][0]["id"], "ef".repeat(32));
        assert_eq!(json["removals"][0]["kind"], "removed");
        assert!(
            json.get("note").is_none(),
            "the policy must not carry a note or secret: {json}"
        );
    }

    fn offer() -> ControlMessage {
        let creator = ip("10.77.0.1");
        let target = ip("10.77.0.3");
        let roster = vec![creator, ip("10.77.0.2"), target];
        let invite = crate::pairing::encode_invite_v2("raw-invite", creator, target, &roster);
        ControlMessage::new(
            "m-offer",
            creator,
            target,
            ControlBody::PairOffer {
                session_id: "s-1".to_string(),
                invite,
                roster,
                creator_id: String::new(),
                target_id: String::new(),
            },
        )
    }

    fn going_away(reason: GoingAwayReason) -> ControlMessage {
        ControlMessage::new(
            "m-going-away",
            ip("10.77.0.2"),
            ip("10.77.0.1"),
            ControlBody::GoingAway { reason },
        )
    }

    fn reservation_message() -> ControlMessage {
        ControlMessage::new(
            "m-reservation",
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            ControlBody::AddressReservation {
                state: ReservationState::Offered,
                inviter: ip("10.77.0.1"),
                assigned: ip("10.77.0.3"),
                nonce: [7; crate::reservation::NONCE_LEN].into(),
                roster: vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.3")],
                epoch: 4,
                origin: ip("10.77.0.1"),
                ttl: 1,
            },
        )
    }

    #[test]
    fn every_control_kind_roundtrips_through_a_frame() {
        let messages = vec![
            roster_message("10.77.0.1", "10.77.0.2", &["10.77.0.1", "10.77.0.2"]),
            offer(),
            ControlMessage::new(
                "m-answer",
                ip("10.77.0.3"),
                ip("10.77.0.1"),
                ControlBody::PairAnswer {
                    session_id: "s-1".to_string(),
                    reply: "raw-reply".to_string(),
                },
            ),
            ControlMessage::new(
                "m-commit",
                ip("10.77.0.1"),
                ip("10.77.0.3"),
                ControlBody::PairCommit {
                    session_id: "s-1".to_string(),
                },
            ),
            ControlMessage::new(
                "m-reject",
                ip("10.77.0.3"),
                ip("10.77.0.1"),
                ControlBody::PairReject {
                    session_id: "s-1".to_string(),
                    reason: "roster mismatch".to_string(),
                },
            ),
            reservation_message(),
            going_away(GoingAwayReason::Shutdown),
            going_away(GoingAwayReason::Disconnect),
        ];
        for message in messages {
            assert_eq!(
                message.kind(),
                message.body.kind_name(),
                "the wire kind and the logging kind must agree"
            );
            let frame = encode_frame(&message).expect("encode");
            assert_eq!(
                u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize,
                frame.len() - LENGTH_PREFIX_BYTES
            );
            assert_eq!(decode_frame(&frame).expect("decode"), message);
        }
    }

    #[test]
    fn json_carries_version_msg_id_from_to_and_kind() {
        let value = serde_json::to_value(roster_message(
            "10.77.0.1",
            "10.77.0.2",
            &["10.77.0.1", "10.77.0.2"],
        ))
        .expect("json");
        assert_eq!(value["version"], 1);
        assert_eq!(value["msg_id"], "m-roster");
        assert_eq!(value["from"], "10.77.0.1");
        assert_eq!(value["to"], "10.77.0.2");
        assert_eq!(value["kind"], "roster");
        assert_eq!(value["epoch"], 7);
    }

    #[test]
    fn frames_above_64_kib_are_rejected_both_ways() {
        let creator = ip("10.77.0.1");
        let target = ip("10.77.0.2");
        let huge = ControlMessage::new(
            "m-huge",
            creator,
            target,
            ControlBody::PairAnswer {
                session_id: "s".to_string(),
                reply: "x".repeat(MAX_CONTROL_FRAME_BYTES),
            },
        );
        assert!(matches!(
            encode_frame(&huge),
            Err(ControlError::TooLarge(_))
        ));

        let mut frame = Vec::with_capacity(LENGTH_PREFIX_BYTES);
        frame.extend_from_slice(
            &u32::try_from(MAX_CONTROL_FRAME_BYTES + 1)
                .unwrap()
                .to_be_bytes(),
        );
        assert!(matches!(
            decode_frame(&frame),
            Err(ControlError::TooLarge(_))
        ));
    }

    #[test]
    fn truncated_and_length_mismatched_frames_are_rejected() {
        assert_eq!(decode_frame(&[0, 0, 0]), Err(ControlError::Truncated));

        let frame = encode_frame(&roster_message("10.77.0.1", "10.77.0.2", &["10.77.0.1"]))
            .expect("encode");
        assert!(matches!(
            decode_frame(&frame[..frame.len() - 1]),
            Err(ControlError::LengthMismatch { .. })
        ));

        let mut trailing = frame.clone();
        trailing.push(0);
        assert!(matches!(
            decode_frame(&trailing),
            Err(ControlError::LengthMismatch { .. })
        ));
    }

    #[test]
    fn bad_json_and_unsupported_versions_are_rejected() {
        let body = b"{not json";
        let mut frame = Vec::new();
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(body);
        assert!(matches!(
            decode_frame(&frame),
            Err(ControlError::InvalidJson(_))
        ));

        let mut message = roster_message("10.77.0.1", "10.77.0.2", &["10.77.0.1"]);
        message.version = 2;
        let json = serde_json::to_vec(&message).unwrap();
        let mut frame = Vec::new();
        frame.extend_from_slice(&(json.len() as u32).to_be_bytes());
        frame.extend_from_slice(&json);
        assert_eq!(
            decode_frame(&frame),
            Err(ControlError::UnsupportedVersion(2))
        );
    }

    #[test]
    fn dedup_accepts_once_and_forgets_the_oldest() {
        let mut dedup = ControlDedup::new(2);
        let a = ip("10.77.0.1");
        assert!(dedup.record(a, "one"));
        assert!(!dedup.record(a, "one"));
        assert!(dedup.record(a, "two"));
        assert!(dedup.record(a, "three"));
        assert_eq!(dedup.len(), 2);
        // "one" was evicted, so its replay is accepted again.
        assert!(dedup.record(a, "one"));
        // Different senders do not collide.
        assert!(dedup.record(ip("10.77.0.2"), "one"));
    }

    #[test]
    fn dedup_accepts_the_same_counter_from_a_new_sender_instance() {
        let mut dedup = ControlDedup::new(8);
        let sender = ip("10.77.0.2");
        // Two engine instances of the same virtual IP both start their counter
        // at 1. The id embeds the instance, so this is not a replay (ticket 044).
        assert!(dedup.record(sender, "10.77.0.2/aaaa-1"));
        assert!(dedup.record(sender, "10.77.0.2/bbbb-1"));
        // The same instance and id is still rejected.
        assert!(!dedup.record(sender, "10.77.0.2/aaaa-1"));
    }

    #[test]
    fn clear_peer_forgets_only_that_peers_replay_records() {
        let mut dedup = ControlDedup::new(8);
        let a = ip("10.77.0.1");
        let b = ip("10.77.0.2");
        assert!(dedup.record(a, "a-1"));
        assert!(dedup.record(b, "b-1"));

        dedup.clear_peer(a);

        assert_eq!(dedup.len(), 1, "only the cleared peer's record is gone");
        // A new authenticated channel may resend an id the old channel used.
        assert!(dedup.record(a, "a-1"));
        // Other peers keep their replay history.
        assert!(!dedup.record(b, "b-1"));
    }

    #[test]
    fn smaller_virtual_ip_is_the_deterministic_creator() {
        assert!(is_deterministic_creator(ip("10.77.0.1"), ip("10.77.0.2")));
        assert!(!is_deterministic_creator(ip("10.77.0.2"), ip("10.77.0.1")));
        assert!(!is_deterministic_creator(ip("10.77.0.2"), ip("10.77.0.2")));
    }

    #[test]
    fn introducer_selection_prefers_a_peer_listed_by_the_target() {
        let target = ip("10.77.0.3");
        let connected = vec![ip("10.77.0.4"), ip("10.77.0.2"), target];
        let roster = vec![ip("10.77.0.4")];
        assert_eq!(
            select_introducer(target, &connected, Some(&roster)),
            Some(ip("10.77.0.4"))
        );
        // A known roster with no overlap cannot introduce.
        assert_eq!(
            select_introducer(target, &connected, Some(&[ip("10.77.0.9")])),
            None
        );
        // Without a roster, the lowest connected peer is used.
        assert_eq!(
            select_introducer(target, &connected, None),
            Some(ip("10.77.0.2"))
        );
        assert_eq!(select_introducer(target, &[target], None), None);
    }

    fn offer_with_roster(roster: &[VirtualIp], assigned: VirtualIp) -> ControlMessage {
        let creator = ip("10.77.0.1");
        let target = ip("10.77.0.3");
        let invite = crate::pairing::encode_invite_v2("raw-invite", creator, assigned, roster);
        ControlMessage::new(
            "m-offer",
            creator,
            target,
            ControlBody::PairOffer {
                session_id: "s-1".to_string(),
                invite,
                roster: roster.to_vec(),
                creator_id: String::new(),
                target_id: String::new(),
            },
        )
    }

    #[test]
    fn pair_offer_validation_does_not_require_a_symmetric_local_address_book() {
        let target = ip("10.77.0.3");
        let validated =
            validate_pair_offer(&offer(), ip("10.77.0.2"), target).expect("valid offer");
        assert_eq!(validated.creator, ip("10.77.0.1"));
        assert_eq!(validated.introducer, ip("10.77.0.2"));
        assert_eq!(validated.session_id, "s-1");
        assert_eq!(validated.invite, offer().body_invite());

        // The roster names the introducer `.2`, which this target does not yet
        // know locally; a target accepts and merges it (SPEC §9.6.2/§9.6.3).
        let roster = vec![ip("10.77.0.1"), ip("10.77.0.2"), target, ip("10.77.0.4")];
        assert!(
            validate_pair_offer(&offer_with_roster(&roster, target), ip("10.77.0.2"), target)
                .is_ok()
        );

        // Wrong recipient.
        assert_eq!(
            validate_pair_offer(&offer(), ip("10.77.0.2"), ip("10.77.0.9")),
            Err(ControlError::NotForUs)
        );
        // Direct delivery without an introducer.
        assert!(matches!(
            validate_pair_offer(&offer(), ip("10.77.0.1"), target),
            Err(ControlError::InvalidOffer(_))
        ));
    }

    #[test]
    fn pair_offer_carries_identity_and_old_offers_still_decode() {
        let creator = ip("10.77.0.1");
        let target = ip("10.77.0.3");
        let roster = vec![creator, ip("10.77.0.2"), target];
        let invite = crate::pairing::encode_invite_v2("raw-invite", creator, target, &roster);
        let identified = ControlMessage::new(
            "m-offer-id",
            creator,
            target,
            ControlBody::PairOffer {
                session_id: "s-id".to_string(),
                invite,
                roster,
                creator_id: "ab".repeat(32),
                target_id: "cd".repeat(32),
            },
        );
        let decoded = decode_frame(&encode_frame(&identified).expect("encode")).expect("decode");
        let ControlBody::PairOffer {
            creator_id,
            target_id,
            ..
        } = decoded.body
        else {
            panic!("expected a pair offer");
        };
        assert_eq!(creator_id, "ab".repeat(32));
        assert_eq!(target_id, "cd".repeat(32));
        // Validation surfaces the identity for the caller to verify.
        let validated =
            validate_pair_offer(&identified, ip("10.77.0.2"), target).expect("valid offer");
        assert_eq!(validated.creator_id, "ab".repeat(32));
        assert_eq!(validated.target_id, "cd".repeat(32));

        // An old offer without the identity fields still decodes as empty, so
        // an older peer's message is not a malformed frame (ticket 24).
        let old_json = r#"{
            "version": 1,
            "msg_id": "m-offer-old",
            "from": "10.77.0.1",
            "to": "10.77.0.3",
            "kind": "pair_offer",
            "session_id": "s-old",
            "invite": "raw-invite",
            "roster": ["10.77.0.1", "10.77.0.2", "10.77.0.3"]
        }"#;
        let old: ControlMessage = serde_json::from_str(old_json).expect("an old offer decodes");
        let ControlBody::PairOffer {
            creator_id,
            target_id,
            ..
        } = old.body
        else {
            panic!("expected a pair offer");
        };
        assert!(creator_id.is_empty(), "absent identity defaults to empty");
        assert!(target_id.is_empty(), "absent identity defaults to empty");
    }

    #[test]
    fn pair_offer_rejects_duplicate_out_of_subnet_or_oversized_rosters() {
        let creator = ip("10.77.0.1");
        let target = ip("10.77.0.3");
        let introducer = ip("10.77.0.2");

        // Duplicate member.
        let duplicate = vec![creator, introducer, target, introducer];
        assert!(matches!(
            validate_pair_offer(&offer_with_roster(&duplicate, target), introducer, target),
            Err(ControlError::InvalidOffer(_))
        ));

        // Member outside the creator's /24.
        let outside = vec![creator, introducer, target, ip("10.88.0.4")];
        assert!(matches!(
            validate_pair_offer(&offer_with_roster(&outside, target), introducer, target),
            Err(ControlError::InvalidOffer(_))
        ));

        // More peers than merge_peers accepts: self plus nine others.
        let mut oversized = vec![creator, introducer, target];
        for last in 4..=11 {
            oversized.push(ip(&format!("10.77.0.{last}")));
        }
        assert!(matches!(
            validate_pair_offer(&offer_with_roster(&oversized, target), introducer, target),
            Err(ControlError::InvalidOffer(_))
        ));
    }

    #[test]
    fn pair_offer_with_a_wrong_assigned_address_is_rejected() {
        let creator = ip("10.77.0.1");
        let target = ip("10.77.0.3");
        let roster = vec![creator, ip("10.77.0.2"), target];
        let wrong =
            crate::pairing::encode_invite_v2("raw-invite", creator, ip("10.77.0.4"), &roster);
        let message = ControlMessage::new(
            "m-offer",
            creator,
            target,
            ControlBody::PairOffer {
                session_id: "s-1".to_string(),
                invite: wrong,
                roster: roster.clone(),
                creator_id: String::new(),
                target_id: String::new(),
            },
        );
        assert!(matches!(
            validate_pair_offer(&message, ip("10.77.0.2"), target),
            Err(ControlError::InvalidOffer(_))
        ));
    }

    #[test]
    fn roster_is_not_forwardable() {
        assert!(!roster_message("10.77.0.1", "10.77.0.2", &["10.77.0.1"]).is_forwardable());
        assert!(offer().is_forwardable());
    }

    #[test]
    fn going_away_is_direct_and_carries_no_session_id() {
        for reason in [GoingAwayReason::Shutdown, GoingAwayReason::Disconnect] {
            let message = going_away(reason);
            assert_eq!(message.kind(), "going_away");
            assert!(
                !message.is_forwardable(),
                "an introducer must never relay a graceful leave"
            );
            assert!(message.session_id().is_none());
            let value = serde_json::to_value(&message).expect("json");
            assert_eq!(value["kind"], "going_away");
            assert_eq!(value["reason"], reason.as_str());
        }
    }

    #[test]
    fn going_away_without_reason_defaults_to_shutdown() {
        let json = r#"{
            "version": 1,
            "msg_id": "m-going-away-old",
            "from": "10.77.0.2",
            "to": "10.77.0.1",
            "kind": "going_away"
        }"#;
        let message: ControlMessage =
            serde_json::from_str(json).expect("a reason-less going_away decodes");
        assert_eq!(
            message.body,
            ControlBody::GoingAway {
                reason: GoingAwayReason::Shutdown
            }
        );
    }

    #[test]
    fn an_unknown_control_kind_is_rejected_as_malformed_not_panicking() {
        // This is what an older build does when it receives a newer variant
        // such as `GoingAway`: decode fails, the caller counts it as malformed
        // and drops the frame.
        let body = br#"{"version":1,"msg_id":"m","from":"10.77.0.2","to":"10.77.0.1","kind":"future_kind"}"#;
        let mut frame = Vec::new();
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(body);
        assert!(matches!(
            decode_frame(&frame),
            Err(ControlError::InvalidJson(_))
        ));
    }

    #[test]
    fn address_reservation_validation_accepts_a_consistent_message() {
        let message = reservation_message();
        let validated =
            validate_address_reservation(&message, ip("10.77.0.2")).expect("valid reservation");
        assert_eq!(validated.inviter, ip("10.77.0.1"));
        assert_eq!(validated.assigned, ip("10.77.0.3"));
        assert_eq!(validated.state, ReservationState::Offered);
        assert!(!validated.owner, "a received reservation is remote");
        assert_eq!(message.kind(), "address_reservation");
        assert!(message.session_id().is_none());
        assert!(message.is_forwardable(), "ttl=1 permits one hop");
    }

    #[test]
    fn address_reservation_nonce_keeps_the_array_wire_shape() {
        let message = reservation_message();
        let value = serde_json::to_value(&message).expect("serialize control message");
        let nonce = value.get("nonce").expect("flattened nonce field");
        assert!(
            nonce.is_array(),
            "the nonce wire shape must stay a byte array: {value}"
        );
        assert_eq!(
            nonce.as_array().expect("array").len(),
            crate::reservation::NONCE_LEN
        );
        let decoded: ControlMessage =
            serde_json::from_value(value).expect("deserialize control message");
        assert_eq!(decoded, message);
    }

    #[test]
    fn address_reservation_validation_rejects_wrong_recipient_and_owner() {
        assert_eq!(
            validate_address_reservation(&reservation_message(), ip("10.77.0.9")),
            Err(ControlError::NotForUs)
        );

        // A message that claims this node as inviter may not advance local
        // state; only the owner does that.
        let mut message = reservation_message();
        if let ControlBody::AddressReservation { inviter, .. } = &mut message.body {
            *inviter = ip("10.77.0.2");
        }
        assert!(matches!(
            validate_address_reservation(&message, ip("10.77.0.2")),
            Err(ControlError::InvalidMessage(_))
        ));
    }

    #[test]
    fn address_reservation_rejects_bad_addresses_roster_and_ttl() {
        let mut out_of_subnet = reservation_message();
        if let ControlBody::AddressReservation { assigned, .. } = &mut out_of_subnet.body {
            *assigned = ip("10.88.0.3");
        }
        assert!(validate_address_reservation(&out_of_subnet, ip("10.77.0.2")).is_err());

        let mut duplicate_roster = reservation_message();
        if let ControlBody::AddressReservation { roster, .. } = &mut duplicate_roster.body {
            *roster = vec![ip("10.77.0.1"), ip("10.77.0.1"), ip("10.77.0.3")];
        }
        assert!(validate_address_reservation(&duplicate_roster, ip("10.77.0.2")).is_err());

        let mut too_many_hops = reservation_message();
        if let ControlBody::AddressReservation { ttl, .. } = &mut too_many_hops.body {
            *ttl = MAX_TTL + 1;
        }
        assert!(validate_address_reservation(&too_many_hops, ip("10.77.0.2")).is_err());
    }

    impl ControlMessage {
        fn body_invite(&self) -> String {
            match &self.body {
                ControlBody::PairOffer { invite, .. } => invite.clone(),
                other => panic!("not an offer: {other:?}"),
            }
        }
    }
}
