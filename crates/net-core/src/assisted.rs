//! Assisted reconnect coordination (ticket 24, SPEC §18.14 second-phase
//! coordination).
//!
//! When A has no reusable control connection to C, this module decides how to
//! exchange pairing signaling through a common online member B (or D), without
//! copying a new invite and without ever relaying business data. It is
//! transport-free: it owns the decision logic only. The SDK-authenticated QUIC
//! control channel and the INVITE/REPLY certificate remain the only sources of
//! identity (ticket 15's [`MemberId`]); this module never re-implements NAT or
//! authentication.
//!
//! Reused seams:
//! - ticket 15 [`MemberId`]: identity is the SDK peer fingerprint.
//! - ticket 18 directory ([`PublicMember`]): id -> address lookup, so the
//!   coordinator is never the basis for who the target is.
//! - ticket 23 [`ConnectionPolicy`]: intent gating is the caller's decision
//!   point; this module only exposes which members are common/online.
//!
//! The coordinator relays pairing signaling only ([`is_pairing_signal`]);
//! a business (data-plane) packet never appears as a control body at all.

use crate::config::VirtualIp;
use crate::introduction::ControlBody;
use crate::member_identity::{MemberId, PublicMember};

/// Which side initiates the pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairRole {
    /// This side sends the offer and, after the answer, the commit.
    Creator,
    /// This side joins the INVITE and answers.
    Target,
}

/// Deterministic creator rule by stable identity (ticket 24).
///
/// The role is a pure function of the two identities, so it is independent of
/// IP order: whichever node evaluates it derives the same answer, and two
/// simultaneous requests converge on a single creator and therefore a single
/// connection.
pub fn pair_role(local: MemberId, remote: MemberId) -> PairRole {
    if local < remote {
        PairRole::Creator
    } else {
        PairRole::Target
    }
}

/// An online member with its authenticated identity.
///
/// `id` is the SDK-authenticated fingerprint of the member we actually hold a
/// control connection to; `address` is only its current virtual address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnlineMember {
    pub id: MemberId,
    pub address: VirtualIp,
}

impl OnlineMember {
    pub fn new(id: MemberId, address: VirtualIp) -> Self {
        Self { id, address }
    }
}

/// Verify a peer's SDK-authenticated certificate against the expected member.
///
/// Identity verification is bound to the certificate the SDK pins during the
/// authenticated QUIC handshake; the coordinator's word is never consulted.
/// Returns `false` for any digest the SDK itself would reject (for example the
/// all-zero sentinel), so an unauthenticated peer can never pass.
pub fn verify_peer_identity(expected: MemberId, certificate_sha256: [u8; 32]) -> bool {
    MemberId::from_remote_certificate_sha256(certificate_sha256)
        .map(|actual| actual == expected)
        .unwrap_or(false)
}

/// Resolve the target's address from the directory by identity.
///
/// The directory (ticket 18) is the authority for id -> address; a coordinator
/// never redefines it.
pub fn resolve_target_address(directory: &[PublicMember], target: MemberId) -> Option<VirtualIp> {
    directory
        .iter()
        .find(|entry| entry.id == target.hex())
        .map(|entry| entry.address)
}

/// Ordered coordinator candidates (address-level, deterministic).
///
/// Prefers connected peers the target itself lists (its roster), each group
/// sorted by address so the order is stable. The order is the fallback order:
/// when B drops out, the next candidate is tried.
pub fn coordinator_candidates(
    target: VirtualIp,
    connected: &[VirtualIp],
    target_roster: Option<&[VirtualIp]>,
) -> Vec<VirtualIp> {
    let mut candidates: Vec<VirtualIp> = connected
        .iter()
        .copied()
        .filter(|peer| *peer != target)
        .collect();
    candidates.sort_by_key(|peer| peer.get());
    match target_roster {
        Some(roster) => candidates
            .into_iter()
            .filter(|candidate| roster.contains(candidate))
            .collect(),
        None => candidates,
    }
}

/// Common online members (identity-aware), ordered deterministically by
/// identity for the B -> D fallback.
///
/// A member is "common" when this node holds an authenticated connection to it
/// and the target's roster also lists it (so it can reach the target). Without
/// a roster every online member except the target is a candidate; the one that
/// cannot reach the target will reject the offer.
pub fn common_online_coordinators(
    target_address: VirtualIp,
    online: &[OnlineMember],
    target_roster: Option<&[VirtualIp]>,
) -> Vec<OnlineMember> {
    let mut candidates: Vec<OnlineMember> = match target_roster {
        Some(roster) => online
            .iter()
            .copied()
            .filter(|member| member.address != target_address && roster.contains(&member.address))
            .collect(),
        None => online
            .iter()
            .copied()
            .filter(|member| member.address != target_address)
            .collect(),
    };
    candidates.sort_by_key(|member| member.id);
    candidates
}

