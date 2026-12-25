mod support;

use std::fs;

use net_core::config::VirtualIp;
use net_core::member_identity::{MemberId, MemberStore, RegisterOutcome};
use net_core::network_identity::NetworkStore;

fn ip(text: &str) -> VirtualIp {
    text.parse().expect("valid test virtual ip")
}

/// A deterministic member identity: the SDK-authenticated peer fingerprint is
/// the device identity, not the address or display name.
fn fingerprint(byte: u8) -> MemberId {
    MemberId::from_remote_certificate_sha256([byte; 32]).expect("non-zero fingerprint")
}

#[test]
fn same_name_devices_register_as_distinct_members() {
    let dir = support::unique_dir("member-same-name").unwrap();
    let network = NetworkStore::new(&dir).create().unwrap();
    let store = MemberStore::new(&dir);
    let first = store
        .register(
            network.id(),
            fingerprint(0x0a),
            ip("10.77.0.2"),
            Some("游戏电脑"),
            None,
        )
        .unwrap();
    let second = store
        .register(
            network.id(),
            fingerprint(0x0b),
            ip("10.77.0.3"),
            Some("游戏电脑"),
            Some(fingerprint(0x0a)),
        )
        .unwrap();
    assert!(matches!(first, RegisterOutcome::Registered(_)));
    assert!(matches!(second, RegisterOutcome::Registered(_)));
    let members = store.list(network.id()).unwrap();
    assert_eq!(members.len(), 2);
    assert_ne!(members[0].id(), members[1].id());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn same_device_in_two_networks_is_isolated_by_network_id() {
    let dir = support::unique_dir("member-isolation").unwrap();
    let networks = NetworkStore::new(&dir);
    let first_net = networks.create().unwrap();
    let second_net = networks.create().unwrap();
    networks.rename(first_net.id(), "周末", "电脑甲").unwrap();
    networks.rename(second_net.id(), "周末", "电脑乙").unwrap();

    let store = MemberStore::new(&dir);
    let device = fingerprint(0x0c);
    store
        .register(first_net.id(), device, ip("10.77.0.2"), None, None)
        .unwrap();
    store
        .register(second_net.id(), device, ip("10.77.0.2"), None, None)
        .unwrap();

    let in_first = store.list(first_net.id()).unwrap();
    let in_second = store.list(second_net.id()).unwrap();
    assert_eq!(in_first.len(), 1);
    assert_eq!(in_second.len(), 1);
    assert_eq!(in_first[0].id(), in_second[0].id());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restarted_device_is_reidentified_without_rebuilding() {
    let dir = support::unique_dir("member-reidentify").unwrap();
    let network = NetworkStore::new(&dir).create().unwrap();
    let store = MemberStore::new(&dir);
    let device = fingerprint(0x0d);
    let first = store
        .register(network.id(), device, ip("10.77.0.2"), Some("原备注"), None)
        .unwrap();
    let original = match first {
        RegisterOutcome::Registered(member) => member,
        other => panic!("expected registration, got {other:?}"),
    };

    // Restart + re-authenticate: the same fingerprint is recognised without a
    // rebuild, even when the local note differs.
    let again = store
        .register(network.id(), device, ip("10.77.0.2"), Some("新备注"), None)
        .unwrap();
    match again {
        RegisterOutcome::Known(member) => assert_eq!(member, original),
        other => panic!("expected known member, got {other:?}"),
    }
    assert_eq!(store.resolve(network.id(), device).unwrap(), Some(original));
    assert_eq!(store.list(network.id()).unwrap().len(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rename_and_reload_keep_member_identity() {
    let dir = support::unique_dir("member-rename").unwrap();
    fs::write(dir.join("config.toml"), b"\xff").unwrap();
    fs::write(dir.join("reservations.toml"), b"\xfe").unwrap();
    let network = NetworkStore::new(&dir).create().unwrap();
    let store = MemberStore::new(&dir);
    let device = fingerprint(0x0e);
    let RegisterOutcome::Registered(member) = store
        .register(network.id(), device, ip("10.77.0.2"), None, None)
        .unwrap()
    else {
        panic!("expected registration");
    };
    let renamed = store
        .set_note(network.id(), device, Some("仅本机可见"))
        .unwrap();
    assert_eq!(renamed.id(), member.id());
    assert_ne!(renamed.note(), member.note());
    drop(store);

    let reopened = MemberStore::new(&dir);
    let members = reopened.list(network.id()).unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].id(), member.id());
    assert_eq!(members[0].note(), Some("仅本机可见"));
    assert_eq!(fs::read(dir.join("config.toml")).unwrap(), b"\xff");
    assert_eq!(fs::read(dir.join("reservations.toml")).unwrap(), b"\xfe");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn copied_config_identity_conflict_is_blocked_and_guides_recovery() {
    let dir = support::unique_dir("member-conflict").unwrap();
    let network = NetworkStore::new(&dir).create().unwrap();
    let store = MemberStore::new(&dir);
    let original = fingerprint(0x0f);
    let copied = fingerprint(0x10);
    let RegisterOutcome::Registered(existing) = store
        .register(network.id(), original, ip("10.77.0.2"), None, None)
        .unwrap()
    else {
        panic!("expected registration");
    };

    // A device with a copied config presents a different certificate but the
    // same address: the claim is refused and the known member is not replaced.
    match store
        .register(network.id(), copied, ip("10.77.0.2"), None, Some(original))
        .unwrap()
    {
        RegisterOutcome::Conflict { claimed, existing } => {
            assert_eq!(claimed, copied);
            assert_eq!(existing.id(), original.hex());
        }
        other => panic!("expected conflict, got {other:?}"),
    }
    assert_eq!(store.list(network.id()).unwrap(), vec![existing.clone()]);
    assert_eq!(
        store.resolve(network.id(), original).unwrap(),
        Some(existing.clone())
    );
    assert_eq!(store.resolve(network.id(), copied).unwrap(), None);

    // Recovery path: the copied device registers under a different address.
    let recovered = store
        .register(network.id(), copied, ip("10.77.0.3"), None, Some(original))
        .unwrap();
    assert!(matches!(recovered, RegisterOutcome::Registered(_)));
    assert_eq!(store.list(network.id()).unwrap().len(), 2);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn local_note_is_never_exported_or_logged() {
    let dir = support::unique_dir("member-note").unwrap();
    let network = NetworkStore::new(&dir).create().unwrap();
    let store = MemberStore::new(&dir);
    let RegisterOutcome::Registered(member) = store
        .register(
            network.id(),
            fingerprint(0x11),
            ip("10.77.0.2"),
            Some("私有备注"),
            None,
        )
        .unwrap()
    else {
        panic!("expected registration");
    };

    let exported = serde_json::to_string(&member.to_public()).unwrap();
    assert!(!exported.contains("私有备注"));
    assert!(!exported.to_ascii_lowercase().contains("note"));

    let debug = format!("{member:?}");
    assert!(!debug.contains("私有备注"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn member_id_binds_to_sdk_authenticated_certificate() {
    use p2p_sdk::ice_signaling::{IceCandidate, IceCandidateType, IceDescription, IceRole};
    use p2p_sdk::manual_ice_v2::invite_with_certificate;
    use p2p_sdk::peer_pin::PeerCertificatePin;

    // The INVITE carries the device's TLS certificate; the SDK pins that
    // certificate during the authenticated handshake. The member identity is
    // its SHA-256, computed independently here via the SDK's own pin type.
    let certificate = b"ticket-15-test-certificate-bytes";
    let description = IceDescription {
        role: IceRole::Controlling,
        ufrag: "Abcd1234".into(),
        password: "abcdefghijklmnopqrstuv012345".into(),
        candidates: vec![IceCandidate {
            address: "127.0.0.1:1234".parse().unwrap(),
            kind: IceCandidateType::Host,
            priority: 1,
        }],
    };
    let (_, invite) = invite_with_certificate(100, 600, certificate, &description).unwrap();

    let identity = MemberId::from_invite(&invite, 101).unwrap();
    let expected = PeerCertificatePin::from_certificate_der(certificate)
        .unwrap()
        .fingerprint();
    assert_eq!(
        identity.hex(),
        "f205365af62a1cd2438dbc169884c0f19f110c162a33b18860bcdb82d770702f"
    );
    assert_eq!(identity.hex(), net_core::sys::hex_lower(&expected));
    assert!(MemberId::from_invite(&invite, 100_000).is_err());
}
