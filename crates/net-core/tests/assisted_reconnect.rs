//! Assisted reconnect coordination (ticket 24): A has no reusable control
//! connection to C, so it exchanges pairing signaling through a common online
//! member B (or D), without copying a new invite and without ever relaying
//! business data.
//!
//! These tests exercise the transport-free coordination brain in-process,
//! playing the A/B/C/D roles as pure state. They verify the decisions, not a
//! real NAT punch-through: the SDK-authenticated handshake itself remains the
//! transport seam (SPEC §9.6, §18.14).
//!
//! Identity is ticket 15's `MemberId` (the SDK peer fingerprint), the common
//! member search uses ticket 18's directory, and the intent gate is ticket 23's
//! `ConnectionPolicy`. The coordinator is never a basis for identity.

use net_core::assisted::{
    classify, common_online_coordinators, coordinator_candidates, is_pairing_signal, pair_role,
    resolve_target_address, verify_peer_identity, AssistedPath, CoordinatorQueue, OnlineMember,
    PairRole, Reachability,
};
use net_core::config::VirtualIp;
use net_core::connection_intent::{ConnectionIntent, ConnectionPolicy};
use net_core::introduction::{ControlBody, ControlMessage};
use net_core::member_identity::{MemberId, PublicMember};

fn ip(text: &str) -> VirtualIp {
    text.parse().expect("valid test virtual ip")
}

/// A deterministic member identity, exactly like the member_identity tests: the
/// SDK-authenticated fingerprint, never an address or name.
fn fingerprint(byte: u8) -> MemberId {
    MemberId::from_remote_certificate_sha256([byte; 32]).expect("non-zero fingerprint")
}

fn public(id: MemberId, address: &str) -> PublicMember {
    PublicMember {
        id: id.hex(),
        address: ip(address),
        inviter: None,
    }
}

fn online(id: MemberId, address: &str) -> OnlineMember {
    OnlineMember::new(id, ip(address))
}

/// The A/B/C/D cast used across the tests. Addresses are assigned in a mixed
/// order on purpose so no test can pass by accident of IP ordering.
struct Cast {
    a: MemberId,
    b: MemberId,
    c: MemberId,
    d: MemberId,
    directory: Vec<PublicMember>,
}

impl Cast {
    fn new() -> Self {
        // A's address is *larger* than C's so "any IP order" is exercised:
        // the smaller-IP node (C) is not the one that must initiate here.
        Self {
            a: fingerprint(0x0a),
            b: fingerprint(0x0b),
            c: fingerprint(0x0c),
            d: fingerprint(0x0d),
            directory: vec![
                public(fingerprint(0x0a), "10.77.0.4"),
                public(fingerprint(0x0b), "10.77.0.2"),
                public(fingerprint(0x0c), "10.77.0.3"),
                public(fingerprint(0x0d), "10.77.0.5"),
            ],
        }
    }
}

#[test]
fn any_ip_order_can_initiate_and_both_sides_derive_complementary_roles() {
    let cast = Cast::new();
    // A's IP (10.77.0.4) is larger than C's (10.77.0.3), yet the identity-based
    // rule still yields one creator and one target; the IP order never decides.
    let a_role = pair_role(cast.a, cast.c);
    let c_role = pair_role(cast.c, cast.a);
    assert_ne!(a_role, c_role, "exactly one side must create");
    assert!(
        matches!(a_role, PairRole::Creator | PairRole::Target)
            && matches!(c_role, PairRole::Creator | PairRole::Target)
    );
    // Reversing the "caller" does not reverse the result: the role is a
    // function of the two identities, so simultaneous requests converge.
    assert_eq!(pair_role(cast.c, cast.a), c_role);
    assert_eq!(pair_role(cast.a, cast.c), a_role);
}

#[test]
fn simultaneous_requests_build_exactly_one_connection() {
    let cast = Cast::new();
    // Both A and C click "connect" at the same time. The deterministic creator
    // rule by identity (not IP) makes exactly one of them the creator, so only
    // one PairOffer/PairAnswer/Commit flow runs.
    let a_creator = pair_role(cast.a, cast.c) == PairRole::Creator;
    let c_creator = pair_role(cast.c, cast.a) == PairRole::Creator;
    assert_ne!(a_creator, c_creator);
    let creators = [a_creator, c_creator].iter().filter(|is| **is).count();
    assert_eq!(creators, 1, "exactly one deterministic creator");
}

