//! Loopback integration test for ticket 005.
//!
//! Uses the real `p2p-sdk` on `127.0.0.1:0` with an empty STUN list: manual
//! pairing, comparison-code confirmation, authenticated transport and two
//! managed `QuicDatagramLink`s exchanging DATAGRAMs in both directions.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use net_core::config::VirtualIp;
use net_core::error::{NetError, PairingError};
use net_core::introduction::{ControlBody, ControlMessage, ControlTransport};
use net_core::link::{LinkState, PacketLink};
use net_core::pairing::{decode_envelope, encode_pairing_text, Pairing};
use net_core::sdk_link::{transport_tuning, QuicDatagramLink};
use p2p_sdk::transport_session::ConnectedTransportPeer;

fn ip(addr: &str) -> VirtualIp {
    addr.parse().expect("valid test virtual IP")
}

#[tokio::test]
async fn manual_invites_survive_hours_of_human_waiting() {
    let bind = "127.0.0.1:0".parse().unwrap();
    let owner = ip("10.77.0.1");
    let friend = ip("10.77.0.2");
    for with_roster in [true, false] {
        let (mut creator, invite) = if with_roster {
            Pairing::create_with_roster_with(friend, owner, vec![owner, friend], &[bind], &[]).await
        } else {
            Pairing::create_with(friend, owner, &[bind], &[]).await
        }
        .unwrap();
        let morning = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let envelope = decode_envelope(&invite).unwrap();
        let (joiner, reply) =
            p2p_sdk::begin_joiner(&envelope.sdk, &[bind], &[], morning + 6 * 3600)
                .await
                .expect("a friend can answer in the afternoon");
        p2p_sdk::manual_ice_v2::inspect_invite_with_certificate(&envelope.sdk, u64::MAX - 1)
            .expect("manual invites have no finite deadline");
        creator
            .submit_reply(&encode_pairing_text(&reply, friend))
            .unwrap();
        assert!(creator.comparison_code() == Some(joiner.comparison_code().as_str()));
    }
}

#[tokio::test]
async fn expired_legacy_invite_is_not_upgraded_on_paste() {
    let bind = "127.0.0.1:0".parse().unwrap();
    let owner = ip("10.77.0.1");
    let friend = ip("10.77.0.2");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (_pending, sdk) = p2p_sdk::begin_creator(&[bind], &[], now - 3600, 1200)
        .await
        .unwrap();
    let invite = encode_pairing_text(&sdk, owner);
    assert!(matches!(
        Pairing::join_with(&invite, owner, friend, &[bind], &[]).await,
        Err(NetError::Pairing(PairingError::InvalidText(_)))
    ));
}

#[tokio::test]
async fn loopback_pairing_establishes_bidirectional_datagrams() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let bind: SocketAddr = "127.0.0.1:0".parse().expect("loopback bind");
        let creator_ip = ip("10.77.0.1");
        let joiner_ip = ip("10.77.0.2");

        // Manual pairing: INVITE -> REPLY -> explicit confirmation.
        let (mut creator, invite) = Pairing::create_with(joiner_ip, creator_ip, &[bind], &[])
            .await
            .expect("creator generates INVITE");
        let (mut joiner, reply) = Pairing::join_with(&invite, creator_ip, joiner_ip, &[bind], &[])
            .await
            .expect("joiner accepts INVITE and generates REPLY");
        creator.submit_reply(&reply).expect("creator accepts REPLY");

        let creator_code = creator
            .comparison_code()
            .expect("creator comparison code")
            .to_owned();
        let joiner_code = joiner
            .comparison_code()
            .expect("joiner comparison code")
            .to_owned();
        assert_eq!(creator_code, joiner_code, "comparison codes must match");
        creator.confirm().expect("creator confirms comparison code");
        joiner.confirm().expect("joiner confirms comparison code");

        // Both sides connect at the same time, exactly like the SDK recipe.
        let tuning = transport_tuning();
        let (creator_peer, joiner_peer) =
            tokio::join!(creator.connect(tuning.clone()), joiner.connect(tuning),);
        let creator_peer = creator_peer.expect("creator authenticated transport");
        let joiner_peer = joiner_peer.expect("joiner authenticated transport");

        // Managed links wait for the first authenticated generation.
        let link_tuning = transport_tuning();
        let (creator_link, joiner_link) = tokio::join!(
            QuicDatagramLink::new(&creator_peer, &link_tuning),
            QuicDatagramLink::new(&joiner_peer, &link_tuning),
        );
        let mut creator_link = creator_link.expect("creator managed link");
        let mut joiner_link = joiner_link.expect("joiner managed link");

        assert!(
            creator_link.max_packet_size() >= 576,
            "creator max packet size {} below 576",
            creator_link.max_packet_size()
        );
        assert!(
            joiner_link.max_packet_size() >= 576,
            "joiner max packet size {} below 576",
            joiner_link.max_packet_size()
        );

        // Creator -> joiner.
        let outbound = vec![0x45_u8; 20];
        creator_link
            .try_send(outbound.clone().into())
            .expect("creator DATAGRAM send");
        let received = joiner_link.recv().await.expect("joiner DATAGRAM recv");
        assert_eq!(&received[..], &outbound[..]);

        // Joiner -> creator.
        let inbound = vec![0x60_u8; 24];
        joiner_link
            .try_send(inbound.clone().into())
            .expect("joiner DATAGRAM send");
        let received = creator_link.recv().await.expect("creator DATAGRAM recv");
        assert_eq!(&received[..], &inbound[..]);

        let stats = creator_link.stats();
        assert_eq!(stats.sent_packets, 1);
        assert_eq!(stats.received_packets, 1);

        // Shutting the links down must stop the SDK workers and release the
        // sole remaining peer references.
        creator_link.shutdown().await;
        joiner_link.shutdown().await;

        let creator_owned =
            Arc::into_inner(creator_peer).expect("managed link worker released the creator peer");
        let joiner_owned =
            Arc::into_inner(joiner_peer).expect("managed link worker released the joiner peer");
        creator_owned.shutdown().await;
        joiner_owned.shutdown().await;
    })
    .await
    .expect("loopback pairing must finish within 60 s");
}