/// A coordinated path to the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistedPath {
    /// Route pairing signaling through the ordered common online members.
    Coordinated {
        /// The target's directory address (identity-resolved, not the
        /// coordinator's claim).
        target_address: VirtualIp,
        /// Ordered fallback list of common online members.
        coordinators: Vec<OnlineMember>,
    },
}

/// Reachability of a target, distinguishing the outcomes the ticket demands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reachability {
    /// A coordinated path exists.
    Reachable(AssistedPath),
    /// The target identity is unknown to this node: nothing to connect to.
    Unreachable,
    /// The target is known but every common online member was exhausted and no
    /// direct path could be established.
    NoDirectPath,
    /// No common online member: a manual invite/reply exchange is required.
    /// Success is not guaranteed.
    ManualExchange,
}

/// Classify how (or whether) this node can reach `target`.
pub fn classify(
    target: MemberId,
    directory: &[PublicMember],
    online: &[OnlineMember],
    target_roster: Option<&[VirtualIp]>,
) -> Reachability {
    let Some(target_address) = resolve_target_address(directory, target) else {
        return Reachability::Unreachable;
    };
    let coordinators = common_online_coordinators(target_address, online, target_roster);
    if coordinators.is_empty() {
        return Reachability::ManualExchange;
    }
    Reachability::Reachable(AssistedPath::Coordinated {
        target_address,
        coordinators,
    })
}

/// Whether a control body is assisted-reconnect pairing signaling.
///
/// A coordinator forwards only these; a business (data-plane) packet never
/// appears as a control body at all. Roster, reservation and graceful-leave
/// messages are direct (or ttl-bounded) and must not be relayed for a pairing.
pub fn is_pairing_signal(body: &ControlBody) -> bool {
    matches!(
        body,
        ControlBody::PairOffer { .. }
            | ControlBody::PairAnswer { .. }
            | ControlBody::PairCommit { .. }
            | ControlBody::PairReject { .. }
    )
}

/// The fallback progression over a set of coordinator candidates.
///
/// Models "B 中途退出可改试 D" (`advance`) and "拒绝或取消后停止" (`stop`),
/// both of which stop the signaling flow without forwarding any business data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatorQueue {
    coordinators: Vec<OnlineMember>,
    next: usize,
    stopped: bool,
}

impl CoordinatorQueue {
    /// Build a queue over an ordered, non-empty candidate list.
    pub fn new(coordinators: Vec<OnlineMember>) -> Self {
        Self {
            coordinators,
            next: 0,
            stopped: false,
        }
    }

    /// The coordinator currently being tried, if the flow is still live.
    pub fn current(&self) -> Option<OnlineMember> {
        if self.stopped {
            return None;
        }
        self.coordinators.get(self.next).copied()
    }

    /// Mark the current coordinator as failed and move to the next candidate.
    ///
    /// Returns the next candidate, or `None` once every candidate has been
    /// tried or the flow was stopped.
    pub fn advance(&mut self) -> Option<OnlineMember> {
        if self.stopped {
            return None;
        }
        if self.next < self.coordinators.len() {
            self.next += 1;
        }
        self.current()
    }

    /// Whether every candidate has been tried and none succeeded.
    pub fn exhausted(&self) -> bool {
        !self.stopped && self.next > 0 && self.next >= self.coordinators.len()
    }

    /// Whether the remote rejected or the local user cancelled.
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Stop the flow: no further coordinator is tried, nothing is forwarded.
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    /// The terminal reachability once the queue has ended, if any.
    pub fn outcome(&self) -> Option<Reachability> {
        if self.exhausted() {
            Some(Reachability::NoDirectPath)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint(byte: u8) -> MemberId {
        MemberId::from_remote_certificate_sha256([byte; 32]).expect("non-zero fingerprint")
    }

    #[test]
    fn pair_role_is_identity_ordered_not_ip_ordered() {
        // .9 is a larger address, yet a smaller identity still creates.
        let smaller = fingerprint(0x01);
        let larger = fingerprint(0x02);
        assert_eq!(pair_role(smaller, larger), PairRole::Creator);
        assert_eq!(pair_role(larger, smaller), PairRole::Target);
        // Same identity (self) is never a creator.
        assert_eq!(pair_role(smaller, smaller), PairRole::Target);
    }

    #[test]
    fn verify_peer_identity_is_certificate_bound() {
        let member = fingerprint(0x0a);
        assert!(verify_peer_identity(member, [0x0a; 32]));
        assert!(!verify_peer_identity(member, [0x0b; 32]));
        assert!(!verify_peer_identity(member, [0; 32]));
    }

    #[test]
    fn an_empty_candidate_list_is_not_exhausted() {
        // An empty list means "no common member" (manual exchange), which the
        // caller decides before building a queue; the queue itself never
        // reports that as "tried and failed".
        let queue = CoordinatorQueue::new(Vec::new());
        assert!(!queue.exhausted());
        assert_eq!(queue.current(), None);
        assert_eq!(queue.outcome(), None);
    }
}
