//! Loopback integration test for ticket 005.
//!
//! Uses the real `p2p-sdk` on `127.0.0.1:0` with an empty STUN list: manual
//! pairing, comparison-code confirmation, authenticated transport and two
//! managed `QuicDatagramLink`s exchanging DATAGRAMs in both directions.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use net_core::config::VirtualIp;
use net_core::link::PacketLink;
use net_core::pairing::Pairing;
use net_core::sdk_link::{transport_tuning, QuicDatagramLink};

fn ip(addr: &str) -> VirtualIp {
    addr.parse().expect("valid test virtual IP")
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

#[tokio::test]
async fn v2_invite_carries_the_assigned_address_and_roster() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let bind: SocketAddr = "127.0.0.1:0".parse().expect("loopback bind");
        let creator_ip = ip("10.77.0.1");
        let joiner_ip = ip("10.77.0.2");
        let roster = vec![creator_ip, joiner_ip];

        let (mut creator, invite) =
            Pairing::create_assigning_with(joiner_ip, creator_ip, joiner_ip, roster, &[bind], &[])
                .await
                .expect("creator generates a v2 INVITE");

        let envelope =
            net_core::pairing::decode_envelope(&invite).expect("INVITE is a v2 envelope");
        assert_eq!(envelope.ip, creator_ip);
        assert_eq!(envelope.assigned_ip, Some(joiner_ip));
        assert_eq!(envelope.roster, Some(vec![creator_ip, joiner_ip]));

        // The joiner uses the assigned address from the envelope.
        let (joiner, reply) = Pairing::join_with(&invite, creator_ip, joiner_ip, &[bind], &[])
            .await
            .expect("joiner accepts the v2 INVITE");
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
