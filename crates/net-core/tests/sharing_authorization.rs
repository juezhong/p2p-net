//! Sharing authorization (ticket 42): visibility travels along the invite
//! chain, never as an automatic network-wide directory sync.
//!
//! Ticket 22 controls who may *invite* new members; this ticket controls who
//! may *share a member's visibility* once it joined. The rule is: only the
//! member that invited a device may make that device visible to another
//! member, and that sharing is an explicit grant — before the grant, a member
//! is not automatically visible to its inviter's other invitees.

mod support;

use std::fs;

use net_core::config::VirtualIp;
use net_core::member_identity::{MemberId, MemberStore, PublicMember, ShareGrant};

fn ip(text: &str) -> VirtualIp {
    text.parse().expect("valid test virtual ip")
}

fn fingerprint(byte: u8) -> MemberId {
    MemberId::from_remote_certificate_sha256([byte; 32]).expect("non-zero fingerprint")
}

fn network_id() -> String {
    "ab".repeat(16)
}

fn public(id: MemberId, address: &str, inviter: Option<MemberId>) -> PublicMember {
    PublicMember {
        id: id.hex(),
        address: ip(address),
        inviter: inviter.map(|inviter| inviter.hex()),
    }
}

/// A invites C and D; C later invites E. Builds the invite chain on one store:
/// A is the creator (no inviter), C/D are A's invitees, E is C's invitee.
fn chain(store: &MemberStore, network: &str) -> (MemberId, MemberId, MemberId, MemberId) {
    let a = fingerprint(0x0a);
    let c = fingerprint(0x0c);
    let d = fingerprint(0x0d);
    let e = fingerprint(0x0e);
    store
        .register(network, a, ip("10.77.0.1"), None, None)
        .unwrap();
    store
        .register(network, c, ip("10.77.0.2"), None, Some(a))
        .unwrap();
    store
        .register(network, d, ip("10.77.0.3"), None, Some(a))
        .unwrap();
    store
        .register(network, e, ip("10.77.0.4"), None, Some(c))
        .unwrap();
    (a, c, d, e)
}

