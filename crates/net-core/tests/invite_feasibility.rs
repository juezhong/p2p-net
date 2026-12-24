use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use net_core::error::{NetError, PairingError};
use net_core::pairing::Pairing;
use p2p_sdk::manual_pairing::UNLIMITED_INVITE_LIFETIME;
use p2p_sdk::{begin_creator, begin_joiner, DirectPeerError, ReadyCreator, ReadyJoiner};

const LOCAL: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
const MORNING: u64 = 1_800_000_000;
const BASELINE: u64 = 1200;
const AFTERNOON: u64 = MORNING + 6 * 3600;
const EVENING: u64 = MORNING + 12 * 3600;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn moving_creator_needs_fresh_candidates() {
    use p2p_sdk::manual_ice_v2::inspect_invite_with_certificate;
    let moved: SocketAddr = "127.0.0.2:0".parse().unwrap();
    let (old, invite) = begin_creator(&[LOCAL], &[], MORNING, BASELINE)
        .await
        .unwrap();
    drop(old);
    let advertises = |text: &str, interface: SocketAddr| {
        let (description, _) = inspect_invite_with_certificate(text, MORNING).unwrap();
        description
            .candidates
            .iter()
            .any(|candidate| candidate.address.ip() == interface.ip())
    };
    let (pending, refreshed) = begin_creator(&[moved], &[], MORNING, BASELINE)
        .await
        .unwrap();
    assert!(advertises(&invite, LOCAL));
    assert!(!advertises(&invite, moved));
    assert!(advertises(&refreshed, moved));
    let (joiner, reply) = begin_joiner(&refreshed, &[LOCAL], &[], MORNING)
        .await
        .unwrap();
    connect(
        pending.receive_reply(&reply, MORNING).unwrap(),
        joiner,
        MORNING,
    )
    .await;
}

#[tokio::test]
async fn forwarded_invite_does_not_identify_the_intended_friend() {
    let (pending, invite) = begin_creator(&[LOCAL], &[], MORNING, BASELINE)
        .await
        .unwrap();
    let (_friend, expected) = begin_joiner(&invite, &[LOCAL], &[], MORNING).await.unwrap();
    let (other, forwarded) = begin_joiner(&invite, &[LOCAL], &[], MORNING).await.unwrap();
    assert!(expected != forwarded);
    let creator = pending.receive_reply(&forwarded, MORNING).unwrap();
    assert!(creator.comparison_code() == other.comparison_code());
    let refused = creator.confirmation().unwrap();
    assert!(matches!(
        creator.connect_transport(&refused, MORNING).await,
        Err(DirectPeerError::Confirmation)
    ));
}

#[tokio::test]
async fn duplicate_reply_does_not_replace_ready_pairing() {
    let owner = "10.77.0.1".parse().unwrap();
    let friend = "10.77.0.2".parse().unwrap();
    let (mut creator, invite) = Pairing::create_with(friend, owner, &[LOCAL], &[])
        .await
        .unwrap();
    let (joiner, reply) = Pairing::join_with(&invite, owner, friend, &[LOCAL], &[])
        .await
        .unwrap();
    creator.submit_reply(&reply).unwrap();
    assert!(matches!(
        creator.submit_reply(&reply),
        Err(NetError::Pairing(PairingError::InvalidText(_)))
    ));
    assert!(
        creator.comparison_code().is_some()
            && creator.comparison_code() == joiner.comparison_code()
    );
}

#[tokio::test]
async fn both_peers_restart_after_answer() {
    let (pending, invite) = begin_creator(&[LOCAL], &[], MORNING, UNLIMITED_INVITE_LIFETIME)
        .await
        .unwrap();
    let (joiner, reply) = begin_joiner(&invite, &[LOCAL], &[], AFTERNOON)
        .await
        .unwrap();
    drop((pending, joiner));
    let (replacement, _) = begin_creator(&[LOCAL], &[], EVENING, UNLIMITED_INVITE_LIFETIME)
        .await
        .unwrap();
    let (restarted, new_reply) = begin_joiner(&invite, &[LOCAL], &[], EVENING).await.unwrap();
    assert!(new_reply != reply);
    drop(restarted);
    assert!(matches!(
        replacement.receive_reply(&reply, EVENING),
        Err(DirectPeerError::ManualSignal)
    ));
    let (creator, joiner) = exchange(EVENING, BASELINE, EVENING, EVENING).await.unwrap();
    connect(creator, joiner, EVENING).await;
}