#[test]
fn target_identity_is_resolved_from_the_directory_not_the_coordinator() {
    let cast = Cast::new();
    // The coordinator's address is irrelevant to who the target is.
    let resolved = resolve_target_address(&cast.directory, cast.c);
    assert_eq!(resolved, Some(ip("10.77.0.3")));

    // A coordinator may be at a different address; it never redefines C.
    let coordinator = online(cast.b, "10.77.0.2");
    assert_ne!(coordinator.address, resolved.unwrap());
    assert_eq!(coordinator.id, cast.b);
}

#[test]
fn identity_verification_accepts_only_the_sdk_certificate_of_the_target() {
    let cast = Cast::new();
    // The coordinator's word is not the identity: only the SDK-authenticated
    // certificate SHA-256 that equals C's fingerprint is accepted.
    assert!(verify_peer_identity(cast.c, [0x0c; 32]));
    assert!(!verify_peer_identity(cast.c, [0x0b; 32]), "wrong device");
    // The all-zero sentinel the SDK rejects can never pass as any member.
    assert!(!verify_peer_identity(cast.c, [0u8; 32]));
}

#[test]
fn coordinator_candidates_prefer_a_common_member_and_are_ordered_for_fallback() {
    let target = ip("10.77.0.3");
    // Connected peers, deliberately unsorted.
    let connected = vec![ip("10.77.0.5"), ip("10.77.0.2"), ip("10.77.0.3")];
    // C's roster names D (.5) and B (.2) as members it can be reached through.
    let roster = vec![ip("10.77.0.5"), ip("10.77.0.2")];
    let candidates = coordinator_candidates(target, &connected, Some(&roster));
    // Ordered, roster-listed first, then the target itself is excluded.
    assert_eq!(candidates, vec![ip("10.77.0.2"), ip("10.77.0.5")]);

    // Without a roster, every connected peer is a candidate in address order.
    let candidates = coordinator_candidates(target, &connected, None);
    assert_eq!(candidates, vec![ip("10.77.0.2"), ip("10.77.0.5")]);
}

#[test]
fn common_online_coordinators_are_identity_aware_and_sorted_by_identity() {
    let cast = Cast::new();
    let target_address = ip("10.77.0.3");
    // A is online with B and D; C's roster lists both as reachable.
    let online = vec![online(cast.d, "10.77.0.5"), online(cast.b, "10.77.0.2")];
    let roster = vec![ip("10.77.0.5"), ip("10.77.0.2")];
    let coordinators = common_online_coordinators(target_address, &online, Some(&roster));
    // Both are common (online to A and listed by C); order is by identity.
    assert_eq!(coordinators.len(), 2);
    let ids: Vec<String> = coordinators.iter().map(|c| c.id.hex()).collect();
    assert_eq!(ids, vec![cast.b.hex(), cast.d.hex()], "sorted by identity");
    assert!(coordinators.iter().all(|c| roster.contains(&c.address)));
}

#[test]
fn coordinator_queue_advances_to_d_after_b_drops_and_then_exhausts() {
    let cast = Cast::new();
    let mut queue = CoordinatorQueue::new(vec![
        online(cast.b, "10.77.0.2"),
        online(cast.d, "10.77.0.5"),
    ]);
    assert_eq!(queue.current().map(|c| c.id), Some(cast.b));
    // B drops out mid-coordination: the next candidate D is tried.
    assert_eq!(queue.advance().map(|c| c.id), Some(cast.d));
    assert_eq!(queue.current().map(|c| c.id), Some(cast.d));
    // D also fails: no candidate remains.
    assert_eq!(queue.advance(), None);
    assert!(queue.exhausted());
}

#[test]
fn rejection_or_cancel_stops_the_queue_and_never_forwards_more() {
    let cast = Cast::new();
    let mut queue = CoordinatorQueue::new(vec![
        online(cast.b, "10.77.0.2"),
        online(cast.d, "10.77.0.5"),
    ]);
    // The remote rejects, or the local user cancels: terminal.
    queue.stop();
    assert!(queue.stopped());
    assert_eq!(queue.current(), None, "no further coordinator is tried");
    assert_eq!(queue.advance(), None, "a stopped queue cannot fall back");
    assert!(!queue.exhausted(), "stopped is not the same as exhausted");
}

