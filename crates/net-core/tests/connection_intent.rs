//! Connection intent (ticket 23): 断开 / 彻底断开 / 禁止连接.
//!
//! These tests exercise the public policy seam: the three intents are distinct,
//! game data and direct control are controlled separately, resume honours both
//! sides' wishes, and a ban persists across restarts and cannot be bypassed by
//! introduction.

mod support;

use net_core::connection_intent::{
    ConnectionIntent, ConnectionPolicy, Initiator, IntentStore, Side,
};
use net_core::member_identity::MemberId;
use net_core::network_identity::NetworkStore;

/// A deterministic member identity (ticket 15's `MemberId`).
fn fingerprint(byte: u8) -> MemberId {
    MemberId::from_remote_certificate_sha256([byte; 32]).expect("non-zero fingerprint")
}

#[test]
fn three_intents_are_distinct_and_serialize_snake_case() {
    assert_eq!(ConnectionIntent::Disconnected.as_str(), "disconnected");
    assert_eq!(ConnectionIntent::Detached.as_str(), "detached");
    assert_eq!(ConnectionIntent::Banned.as_str(), "banned");

    use serde_json::json;
    assert_eq!(
        serde_json::to_value(ConnectionIntent::Disconnected).unwrap(),
        json!("disconnected")
    );
    assert_eq!(
        serde_json::to_value(ConnectionIntent::Detached).unwrap(),
        json!("detached")
    );
    assert_eq!(
        serde_json::to_value(ConnectionIntent::Banned).unwrap(),
        json!("banned")
    );
}