/// A real managed-link shutdown uses SDK close code 0; the peer must classify
/// it as a graceful remote leave, not as an SDK reconnect (ticket 045).
#[tokio::test]
async fn managed_link_shutdown_is_seen_as_a_graceful_remote_leave() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let creator_ip = ip("10.77.0.1");
        let joiner_ip = ip("10.77.0.2");
        let (creator_peer, joiner_peer, creator_link, joiner_link) =
            pair_loopback(creator_ip, joiner_ip).await;
        // The production actor drops its transport Arc after creating the
        // link, leaving the managed worker as the sole owner. Mirror that so
        // stopping the link also ends the transport session.
        drop(creator_peer);
        let mut joiner_states = joiner_link.subscribe_state();

        creator_link.shutdown().await;

        let state = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                joiner_states
                    .changed()
                    .await
                    .expect("joiner state channel stays open");
                let state = *joiner_states.borrow_and_update();
                if matches!(state, LinkState::RemoteLeft { .. }) {
                    break state;
                }
            }
        })
        .await
        .expect("joiner did not classify the close code as a remote leave");
        assert_eq!(state, LinkState::RemoteLeft { generation: 1 });

        joiner_link.shutdown().await;
        let joiner_owned = Arc::into_inner(joiner_peer).expect("joiner worker released its peer");
        joiner_owned.shutdown().await;
    })
    .await
    .expect("graceful-close loopback must finish within 60 s");
}

/// Envelope/base64/peer errors must not destroy the creator's one-time state:
/// the corrected REPLY is still accepted (ticket 031).
#[tokio::test]
async fn envelope_errors_keep_the_creator_retryable() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let bind: SocketAddr = "127.0.0.1:0".parse().expect("loopback bind");
        let creator_ip = ip("10.77.0.1");
        let joiner_ip = ip("10.77.0.2");

        let (mut creator, invite) = Pairing::create_with(joiner_ip, creator_ip, &[bind], &[])
            .await
            .expect("creator generates INVITE");
        let (_joiner, reply) = Pairing::join_with(&invite, creator_ip, joiner_ip, &[bind], &[])
            .await
            .expect("joiner accepts INVITE and generates REPLY");

        // No envelope prefix.
        assert!(creator.submit_reply("p2pnet1:garbage").is_err());
        // A well-formed envelope naming another peer.
        let foreign = net_core::pairing::encode_pairing_text("whatever", ip("10.77.0.9"));
        assert!(creator.submit_reply(&foreign).is_err());

        // These failures never reached the SDK, so the corrected REPLY still
        // completes the creator side without regenerating the INVITE.
        creator
            .submit_reply(&reply)
            .expect("corrected REPLY accepted");
    })
    .await
    .expect("REPLY retry loopback must finish within 60 s");
}

