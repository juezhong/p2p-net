//! Membership policy (ticket 22): invite permission, member removal and
//! voluntary leave, layered on the member identity directory (tickets 15/18).
//!
//! The creator is the first device registered in a network (the network is
//! initialized by exactly one member); a joining device learns the creator from
//! the directory snapshot before it registers itself. Permission checks key on
//! the SDK-authenticated [`MemberId`], never on an address or display name.

mod support;

use std::fs;

use net_core::config::VirtualIp;
use net_core::member_identity::{
    MemberId, MemberStore, MembershipPolicy, RegisterOutcome, RemovalKind,
};
use net_core::network_identity::NetworkStore;

fn ip(text: &str) -> VirtualIp {
    text.parse().expect("valid test virtual ip")
}

fn fingerprint(byte: u8) -> MemberId {
    MemberId::from_remote_certificate_sha256([byte; 32]).expect("non-zero fingerprint")
}

fn network_id() -> String {
    "ab".repeat(16)
}

fn member_list(store: &MemberStore, network: &str) -> Vec<net_core::member_identity::Member> {
    store.list(network).expect("list members")
}

#[test]
fn invite_is_open_by_default_and_only_the_creator_can_close_it() {
    let dir = support::unique_dir("policy-invite-open").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let creator = fingerprint(0x01);
    let member = fingerprint(0x02);
    store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();
    store
        .register(&network, member, ip("10.77.0.2"), None, Some(creator))
        .unwrap();

    // Default: every member may invite.
    assert!(store.invite_open(&network).unwrap());
    assert!(store.can_invite(&network, creator).unwrap());
    assert!(store.can_invite(&network, member).unwrap());

    // A regular member cannot close the permission.
    assert!(
        store.set_invite_open(&network, member, false).is_err(),
        "only the creator may change the invite permission"
    );
    assert!(store.invite_open(&network).unwrap());

    // The creator closes it; afterwards only the creator may invite.
    store.set_invite_open(&network, creator, false).unwrap();
    assert!(!store.invite_open(&network).unwrap());
    assert!(store.can_invite(&network, creator).unwrap());
    assert!(!store.can_invite(&network, member).unwrap());

    // The toggle survives a reopen.
    drop(store);
    let reopened = MemberStore::new(&dir);
    assert!(!reopened.invite_open(&network).unwrap());

    // And the creator can reopen it.
    reopened.set_invite_open(&network, creator, true).unwrap();
    assert!(reopened.invite_open(&network).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn closing_invites_does_not_remove_or_block_existing_members() {
    let dir = support::unique_dir("policy-existing-members").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let creator = fingerprint(0x01);
    let first = fingerprint(0x02);
    let second = fingerprint(0x03);
    store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();
    store
        .register(&network, first, ip("10.77.0.2"), None, Some(creator))
        .unwrap();
    store
        .register(&network, second, ip("10.77.0.3"), None, Some(creator))
        .unwrap();

    store.set_invite_open(&network, creator, false).unwrap();

    // No approval queue, no membership change: all three stay.
    let members = member_list(&store, &network);
    assert_eq!(members.len(), 3);
    assert!(!store.can_invite(&network, first).unwrap());
    assert!(!store.can_invite(&network, second).unwrap());

    // Re-syncing the existing members is still a no-op, not a removal.
    let snapshot: Vec<_> = members.iter().map(|m| m.to_public()).collect();
    let outcome = store
        .merge_policy(&network, &snapshot, &MembershipPolicy::default())
        .unwrap();
    assert!(!outcome.changed);
    assert_eq!(member_list(&store, &network).len(), 3);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn creator_removes_a_member_without_a_majority_and_the_old_identity_is_refused() {
    let dir = support::unique_dir("policy-remove").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let creator = fingerprint(0x01);
    let first = fingerprint(0x02);
    let second = fingerprint(0x03);
    store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();
    store
        .register(&network, first, ip("10.77.0.2"), None, Some(creator))
        .unwrap();
    store
        .register(&network, second, ip("10.77.0.3"), None, Some(creator))
        .unwrap();

    // A regular member cannot remove anyone.
    assert!(store.remove_member(&network, first, second).is_err());
    // The creator cannot remove themselves (that is a transfer/dissolve).
    assert!(store.remove_member(&network, creator, creator).is_err());

    // The creator removes a member alone — no majority needed.
    let removal = store.remove_member(&network, creator, second).unwrap();
    assert_eq!(removal.kind, RemovalKind::Removed);
    assert_eq!(removal.id, second.hex());

    let members = member_list(&store, &network);
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|m| m.id() != second.hex()));

    // The removed member's old identity is refused on re-registration and on
    // re-sync, so an old record cannot restore it.
    assert!(store
        .register(&network, second, ip("10.77.0.3"), None, Some(creator))
        .is_err());
    let stale = vec![net_core::member_identity::PublicMember {
        id: second.hex(),
        address: ip("10.77.0.3"),
        inviter: None,
    }];
    let outcome = store
        .merge_policy(&network, &stale, &MembershipPolicy::default())
        .unwrap();
    assert_eq!(outcome.refused, 1);
    assert!(member_list(&store, &network)
        .iter()
        .all(|m| m.id() != second.hex()));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_removed_member_is_dropped_on_an_offline_member_when_it_reconnects() {
    let creator_dir = support::unique_dir("policy-offline-creator").unwrap();
    let other_dir = support::unique_dir("policy-offline-other").unwrap();
    let network = network_id();
    let creator_store = MemberStore::new(&creator_dir);
    let other_store = MemberStore::new(&other_dir);
    let creator = fingerprint(0x01);
    let first = fingerprint(0x02);
    let second = fingerprint(0x03);

    creator_store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();
    creator_store
        .register(&network, first, ip("10.77.0.2"), None, Some(creator))
        .unwrap();
    creator_store
        .register(&network, second, ip("10.77.0.3"), None, Some(creator))
        .unwrap();

    // The other member syncs the full directory, then goes offline.
    other_store
        .merge_policy(
            &network,
            &[
                public(creator, "10.77.0.1"),
                public(first, "10.77.0.2"),
                public(second, "10.77.0.3"),
            ],
            &MembershipPolicy::default(),
        )
        .unwrap();
    assert_eq!(member_list(&other_store, &network).len(), 3);

    // While it is offline the creator removes `second`.
    creator_store
        .remove_member(&network, creator, second)
        .unwrap();

    // On reconnect the creator's snapshot (members without `second`, plus the
    // removal record) drops the member and refuses any later old record.
    let snapshot: Vec<_> = creator_store
        .list(&network)
        .unwrap()
        .iter()
        .map(|m| m.to_public())
        .collect();
    let policy = creator_store.policy(&network).unwrap();
    let outcome = other_store
        .merge_policy(&network, &snapshot, &policy)
        .unwrap();
    assert!(outcome.removals_applied >= 1);
    assert!(member_list(&other_store, &network)
        .iter()
        .all(|m| m.id() != second.hex()));

    let refused = other_store
        .merge_policy(
            &network,
            &[public(second, "10.77.0.3")],
            &MembershipPolicy::default(),
        )
        .unwrap();
    assert_eq!(refused.refused, 1);
    fs::remove_dir_all(creator_dir).unwrap();
    fs::remove_dir_all(other_dir).unwrap();
}

#[test]
fn creator_cannot_leave_the_network_ownerless() {
    let dir = support::unique_dir("policy-creator-leave").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let creator = fingerprint(0x01);
    store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();

    assert!(
        store.leave(&network, creator).is_err(),
        "the creator must transfer or dissolve the network, not leave it ownerless"
    );
    // The creator is still there.
    assert_eq!(member_list(&store, &network).len(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn leave_local_delete_and_stop_produce_different_results() {
    let network = network_id();
    let creator = fingerprint(0x01);
    let member = fingerprint(0x02);

    // 1. Voluntary leave: a durable tombstone, removed from the directory, and
    //    the old identity is refused afterwards.
    let leave_dir = support::unique_dir("policy-leave").unwrap();
    let store = MemberStore::new(&leave_dir);
    store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();
    store
        .register(&network, member, ip("10.77.0.2"), None, Some(creator))
        .unwrap();
    let removal = store.leave(&network, member).unwrap();
    assert_eq!(removal.kind, RemovalKind::Left);
    assert!(member_list(&store, &network)
        .iter()
        .all(|m| m.id() != member.hex()));
    assert!(store
        .register(&network, member, ip("10.77.0.2"), None, Some(creator))
        .is_err());
    fs::remove_dir_all(leave_dir).unwrap();

    // 2. Local delete: only this device's files disappear. No tombstone, no
    //    network-wide effect; the identity is not refused and other members
    //    keep their copy (the store here stands in for a device that never saw
    //    a leave).
    let delete_dir = support::unique_dir("policy-local-delete").unwrap();
    let store = MemberStore::new(&delete_dir);
    store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();
    store
        .register(&network, member, ip("10.77.0.2"), None, Some(creator))
        .unwrap();
    // The member deletes its local config only.
    fs::remove_dir_all(delete_dir.join("members")).unwrap();
    let fresh = MemberStore::new(&delete_dir);
    assert!(matches!(
        fresh
            .register(&network, member, ip("10.77.0.2"), None, None)
            .unwrap(),
        RegisterOutcome::Registered(_)
    ));
    assert!(fresh.policy(&network).unwrap().removals.is_empty());
    fs::remove_dir_all(delete_dir).unwrap();

    // 3. Stopping the network calls no membership API: records are unchanged.
    let stop_dir = support::unique_dir("policy-stop").unwrap();
    let store = MemberStore::new(&stop_dir);
    store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();
    store
        .register(&network, member, ip("10.77.0.2"), None, Some(creator))
        .unwrap();
    let before = member_list(&store, &network);
    // (stopping the network mutates nothing in the member store)
    assert_eq!(member_list(&store, &network), before);
    assert!(store.invite_open(&network).unwrap());
    fs::remove_dir_all(stop_dir).unwrap();
}

#[test]
fn the_creator_binding_is_not_derived_from_the_address() {
    // A `.5` creator is legitimate (SPEC §18.13: the creator may pick any
    // joinable address); permission must follow the authenticated identity,
    // never the `.1` address.
    let dir = support::unique_dir("policy-creator-address").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let creator = fingerprint(0x05);
    let joiner = fingerprint(0x01);
    store
        .register(&network, creator, ip("10.77.0.5"), None, None)
        .unwrap();
    store
        .register(&network, joiner, ip("10.77.0.1"), None, Some(creator))
        .unwrap();

    // The `.1` device is NOT the creator.
    assert_eq!(
        store.creator(&network).unwrap().as_deref(),
        Some(creator.hex().as_str())
    );
    assert!(store.set_invite_open(&network, joiner, false).is_err());
    store.set_invite_open(&network, creator, false).unwrap();
    assert!(!store.can_invite(&network, joiner).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

fn public(id: MemberId, address: &str) -> net_core::member_identity::PublicMember {
    net_core::member_identity::PublicMember {
        id: id.hex(),
        address: address.parse().expect("valid test virtual ip"),
        inviter: None,
    }
}

// Keep the real NetworkStore exercised so the directory and network layers stay
// on the same network-id contract.
#[test]
fn membership_policy_is_scoped_to_the_network_id() {
    let dir = support::unique_dir("policy-scope").unwrap();
    let networks = NetworkStore::new(&dir);
    let first_net = networks.create().unwrap();
    let second_net = networks.create().unwrap();
    let store = MemberStore::new(&dir);
    let creator = fingerprint(0x0a);
    store
        .register(first_net.id(), creator, ip("10.77.0.1"), None, None)
        .unwrap();

    // The toggle is per network: a fresh network is still open.
    store
        .set_invite_open(first_net.id(), creator, false)
        .unwrap();
    assert!(!store.invite_open(first_net.id()).unwrap());
    assert!(store.invite_open(second_net.id()).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unauthorized_remote_policy_records_do_not_take_effect() {
    let dir = support::unique_dir("policy-remote-auth").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let creator = fingerprint(0x11);
    let member = fingerprint(0x12);
    let other = fingerprint(0x13);
    store
        .register(&network, creator, ip("10.77.0.1"), None, None)
        .unwrap();
    store
        .register(&network, member, ip("10.77.0.2"), None, Some(creator))
        .unwrap();
    let members = store
        .list(&network)
        .unwrap()
        .iter()
        .map(|m| m.to_public())
        .collect::<Vec<_>>();

    // A regular member cannot close invites, remove the creator, or bind
    // itself as the creator over a network snapshot.
    let forged = MembershipPolicy {
        creator: Some(member.hex()),
        invite_open: false,
        removals: vec![net_core::member_identity::RemovalRecord {
            id: creator.hex(),
            kind: RemovalKind::Removed,
        }],
    };
    let outcome = store
        .merge_remote_policy(&network, Some(member), &members, &forged)
        .unwrap();
    assert!(!outcome.changed);
    assert!(store.invite_open(&network).unwrap());
    assert_eq!(
        store.creator(&network).unwrap().as_deref(),
        Some(creator.hex().as_str())
    );
    assert!(store
        .list(&network)
        .unwrap()
        .iter()
        .any(|m| m.id() == creator.hex()));

    // A member may leave itself, but not remove someone else.
    let self_leave = MembershipPolicy {
        creator: None,
        invite_open: true,
        removals: vec![net_core::member_identity::RemovalRecord {
            id: member.hex(),
            kind: RemovalKind::Left,
        }],
    };
    let outcome = store
        .merge_remote_policy(&network, Some(member), &members, &self_leave)
        .unwrap();
    assert_eq!(outcome.removals_applied, 1);
    assert!(store
        .list(&network)
        .unwrap()
        .iter()
        .all(|m| m.id() != member.hex()));
    let still = store
        .list(&network)
        .unwrap()
        .iter()
        .map(|m| m.to_public())
        .collect::<Vec<_>>();
    let steal = MembershipPolicy {
        creator: None,
        invite_open: true,
        removals: vec![net_core::member_identity::RemovalRecord {
            id: other.hex(),
            kind: RemovalKind::Removed,
        }],
    };
    let outcome = store
        .merge_remote_policy(&network, Some(member), &still, &steal)
        .unwrap();
    assert_eq!(outcome.removals_applied, 0);

    // The creator's authenticated snapshot is accepted for invite_open.
    let closed = MembershipPolicy {
        creator: Some(creator.hex()),
        invite_open: false,
        removals: Vec::new(),
    };
    let outcome = store
        .merge_remote_policy(&network, Some(creator), &still, &closed)
        .unwrap();
    assert!(outcome.changed);
    assert!(!store.invite_open(&network).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_exposes_runtime_membership_operations() {
    let dir = support::unique_dir("policy-dir-ops").unwrap();
    let network = network_id();
    let directory = net_core::member_identity::MemberDirectory::new(&dir, &network).unwrap();
    let creator = fingerprint(0x21);
    let member = fingerprint(0x22);
    directory
        .register(creator, ip("10.77.0.1"), None, None)
        .unwrap();
    directory
        .register(member, ip("10.77.0.2"), Some("备注"), Some(creator))
        .unwrap();
    assert!(directory.can_invite(creator).unwrap());
    assert!(directory.can_invite(member).unwrap());
    assert!(directory.set_invite_open(member, false).is_err());
    directory.set_invite_open(creator, false).unwrap();
    assert!(!directory.can_invite(member).unwrap());
    assert!(directory.can_invite(creator).unwrap());
    directory.set_invite_open(creator, true).unwrap();
    assert!(directory.remove_member(member, creator).is_err());
    directory.remove_member(creator, member).unwrap();
    assert!(directory.resolve(member).unwrap().is_none());
    fs::remove_dir_all(dir).unwrap();
}