#[test]
fn ban_persists_across_restart_and_is_isolated_per_network() {
    let dir = support::unique_dir("intent-ban").unwrap();
    let networks = NetworkStore::new(&dir);
    let first_net = networks.create().unwrap();
    let second_net = networks.create().unwrap();
    let member = fingerprint(0x21);

    let store = IntentStore::new(&dir);
    assert!(store.ban(first_net.id(), &member).unwrap());
    assert!(!store.ban(first_net.id(), &member).unwrap());
    assert!(store.is_banned(first_net.id(), &member).unwrap());
    assert!(!store.is_banned(second_net.id(), &member).unwrap());
    assert!(store.ban(second_net.id(), &member).unwrap());
    drop(store);

    // Reopen like a restart: both bans survive, keyed by network id.
    let reopened = IntentStore::new(&dir);
    assert!(reopened.is_banned(first_net.id(), &member).unwrap());
    assert!(reopened.is_banned(second_net.id(), &member).unwrap());
    assert_eq!(
        reopened.list_banned(first_net.id()).unwrap(),
        vec![member.hex()]
    );

    // The ban is lifted explicitly, and lifting twice is a no-op.
    assert!(reopened.lift(first_net.id(), &member).unwrap());
    assert!(!reopened.is_banned(first_net.id(), &member).unwrap());
    assert!(!reopened.lift(first_net.id(), &member).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ban_is_keyed_by_member_id_not_address() {
    let dir = support::unique_dir("intent-ban-id").unwrap();
    let network = NetworkStore::new(&dir).create().unwrap();
    let store = IntentStore::new(&dir);
    let banned = fingerprint(0x22);
    let other = fingerprint(0x23);

    store.ban(network.id(), &banned).unwrap();
    assert!(store.is_banned(network.id(), &banned).unwrap());
    assert!(!store.is_banned(network.id(), &other).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn invalid_network_id_is_rejected_by_the_store() {
    let dir = support::unique_dir("intent-bad-net").unwrap();
    let store = IntentStore::new(&dir);
    assert!(store.ban("not-hex", &fingerprint(0x24)).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn disconnected_stops_data_but_keeps_control() {
    let mut policy = ConnectionPolicy::in_memory();
    let member = fingerprint(0x25);
    policy
        .set_intent(&member, ConnectionIntent::Disconnected)
        .unwrap();

    assert!(!policy.data_allowed(&member));
    assert!(policy.control_allowed(&member));
    assert!(!policy.automatic_connect_allowed(&member));
    assert!(!policy.banned(&member));
}

#[test]
fn detached_stops_data_and_direct_control() {
    let mut policy = ConnectionPolicy::in_memory();
    let member = fingerprint(0x26);
    policy
        .set_intent(&member, ConnectionIntent::Detached)
        .unwrap();

    assert!(!policy.data_allowed(&member));
    assert!(!policy.control_allowed(&member));
    assert!(!policy.automatic_connect_allowed(&member));
    assert!(!policy.banned(&member));
}

#[test]
fn ban_stops_everything_and_survives_via_the_store() {
    let dir = support::unique_dir("intent-ban-policy").unwrap();
    let network = NetworkStore::new(&dir).create().unwrap();
    let member = fingerprint(0x27);
    let mut policy =
        ConnectionPolicy::persistent(IntentStore::new(&dir), network.id().to_string()).unwrap();
    policy
        .set_intent(&member, ConnectionIntent::Banned)
        .unwrap();

    assert!(!policy.data_allowed(&member));
    assert!(!policy.control_allowed(&member));
    assert!(!policy.automatic_connect_allowed(&member));
    assert!(policy.banned(&member));

    // A fresh policy (restart) still refuses the member.
    let reopened =
        ConnectionPolicy::persistent(IntentStore::new(&dir), network.id().to_string()).unwrap();
    assert!(reopened.banned(&member));
    assert!(!reopened.data_allowed(&member));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn both_sides_paused_requires_both_sides_consent() {
    let mut policy = ConnectionPolicy::in_memory();
    let member = fingerprint(0x28);
    policy
        .set_intent(&member, ConnectionIntent::Disconnected)
        .unwrap();
    policy.observe_remote(&member, true, false);

    assert!(!policy.data_allowed(&member));
    // Whichever side initiates, the other side must also consent.
    assert_eq!(
        policy.remaining_consent(&member, Initiator::Local),
        Some(Side::Remote)
    );
    assert_eq!(
        policy.remaining_consent(&member, Initiator::Remote),
        Some(Side::Local)
    );
}

#[test]
fn disconnector_can_self_resume_but_the_other_side_needs_consent() {
    let mut policy = ConnectionPolicy::in_memory();
    let member = fingerprint(0x29);
    policy
        .set_intent(&member, ConnectionIntent::Disconnected)
        .unwrap();

    // The disconnecting party may resume on its own.
    assert_eq!(policy.remaining_consent(&member, Initiator::Local), None);
    // A resume request from the other side needs the pausing side's consent.
    assert_eq!(
        policy.remaining_consent(&member, Initiator::Remote),
        Some(Side::Local)
    );

    policy.clear(&member);
    assert!(policy.data_allowed(&member));
    assert!(policy.control_allowed(&member));
    assert!(policy.automatic_connect_allowed(&member));
}

#[test]
fn remote_pause_needs_remote_consent_when_local_initiates() {
    let mut policy = ConnectionPolicy::in_memory();
    let member = fingerprint(0x2a);
    policy.observe_remote(&member, true, false);

    assert!(!policy.data_allowed(&member));
    assert_eq!(
        policy.remaining_consent(&member, Initiator::Local),
        Some(Side::Remote)
    );
    assert_eq!(policy.remaining_consent(&member, Initiator::Remote), None);

    policy.observe_remote(&member, false, false);
    assert!(policy.data_allowed(&member));
}

#[test]
fn clear_consent_does_not_lift_a_ban_and_unban_is_explicit() {
    let dir = support::unique_dir("intent-unban").unwrap();
    let network = NetworkStore::new(&dir).create().unwrap();
    let member = fingerprint(0x2b);
    let mut policy =
        ConnectionPolicy::persistent(IntentStore::new(&dir), network.id().to_string()).unwrap();
    policy
        .set_intent(&member, ConnectionIntent::Banned)
        .unwrap();

    // Resuming data is not the same action as lifting a ban.
    policy.clear(&member);
    assert!(policy.banned(&member));
    assert!(!policy.data_allowed(&member));

    policy.lift_ban(&member).unwrap();
    assert!(!policy.banned(&member));
    assert!(policy.data_allowed(&member));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn introduction_cannot_bypass_any_intent() {
    let mut policy = ConnectionPolicy::in_memory();
    let disconnected = fingerprint(0x2c);
    let detached = fingerprint(0x2d);
    let banned = fingerprint(0x2e);

    policy
        .set_intent(&disconnected, ConnectionIntent::Disconnected)
        .unwrap();
    policy
        .set_intent(&detached, ConnectionIntent::Detached)
        .unwrap();
    policy
        .set_intent(&banned, ConnectionIntent::Banned)
        .unwrap();

    for member in [disconnected, detached, banned] {
        assert!(
            !policy.automatic_connect_allowed(&member),
            "automatic introduction must not reconnect {member:?}"
        );
    }
}