#[test]
fn classification_distinguishes_unreachable_from_manual_exchange() {
    let cast = Cast::new();
    // C is a known member but A has no common online member: manual exchange.
    let manual = classify(cast.c, &cast.directory, &[], None);
    assert_eq!(manual, Reachability::ManualExchange);

    // An identity A does not know at all is unreachable, not "no direct path".
    let stranger = fingerprint(0x77);
    let unknown = classify(stranger, &cast.directory, &[], None);
    assert_eq!(unknown, Reachability::Unreachable);
}

#[test]
fn classification_finds_a_coordinated_path_when_a_common_member_is_online() {
    let cast = Cast::new();
    let online = vec![online(cast.b, "10.77.0.2"), online(cast.d, "10.77.0.5")];
    // C's roster lists B (so B can reach C).
    let roster = vec![ip("10.77.0.2")];
    match classify(cast.c, &cast.directory, &online, Some(&roster)) {
        Reachability::Reachable(AssistedPath::Coordinated {
            target_address,
            coordinators,
        }) => {
            assert_eq!(target_address, ip("10.77.0.3"));
            assert_eq!(coordinators.len(), 1);
            assert_eq!(coordinators[0].id, cast.b);
        }
        other => panic!("expected a coordinated path, got {other:?}"),
    }
}

#[test]
fn no_direct_path_is_reported_after_coordinators_are_exhausted() {
    // The coordinator queue exhausted after B and D both failed is the
    // "no direct path" terminal, distinct from "unknown member" (Unreachable)
    // and "no common member" (ManualExchange).
    let cast = Cast::new();
    let mut queue = CoordinatorQueue::new(vec![
        online(cast.b, "10.77.0.2"),
        online(cast.d, "10.77.0.5"),
    ]);
    assert!(!queue.exhausted());
    assert_eq!(queue.outcome(), None);

    queue.advance(); // B dropped
    queue.advance(); // D dropped too

    assert_eq!(queue.current(), None);
    assert!(queue.exhausted());
    assert_eq!(
        queue.outcome(),
        Some(Reachability::NoDirectPath),
        "exhausting every common member is a no-direct-path, not unknown or manual"
    );
}

#[test]
fn only_pairing_signaling_is_relayed_never_business_data() {
    // A coordinator relays pairing signaling only. Roster, graceful-leave and
    // address reservations are direct (or ttl-bounded), and business packets
    // never appear as control bodies at all — they stay on the DATAGRAM plane.
    let a = ip("10.77.0.1");
    let b = ip("10.77.0.2");
    let offer = ControlMessage::new(
        "m",
        a,
        b,
        ControlBody::PairOffer {
            session_id: "s".to_string(),
            invite: "invite".to_string(),
            roster: vec![a, b],
            creator_id: String::new(),
            target_id: String::new(),
        },
    );
    assert!(is_pairing_signal(&offer.body));

    let roster = ControlMessage::new(
        "m",
        a,
        b,
        ControlBody::Roster {
            members: vec![a, b],
            epoch: 1,
            names: Default::default(),
            directory: Vec::new(),
            creator: None,
            invite_open: true,
            removals: Vec::new(),
        },
    );
    assert!(!is_pairing_signal(&roster.body));
}

#[test]
fn intent_gate_blocks_coordinated_reconnect_but_never_a_manual_one() {
    let cast = Cast::new();
    let mut policy = ConnectionPolicy::in_memory();
    // Disconnected (断开) pauses game data: automatic coordination must stop,
    // but the member is still reachable through a manual exchange.
    policy
        .set_intent(&cast.c, ConnectionIntent::Disconnected)
        .unwrap();
    assert!(!policy.automatic_connect_allowed(&cast.c));
    assert!(policy.control_allowed(&cast.c));

    // The coordination plan must consult this gate before routing signaling.
    let online = vec![online(cast.b, "10.77.0.2")];
    let roster = vec![ip("10.77.0.2")];
    let path = classify(cast.c, &cast.directory, &online, Some(&roster));
    assert!(matches!(path, Reachability::Reachable(_)));
    // The gate is the caller's decision point (ticket 23): a disconnected
    // target is still classified as reachable, but the actor must not auto-route.
    assert!(!policy.automatic_connect_allowed(&cast.c));
}