#[tokio::test]
async fn replaced_invite_can_still_be_answered_but_not_applied() {
    let (old, invite) = begin_creator(&[LOCAL], &[], MORNING, BASELINE)
        .await
        .unwrap();
    drop(old);
    let (current, _) = begin_creator(&[LOCAL], &[], MORNING, BASELINE)
        .await
        .unwrap();
    let (_joiner, late) = begin_joiner(&invite, &[LOCAL], &[], MORNING).await.unwrap();
    assert!(matches!(
        current.receive_reply(&late, MORNING),
        Err(DirectPeerError::ManualSignal)
    ));
}

#[tokio::test]
async fn afternoon_answer_and_evening_submission_connect() {
    let (creator, joiner) = exchange(MORNING, UNLIMITED_INVITE_LIFETIME, AFTERNOON, EVENING)
        .await
        .unwrap();
    connect(creator, joiner, EVENING).await;
}

#[tokio::test]
async fn baseline_expires_at_both_input_steps() {
    let (pending, invite) = begin_creator(&[LOCAL], &[], MORNING, BASELINE)
        .await
        .unwrap();
    let (_joiner, reply) = begin_joiner(&invite, &[LOCAL], &[], MORNING).await.unwrap();
    assert!(matches!(
        begin_joiner(&invite, &[LOCAL], &[], AFTERNOON).await,
        Err(DirectPeerError::ManualSignal)
    ));
    assert!(matches!(
        pending.receive_reply(&reply, EVENING),
        Err(DirectPeerError::ManualSignal)
    ));
}

async fn exchange(
    start: u64,
    lifetime: u64,
    answer: u64,
    submit: u64,
) -> Result<(ReadyCreator, ReadyJoiner), DirectPeerError> {
    let (pending, invite) = begin_creator(&[LOCAL], &[], start, lifetime).await?;
    let (joiner, reply) = begin_joiner(&invite, &[LOCAL], &[], answer).await?;
    Ok((pending.receive_reply(&reply, submit)?, joiner))
}

#[tokio::test]
async fn two_texts_alone_cannot_connect() {
    let (creator, joiner) = exchange(MORNING, BASELINE, MORNING, MORNING).await.unwrap();
    let creator_gate = creator.confirmation().unwrap();
    let joiner_gate = joiner.confirmation().unwrap();
    let (left, right) = tokio::join!(
        creator.connect_transport(&creator_gate, MORNING),
        joiner.connect_transport(&joiner_gate, MORNING),
    );
    assert!(matches!(left, Err(DirectPeerError::Confirmation)));
    assert!(matches!(right, Err(DirectPeerError::Confirmation)));
}

#[tokio::test]
async fn two_texts_and_trusted_comparison_connect() {
    let (creator, joiner) = exchange(MORNING, BASELINE, MORNING, MORNING).await.unwrap();
    connect(creator, joiner, MORNING).await;
}

async fn connect(creator: ReadyCreator, joiner: ReadyJoiner, now: u64) {
    let mut creator_gate = creator.confirmation().unwrap();
    let mut joiner_gate = joiner.confirmation().unwrap();
    creator_gate.confirm(&joiner.comparison_code()).unwrap();
    joiner_gate.confirm(&creator.comparison_code()).unwrap();
    tokio::time::timeout(Duration::from_secs(45), async {
        let (left, right) = tokio::join!(
            creator.connect_transport(&creator_gate, now),
            joiner.connect_transport(&joiner_gate, now),
        );
        let (left, right) = (left.unwrap(), right.unwrap());
        tokio::join!(left.shutdown(), right.shutdown());
    })
    .await
    .unwrap();
}