#[test]
fn the_creator_has_no_inviter_and_a_joiner_records_its_inviter() {
    let dir = support::unique_dir("share-inviter").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, _, e) = chain(&store, &network);

    let members = store.list(&network).unwrap();
    let by_id = |id: &MemberId| members.iter().find(|m| m.id() == id.hex()).unwrap();
    assert_eq!(by_id(&a).inviter(), None, "the creator has no inviter");
    assert_eq!(
        by_id(&c).inviter(),
        Some(a.hex().as_str()),
        "C records A as its inviter"
    );
    assert_eq!(
        by_id(&e).inviter(),
        Some(c.hex().as_str()),
        "E records C as its inviter"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_the_inviter_may_share_a_member() {
    let dir = support::unique_dir("share-only-inviter").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, d, e) = chain(&store, &network);

    // A invited C and D, so A may share them; A did not invite E.
    assert!(store.can_share(&network, a, c).unwrap());
    assert!(store.can_share(&network, a, d).unwrap());
    assert!(!store.can_share(&network, a, e).unwrap());

    // C invited E, so C may share E, but C did not invite D.
    assert!(store.can_share(&network, c, e).unwrap());
    assert!(!store.can_share(&network, c, d).unwrap());

    // The creator is its own visibility controller: A shares itself.
    assert!(store.can_share(&network, a, a).unwrap());
    // A regular member cannot share itself (its inviter owns its visibility).
    assert!(!store.can_share(&network, c, c).unwrap());

    // The explicit share operation enforces the same rule.
    let grant = store.share(&network, a, d, c).unwrap();
    assert_eq!(
        grant,
        ShareGrant {
            subject: d.hex(),
            target: c.hex(),
        }
    );
    assert!(
        store.share(&network, c, d, e).is_err(),
        "C cannot share D (C did not invite D)"
    );
    assert!(
        store.share(&network, a, e, d).is_err(),
        "A cannot share E (A did not invite E)"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_member_is_not_visible_until_its_inviter_explicitly_shares_it() {
    let dir = support::unique_dir("share-not-auto-visible").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, d, _e) = chain(&store, &network);

    // Before A shares anything, A's view for C contains A, C and C's own
    // invitees — but NOT D, even though A invited D too.
    let visible_to_c = store.visible_to(&network, a, c).unwrap();
    let ids: Vec<String> = visible_to_c.iter().map(|m| m.id.clone()).collect();
    assert!(ids.contains(&a.hex()));
    assert!(ids.contains(&c.hex()));
    assert!(
        !ids.contains(&d.hex()),
        "D must not be automatically visible to C"
    );

    // The explicit share is what makes D visible to C.
    store.share(&network, a, d, c).unwrap();
    let visible_to_c = store.visible_to(&network, a, c).unwrap();
    assert!(
        visible_to_c.iter().any(|m| m.id == d.hex()),
        "D is visible to C only after A shares it"
    );

    // The grant does not leak to D: C is still invisible to D until A shares
    // C with D too.
    let visible_to_d = store.visible_to(&network, a, d).unwrap();
    assert!(
        !visible_to_d.iter().any(|m| m.id == c.hex()),
        "sharing D with C must not make C visible to D"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_grandchild_does_not_see_its_inviters_creator_automatically() {
    let dir = support::unique_dir("share-grandchild").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, _d, e) = chain(&store, &network);

    // C's view for E: E, C (self) and E's own invitees — but not A, because C
    // cannot share A (only A may share itself).
    let visible_to_e = store.visible_to(&network, c, e).unwrap();
    let ids: Vec<String> = visible_to_e.iter().map(|m| m.id.clone()).collect();
    assert!(ids.contains(&c.hex()));
    assert!(ids.contains(&e.hex()));
    assert!(
        !ids.contains(&a.hex()),
        "the creator is not automatically visible to a grandchild"
    );

    // C cannot make A visible either — that right belongs to A alone.
    assert!(
        store.share(&network, c, a, e).is_err(),
        "C cannot share the creator (C did not invite A)"
    );
    // Only the creator can share itself down the chain.
    store.share(&network, a, a, e).unwrap();
    let visible_to_e = store.visible_to(&network, c, e).unwrap();
    assert!(
        visible_to_e.iter().any(|m| m.id == a.hex()),
        "the creator's self-share makes A visible to E"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_share_grant_survives_reopen_and_removed_members_drop_their_grants() {
    let dir = support::unique_dir("share-persist").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, d, _e) = chain(&store, &network);
    store.share(&network, a, d, c).unwrap();
    drop(store);

    let reopened = MemberStore::new(&dir);
    let visible_to_c = reopened.visible_to(&network, a, c).unwrap();
    assert!(
        visible_to_c.iter().any(|m| m.id == d.hex()),
        "the grant survives a reopen"
    );

    // Removing D also removes its grants: D no longer leaks into C's view.
    reopened.remove_member(&network, a, d).unwrap();
    let visible_to_c = reopened.visible_to(&network, a, c).unwrap();
    assert!(
        !visible_to_c.iter().any(|m| m.id == d.hex()),
        "a removed member's grants are dropped"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_merged_entry_carries_its_inviter_so_the_chain_propagates() {
    let dir = support::unique_dir("share-merge-inviter").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, d, _e) = chain(&store, &network);

    // A shares D with C: C's store learns D through a snapshot whose entry
    // carries the inviter A, so C can never later share D itself.
    let snapshot = vec![public(d, "10.77.0.3", Some(a))];
    store.merge_public(&network, &snapshot).unwrap();

    let members = store.list(&network).unwrap();
    let d_member = members.iter().find(|m| m.id() == d.hex()).unwrap();
    assert_eq!(
        d_member.inviter(),
        Some(a.hex().as_str()),
        "the merged entry keeps the inviter from the snapshot"
    );
    assert!(
        !store.can_share(&network, c, d).unwrap(),
        "learning about D never grants C the right to share it"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_inviter_less_entry_that_is_not_the_creator_cannot_share_itself() {
    let dir = support::unique_dir("share-creator-only").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, _d, _e) = chain(&store, &network);
    let stranger = fingerprint(0x58);

    // A partial or legacy snapshot can carry an entry whose invite edge is
    // unknown (`inviter: None`). Only the real creator may control itself.
    store
        .merge_public(&network, &[public(stranger, "10.77.0.5", None)])
        .unwrap();
    assert!(
        !store.can_share(&network, stranger, stranger).unwrap(),
        "an inviter-less non-creator must not own its visibility"
    );
    assert!(
        store.share(&network, stranger, stranger, c).is_err(),
        "an inviter-less non-creator cannot share itself"
    );
    // The network creator still controls itself.
    assert!(store.can_share(&network, a, a).unwrap());
    store.share(&network, a, a, c).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn share_refuses_unknown_members_self_targets_and_sharing_with_itself() {
    let dir = support::unique_dir("share-validation").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, d, _e) = chain(&store, &network);
    let outsider = fingerprint(0x99);

    assert!(
        store.share(&network, outsider, d, c).is_err(),
        "an unknown actor cannot share"
    );
    assert!(
        store.share(&network, a, outsider, c).is_err(),
        "an unknown subject cannot be shared"
    );
    assert!(
        store.share(&network, a, d, outsider).is_err(),
        "an unknown target cannot receive a share"
    );
    assert!(
        store.share(&network, a, d, d).is_err(),
        "a member cannot be shared with itself"
    );
    assert!(
        store.share(&network, a, d, a).is_err(),
        "sharing is to another member, never to the actor itself"
    );

    // Repeating a share is idempotent and persists no duplicate grant (a
    // duplicate would make the reopened directory fail validation).
    let first = store.share(&network, a, d, c).unwrap();
    let again = store.share(&network, a, d, c).unwrap();
    assert_eq!(first, again);
    drop(store);
    let reopened = MemberStore::new(&dir);
    assert!(reopened
        .visible_to(&network, a, c)
        .unwrap()
        .iter()
        .any(|m| m.id == d.hex()));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn register_requires_the_invite_edge_and_refuses_invalid_inviters() {
    let dir = support::unique_dir("share-register-edge").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, _d, _e) = chain(&store, &network);
    let joiner = fingerprint(0x77);

    assert!(
        store
            .register(&network, joiner, ip("10.77.0.5"), None, None)
            .is_err(),
        "a joiner after the creator must name its inviter"
    );
    assert!(
        store
            .register(&network, joiner, ip("10.77.0.5"), None, Some(joiner))
            .is_err(),
        "a member cannot invite itself"
    );

    // On a fresh network the first member is the creator and has no inviter.
    let fresh = "cd".repeat(16);
    assert!(
        store
            .register(&fresh, a, ip("10.77.0.1"), None, Some(c))
            .is_err(),
        "the creator cannot claim an inviter"
    );
    assert!(matches!(
        store.register(&fresh, a, ip("10.77.0.1"), None, None),
        Ok(net_core::member_identity::RegisterOutcome::Registered(_))
    ));
    // No failed attempt left a member behind.
    assert_eq!(store.list(&fresh).unwrap().len(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_the_inviter_can_share_a_grandchild_and_merges_never_leak_it() {
    let dir = support::unique_dir("share-grandchild-edge").unwrap();
    let network = network_id();
    let store = MemberStore::new(&dir);
    let (a, c, d, e) = chain(&store, &network);

    // C invited E: before C shares E, the creator A does not see E in C's view.
    let to_a = store.visible_to(&network, c, a).unwrap();
    assert!(
        !to_a.iter().any(|m| m.id == e.hex()),
        "E must not be visible to A before C shares it"
    );
    assert!(
        store.share(&network, a, e, d).is_err(),
        "A did not invite E and cannot share it"
    );

    // C's explicit share makes E visible to A.
    store.share(&network, c, e, a).unwrap();
    let to_a = store.visible_to(&network, c, a).unwrap();
    assert!(
        to_a.iter().any(|m| m.id == e.hex()),
        "E is visible to A only after C's explicit share"
    );

    // Sharing E with A does not make E visible to D.
    let to_d = store.visible_to(&network, c, d).unwrap();
    assert!(
        !to_d.iter().any(|m| m.id == e.hex()),
        "sharing E with A must not leak E to D"
    );

    // A second member's store that merely learned D from a snapshot cannot
    // forward D to its own invitee E: merging never creates a share grant.
    let c_dir = support::unique_dir("share-c-store").unwrap();
    let c_store = MemberStore::new(&c_dir);
    c_store
        .register(&network, a, ip("10.77.0.1"), None, None)
        .unwrap();
    c_store
        .register(&network, c, ip("10.77.0.2"), None, Some(a))
        .unwrap();
    c_store
        .register(&network, e, ip("10.77.0.4"), None, Some(c))
        .unwrap();
    c_store
        .merge_public(&network, &[public(d, "10.77.0.3", Some(a))])
        .unwrap();
    assert!(!c_store.can_share(&network, c, d).unwrap());
    let c_to_e = c_store.visible_to(&network, c, e).unwrap();
    let c_to_e_ids: Vec<String> = c_to_e.iter().map(|m| m.id.clone()).collect();
    assert!(c_to_e_ids.contains(&c.hex()));
    assert!(c_to_e_ids.contains(&e.hex()));
    assert!(
        !c_to_e_ids.contains(&d.hex()),
        "learning D from a snapshot must not let C forward D to E"
    );
    fs::remove_dir_all(c_dir).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_old_directory_file_without_inviter_or_share_fields_still_loads() {
    let dir = support::unique_dir("share-legacy-file").unwrap();
    let network = network_id();
    let a = fingerprint(0x0a);
    let c = fingerprint(0x0c);
    fs::create_dir_all(dir.join("members")).unwrap();
    let raw = format!(
        r#"{{"version":1,"network_id":"{network}","members":[{{"id":"{}","address":"10.77.0.1"}},{{"id":"{}","address":"10.77.0.2"}}],"creator":"{}","invite_open":true}}"#,
        a.hex(),
        c.hex(),
        a.hex()
    );
    fs::write(dir.join("members").join(format!("{network}.json")), raw).unwrap();

    let store = MemberStore::new(&dir);
    let members = store.list(&network).unwrap();
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|m| m.inviter().is_none()));
    // The creator still controls itself; an inviter-less member without the
    // invite edge is not silently granted sharing rights.
    assert!(store.can_share(&network, a, a).unwrap());
    assert!(!store.can_share(&network, c, c).unwrap());
    assert!(!store.can_share(&network, a, c).unwrap());
    assert!(store.visible_to(&network, a, c).unwrap().len() <= 2);
    fs::remove_dir_all(dir).unwrap();
}