/// Once the SDK rejects a REPLY it has consumed the one-time creator state, so
/// the same INVITE can never be retried; the user must generate a fresh one.
#[tokio::test]
async fn sdk_rejected_reply_consumes_the_invite_and_requires_a_fresh_one() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let bind: SocketAddr = "127.0.0.1:0".parse().expect("loopback bind");
        let creator_ip = ip("10.77.0.1");
        let joiner_ip = ip("10.77.0.2");

        let (mut creator, invite) = Pairing::create_with(joiner_ip, creator_ip, &[bind], &[])
            .await
            .expect("creator generates INVITE");
        let (_joiner, reply) = Pairing::join_with(&invite, creator_ip, joiner_ip, &[bind], &[])
            .await
            .expect("joiner accepts INVITE and generates REPLY");

        // A well-formed envelope whose SDK payload is not a REPLY reaches the
        // SDK, which consumes `PendingCreator` while rejecting it.
        let invalid_sdk = net_core::pairing::encode_pairing_text("not an sdk reply", joiner_ip);
        let error = creator
            .submit_reply(&invalid_sdk)
            .expect_err("SDK rejects the text");
        assert!(
            matches!(error, NetError::Pairing(PairingError::FreshInviteRequired)),
            "{error:?}"
        );

        // The original, valid REPLY cannot revive the consumed INVITE, and the
        // error must not look like a generic "pairing is not ready".
        let error = creator
            .submit_reply(&reply)
            .expect_err("the consumed INVITE cannot be retried");
        assert!(
            matches!(error, NetError::Pairing(PairingError::FreshInviteRequired)),
            "{error:?}"
        );
    })
    .await
    .expect("SDK-rejection loopback must finish within 60 s");
}

/// Establish a manual loopback pairing and wrap both sides as managed links.
async fn pair_loopback(
    creator_ip: VirtualIp,
    joiner_ip: VirtualIp,
) -> (
    Arc<ConnectedTransportPeer>,
    Arc<ConnectedTransportPeer>,
    QuicDatagramLink,
    QuicDatagramLink,
) {
    let bind: SocketAddr = "127.0.0.1:0".parse().expect("loopback bind");
    let (mut creator, invite) = Pairing::create_with(joiner_ip, creator_ip, &[bind], &[])
        .await
        .expect("creator generates INVITE");
    let (mut joiner, reply) = Pairing::join_with(&invite, creator_ip, joiner_ip, &[bind], &[])
        .await
        .expect("joiner accepts INVITE and generates REPLY");
    creator.submit_reply(&reply).expect("creator accepts REPLY");
    assert_eq!(creator.comparison_code(), joiner.comparison_code());
    creator.confirm().expect("creator confirms");
    joiner.confirm().expect("joiner confirms");

    let tuning = transport_tuning();
    let (creator_peer, joiner_peer) = tokio::join!(
        creator.connect(tuning.clone()),
        joiner.connect(tuning.clone())
    );
    let creator_peer = creator_peer.expect("creator authenticated transport");
    let joiner_peer = joiner_peer.expect("joiner authenticated transport");
    let (creator_link, joiner_link) = tokio::join!(
        QuicDatagramLink::new(&creator_peer, &tuning),
        QuicDatagramLink::new(&joiner_peer, &tuning),
    );
    (
        creator_peer,
        joiner_peer,
        creator_link.expect("creator link"),
        joiner_link.expect("joiner link"),
    )
}

/// Three loopback nodes exercise the real QUIC control streams: A-B and A-C
/// carry control frames, the DATAGRAM data plane is unaffected, and B-C can
/// then use its own direct DATAGRAM link. Automatic introduction itself is
/// covered by the actor-level simulation in `net-core`.
#[tokio::test]
async fn three_node_control_streams_coexist_with_datagrams() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let a_ip = ip("10.77.0.1");
        let b_ip = ip("10.77.0.2");
        let c_ip = ip("10.77.0.3");

        let (a_peer_b, b_peer_a, a_to_b, mut b_to_a) = pair_loopback(a_ip, b_ip).await;
        let (a_peer_c, c_peer_a, a_to_c, c_to_a) = pair_loopback(a_ip, c_ip).await;

        let a_control_b = a_to_b.control();
        let a_control_c = a_to_c.control();
        let b_control_a = b_to_a.control();
        let c_control_a = c_to_a.control();
        let mut b_incoming = b_control_a.take_incoming().expect("B control inbox");
        let mut c_incoming = c_control_a.take_incoming().expect("C control inbox");

        // A -> B and A -> C control frames over the authenticated links.
        let roster_b = ControlMessage::new(
            "roster-b",
            a_ip,
            b_ip,
            ControlBody::Roster {
                members: vec![a_ip, b_ip, c_ip],
                epoch: 1,
                names: BTreeMap::new(),
                directory: Vec::new(),
                creator: None,
                invite_open: true,
                removals: Vec::new(),
            },
        );
        a_control_b
            .send_control(&roster_b)
            .await
            .expect("A -> B control send");
        let received = tokio::time::timeout(Duration::from_secs(10), b_incoming.recv())
            .await
            .expect("B control recv timeout")
            .expect("B control channel open");
        assert_eq!(received, roster_b);

        let roster_c = ControlMessage::new(
            "roster-c",
            a_ip,
            c_ip,
            ControlBody::Roster {
                members: vec![a_ip, b_ip, c_ip],
                epoch: 1,
                names: BTreeMap::new(),
                directory: Vec::new(),
                creator: None,
                invite_open: true,
                removals: Vec::new(),
            },
        );
        a_control_c
            .send_control(&roster_c)
            .await
            .expect("A -> C control send");
        let received = tokio::time::timeout(Duration::from_secs(10), c_incoming.recv())
            .await
            .expect("C control recv timeout")
            .expect("C control channel open");
        assert_eq!(received, roster_c);

        // The DATAGRAM data plane still works after control traffic.
        let payload = Bytes::from(vec![0x45_u8; 32]);
        a_to_b.try_send(payload.clone()).expect("A -> B DATAGRAM");
        assert_eq!(b_to_a.recv().await.expect("B DATAGRAM recv"), payload);
        assert_eq!(
            a_to_b.stats().sent_packets,
            1,
            "control frames must not count as data packets"
        );
        assert_eq!(a_to_b.stats().received_packets, 0);
        assert_eq!(a_to_c.stats().sent_packets, 0);
        assert_eq!(a_to_c.stats().received_packets, 0);

        // B-C establishes its own direct link; no data passes through A.
        let (_b_peer_c, _c_peer_b, b_to_c, mut c_to_b) = pair_loopback(b_ip, c_ip).await;
        let direct = Bytes::from(vec![0x60_u8; 24]);
        b_to_c.try_send(direct.clone()).expect("B -> C DATAGRAM");
        assert_eq!(c_to_b.recv().await.expect("C DATAGRAM recv"), direct);
        assert_eq!(a_to_b.stats().sent_packets, 1);
        assert_eq!(a_to_c.stats().sent_packets, 0);

        a_to_b.shutdown().await;
        b_to_a.shutdown().await;
        a_to_c.shutdown().await;
        c_to_a.shutdown().await;
        b_to_c.shutdown().await;
        c_to_b.shutdown().await;

        let _ = Arc::into_inner(a_peer_b);
        let _ = Arc::into_inner(b_peer_a);
        let _ = Arc::into_inner(a_peer_c);
        let _ = Arc::into_inner(c_peer_a);
    })
    .await
    .expect("three-node control loopback must finish within 90 s");
}

#[tokio::test]
async fn invite_carries_the_roster_but_no_configuration_address() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let bind: SocketAddr = "127.0.0.1:0".parse().expect("loopback bind");
        let creator_ip = ip("10.77.0.1");
        let joiner_ip = ip("10.77.0.2");
        let roster = vec![creator_ip, joiner_ip];

        let (mut creator, invite) =
            Pairing::create_with_roster_with(joiner_ip, creator_ip, roster, &[bind], &[])
                .await
                .expect("creator generates a ticket 034 INVITE");

        let envelope =
            net_core::pairing::decode_envelope(&invite).expect("INVITE is a pairing envelope");
        assert_eq!(envelope.ip, creator_ip);
        assert_eq!(
            envelope.assigned_ip, None,
            "the connection stage must not recommend a configuration address"
        );
        assert_eq!(envelope.roster, Some(vec![creator_ip, joiner_ip]));

        // The joiner keeps the address already written by `config init`.
        let (joiner, reply) = Pairing::join_with(&invite, creator_ip, joiner_ip, &[bind], &[])
            .await
            .expect("joiner accepts the roster-only INVITE");
        creator.submit_reply(&reply).expect("creator accepts REPLY");

        assert_eq!(
            creator.comparison_code(),
            joiner.comparison_code(),
            "comparison codes must match"
        );
    })
    .await
    .expect("v2 loopback pairing must finish within 60 s");
}
