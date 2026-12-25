//! Tests for ticket 059 pairing flows and peer rows.

use super::*;
use net_core::actor::{PeerStatus, ReservationStatus, StatusSnapshot};
use net_core::credential::{JoinCredential, JoinNonce};
use net_core::domain::{EngineState, PairingOrigin};
use net_core::embedded::{EngineSnapshot, Seq};
use net_core::error::{NetError, TransportError};
use net_core::link::LinkStats;
use net_core::pairing::encode_invite_roster;
use net_core::reservation::ReservationState;
use std::collections::VecDeque;
use std::sync::Mutex;

fn ip(text: &str) -> VirtualIp {
    text.parse().expect("valid test ip")
}

fn peer(addr: &str, state: SessionState) -> PeerStatus {
    PeerStatus {
        peer: ip(addr),
        state,
        generation: None,
        rtt_ms: None,
        stats: LinkStats::default(),
        origin: PairingOrigin::Manual,
        introduced_by: None,
        control_available: false,
        display_name: None,
        remote_left: None,
        last_failure: None,
        intent: None,
    }
}

fn reservation(assigned: &str, state: ReservationState, owner: bool) -> ReservationStatus {
    ReservationStatus {
        epoch: 1,
        peer: ip(assigned),
        inviter: ip("10.77.0.1"),
        state,
        session: SessionState::Idle,
        owner,
        persisted: true,
        pending_broadcast: false,
    }
}

fn snapshot(
    peers: Vec<PeerStatus>,
    reservations: Vec<ReservationStatus>,
    unpersisted: Vec<VirtualIp>,
) -> EngineSnapshot {
    EngineSnapshot {
        status: StatusSnapshot {
            engine: EngineState::Running,
            peers,
            unpersisted_peers: unpersisted,
            config_path: None,
            reservations,
            reservation_error: None,
            drop_unknown_address: 0,
            drop_peer_offline: 0,
            drop_invalid: 0,
            introduction: Default::default(),
        },
        event_seq: Seq::new(1),
        instance_id: "a".repeat(32),
    }
}

fn ok_result() -> CommandResult {
    CommandResult {
        error: None,
        snapshot: None,
        invite_candidates: None,
        event_seq: None,
    }
}

fn error_result(code: &str, message: &str) -> CommandResult {
    CommandResult {
        error: Some(UiError::new(code, "pairing", message, None)),
        snapshot: None,
        invite_candidates: None,
        event_seq: None,
    }
}

struct MockBackend {
    commands: Mutex<Vec<Command>>,
    responses: Mutex<VecDeque<Result<CommandResult, UiError>>>,
}

impl MockBackend {
    fn new(responses: Vec<Result<CommandResult, UiError>>) -> Arc<Self> {
        Arc::new(Self {
            commands: Mutex::new(Vec::new()),
            responses: Mutex::new(responses.into()),
        })
    }

    fn commands(&self) -> Vec<Command> {
        self.commands.lock().unwrap().clone()
    }
}

#[async_trait]
impl PairingBackend for MockBackend {
    async fn request(&self, command: Command) -> Result<CommandResult, UiError> {
        self.commands.lock().unwrap().push(command);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(ok_result()))
    }
}

fn service(responses: Vec<Result<CommandResult, UiError>>) -> (PairingService, Arc<MockBackend>) {
    let backend = MockBackend::new(responses);
    (PairingService::new(backend.clone()), backend)
}

#[test]
fn peer_rows_expose_stats_failure_and_actions_per_substate() {
    let mut connected = peer("10.77.0.2", SessionState::Connected);
    connected.display_name = Some("老王".to_string());
    connected.rtt_ms = Some(7.4);
    connected.stats = LinkStats {
        generation: 2,
        sent_packets: 10,
        sent_bytes: 1000,
        received_packets: 9,
        received_bytes: 900,
        drop_queue_full: 1,
        drop_too_large: 2,
        drop_invalid: 3,
        drop_reconnecting: 4,
        effective_mtu: 1160,
        rtt_ms: Some(7),
    };
    let mut failed = peer("10.77.0.3", SessionState::Failed);
    failed.last_failure = Some(NetError::Transport(TransportError::ReconnectExhausted));
    let closed = peer("10.77.0.4", SessionState::Closed);

    let rows = peer_rows(&snapshot(
        vec![connected, failed, closed],
        Vec::new(),
        vec![ip("10.77.0.4")],
    ));
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].label.as_deref(), Some("老王"));
    assert_eq!(rows[0].state, "connected");
    assert_eq!(rows[0].rtt_ms, Some(7));
    assert_eq!(rows[0].sent_packets, 10);
    assert_eq!(rows[0].received_packets, 9);
    assert_eq!(rows[0].drop_total, 10);
    assert_eq!(rows[0].effective_mtu, 1160);
    assert_eq!(rows[0].actions, vec![PeerAction::Disconnect]);

    assert_eq!(rows[1].state, "failed");
    assert_eq!(
        rows[1]
            .last_failure
            .as_ref()
            .map(|error| error.code.as_str()),
        Some("transport.reconnect_exhausted")
    );
    assert_eq!(rows[1].actions, vec![PeerAction::Reprime]);

    assert_eq!(rows[2].state, "closed");
    assert!(rows[2].unpersisted, "unpersisted flag follows the snapshot");
    assert_eq!(rows[2].actions, vec![PeerAction::Reprime]);
}

#[test]
fn every_peer_substate_has_exactly_the_documented_action() {
    use SessionState::*;
    for state in [Idle, Failed, Closed] {
        assert_eq!(peer_actions(state), vec![PeerAction::Reprime], "{state:?}");
    }
    for state in [Pairing, Connecting] {
        assert_eq!(
            peer_actions(state),
            vec![PeerAction::CancelPairing],
            "{state:?}"
        );
    }
    for state in [Connected, Reconnecting] {
        assert_eq!(
            peer_actions(state),
            vec![PeerAction::Disconnect],
            "{state:?}"
        );
    }
}

#[test]
fn one_failed_peer_never_changes_the_global_engine_state() {
    let connected = peer("10.77.0.2", SessionState::Connected);
    let failed = peer("10.77.0.3", SessionState::Failed);
    let base = snapshot(vec![connected, failed], Vec::new(), Vec::new());
    assert_eq!(base.status.engine, EngineState::Running);
    let rows = peer_rows(&base);
    assert_eq!(session_overview(&rows), SessionOverview::PartialReconnect);
    assert_eq!(rows[1].state, "failed");

    let reconnecting = peer("10.77.0.2", SessionState::Reconnecting);
    let rows = peer_rows(&snapshot(vec![reconnecting], Vec::new(), Vec::new()));
    assert_eq!(session_overview(&rows), SessionOverview::Reconnecting);

    let failed_only = peer("10.77.0.2", SessionState::Failed);
    let rows = peer_rows(&snapshot(vec![failed_only], Vec::new(), Vec::new()));
    assert_eq!(session_overview(&rows), SessionOverview::MembersFailed);

    let rows = peer_rows(&snapshot(Vec::new(), Vec::new(), Vec::new()));
    assert_eq!(session_overview(&rows), SessionOverview::NoMembers);
}

#[test]
fn reservation_rows_distinguish_local_owner_and_remote_entries() {
    let rows = reservation_rows(&snapshot(
        Vec::new(),
        vec![
            reservation("10.77.0.2", ReservationState::Acknowledged, true),
            reservation("10.77.0.3", ReservationState::Offered, true),
            reservation("10.77.0.4", ReservationState::Acknowledged, false),
        ],
        Vec::new(),
    ));
    assert_eq!(rows[0].state, "acknowledged");
    assert_eq!(rows[0].session, "idle");
    let local = local_active_reservations(&rows);
    assert_eq!(
        local
            .iter()
            .map(|row| row.assigned.as_str())
            .collect::<Vec<_>>(),
        vec!["10.77.0.2", "10.77.0.3"],
        "remote or released reservations are not selectable"
    );
}

#[test]
fn selection_is_explicit_even_with_a_single_reservation() {
    let rows = reservation_rows(&snapshot(
        Vec::new(),
        vec![reservation("10.77.0.2", ReservationState::Offered, true)],
        Vec::new(),
    ));
    assert_eq!(
        ensure_reservation_selected(&rows, None).unwrap_err().code,
        "pairing.reservation_required"
    );
    assert_eq!(
        ensure_reservation_selected(&rows, Some(""))
            .unwrap_err()
            .code,
        "pairing.reservation_required"
    );
    assert_eq!(
        ensure_reservation_selected(&rows, Some("10.77.0.9"))
            .unwrap_err()
            .code,
        "pairing.reservation_required"
    );
    assert_eq!(
        ensure_reservation_selected(&rows, Some("10.77.0.2")).unwrap(),
        "10.77.0.2"
    );
}

fn receipt_text(assigned: &str) -> String {
    JoinCredential::new(
        ip("10.77.0.1"),
        ip(assigned),
        vec![ip("10.77.0.1"), ip(assigned)],
        JoinNonce::from_bytes([3; 8]),
    )
    .expect("credential")
    .receipt(JoinNonce::from_bytes([4; 8]))
    .encode()
}

#[test]
fn receipt_must_belong_to_the_selected_reservation_and_this_inviter() {
    let receipt = receipt_text("10.77.0.2");
    validate_receipt_for_reservation(&receipt, ip("10.77.0.2"), ip("10.77.0.1"))
        .expect("matching receipt");

    let mismatch =
        validate_receipt_for_reservation(&receipt, ip("10.77.0.3"), ip("10.77.0.1")).unwrap_err();
    assert_eq!(mismatch.code, "pairing.receipt_mismatch");
    assert!(mismatch.detail.unwrap().contains("10.77.0.2"));

    let foreign_inviter =
        validate_receipt_for_reservation(&receipt, ip("10.77.0.2"), ip("10.77.0.5")).unwrap_err();
    assert_eq!(foreign_inviter.code, "pairing.receipt_mismatch");

    assert_eq!(
        validate_receipt_for_reservation("not-a-receipt", ip("10.77.0.2"), ip("10.77.0.1"))
            .unwrap_err()
            .code,
        "pairing.invalid_receipt"
    );
}

#[test]
fn join_invite_validates_this_node_address_before_sending_anything() {
    let local = ip("10.77.0.2");
    let good = encode_invite_roster("sdk", ip("10.77.0.1"), &[ip("10.77.0.1"), local]);
    assert_eq!(validate_join_invite(&good, local).unwrap(), ip("10.77.0.1"));

    let roster_missing =
        encode_invite_roster("sdk", ip("10.77.0.1"), &[ip("10.77.0.1"), ip("10.77.0.3")]);
    let error = validate_join_invite(&roster_missing, local).unwrap_err();
    assert_eq!(error.code, "pairing.address_mismatch");
    assert!(error.message_zh.contains("重新生成"));

    let legacy_mismatch = net_core::pairing::encode_invite_v2(
        "sdk",
        ip("10.77.0.1"),
        ip("10.77.0.3"),
        &[ip("10.77.0.1"), ip("10.77.0.3")],
    );
    let error = validate_join_invite(&legacy_mismatch, local).unwrap_err();
    assert_eq!(error.code, "pairing.address_mismatch");
    assert!(!error.detail.unwrap().contains("set-address"));

    assert_eq!(
        validate_join_invite("p2pnet1:not-base64!", local)
            .unwrap_err()
            .code,
        "pairing.invalid_invite"
    );
}

#[tokio::test]
async fn reserve_uses_the_explicit_mode() {
    let (service, backend) = service(vec![Ok(ok_result()), Ok(ok_result())]);
    service.reserve(ReserveMode::Bare).await.unwrap();
    service.reserve(ReserveMode::New).await.unwrap();
    assert_eq!(
        backend.commands(),
        vec![Command::Reserve, Command::ReserveNew]
    );
}

#[tokio::test]
async fn ack_rejects_a_receipt_for_another_reservation_without_sending() {
    let (service, backend) = service(Vec::new());
    let error = service
        .acknowledge(&receipt_text("10.77.0.2"), ip("10.77.0.3"), ip("10.77.0.1"))
        .await
        .unwrap_err();
    assert_eq!(error.code, "pairing.receipt_mismatch");
    assert!(backend.commands().is_empty(), "nothing was sent");
}

#[tokio::test]
async fn ack_sends_the_original_receipt_text() {
    let receipt = receipt_text("10.77.0.2");
    let (service, backend) = service(vec![Ok(ok_result())]);
    service
        .acknowledge(&receipt, ip("10.77.0.2"), ip("10.77.0.1"))
        .await
        .unwrap();
    assert_eq!(
        backend.commands(),
        vec![Command::ReserveAccept {
            receipt: receipt.clone()
        }]
    );
}

#[tokio::test]
async fn create_invite_never_allocates() {
    let (service, backend) = service(vec![Ok(ok_result())]);
    service.create_invite(ip("10.77.0.2")).await.unwrap();
    assert_eq!(
        backend.commands(),
        vec![Command::Pair {
            peer: ip("10.77.0.2"),
            action: PairAction::CreateInvite,
        }]
    );
}

#[tokio::test]
async fn submit_reply_auto_confirms_without_a_six_digit_prompt() {
    let (service, backend) = service(vec![Ok(ok_result()), Ok(ok_result())]);
    service
        .submit_reply(ip("10.77.0.2"), " p2pnet1:reply ")
        .await
        .unwrap();
    assert_eq!(
        backend.commands(),
        vec![
            Command::Pair {
                peer: ip("10.77.0.2"),
                action: PairAction::SubmitReply {
                    reply: "p2pnet1:reply".to_string()
                },
            },
            Command::Pair {
                peer: ip("10.77.0.2"),
                action: PairAction::Confirm { accept: true },
            },
        ]
    );
}

#[tokio::test]
async fn a_retryable_reply_error_does_not_confirm_or_hide_the_error() {
    let (service, backend) = service(vec![Ok(error_result(
        "pairing.invalid_text",
        "配对文本无效",
    ))]);
    let result = service.submit_reply(ip("10.77.0.2"), "bad").await.unwrap();
    let error = result.error.expect("business error is returned");
    assert!(is_retryable_reply_error(&error));
    assert_eq!(backend.commands().len(), 1, "no automatic Confirm");
}

#[tokio::test]
async fn crossed_gui_auto_confirm_accepts_one_reply_while_both_connect() {
    gui_exchange(ip("10.77.0.1"), ip("10.77.0.2"), Exchange::BothAccept).await;
}

#[tokio::test]
async fn crossed_gui_auto_confirm_allows_either_peer_to_answer_alone() {
    let lower = ip("10.77.0.1");
    let higher = ip("10.77.0.2");
    gui_exchange(lower, higher, Exchange::OneAccepts).await;
    gui_exchange(higher, lower, Exchange::OneAccepts).await;
}

#[tokio::test]
async fn ordinary_gui_auto_confirm_connects_without_an_extra_action() {
    gui_exchange(ip("10.77.0.1"), ip("10.77.0.2"), Exchange::Ordinary).await;
}

enum Exchange {
    Ordinary,
    OneAccepts,
    BothAccept,
}

async fn gui_exchange(inviter: VirtualIp, joiner: VirtualIp, exchange: Exchange) {
    use net_core::actor::ActorHandle;
    use net_core::config::{NetworkConfig, PeerConfig};
    use net_core::domain::{Event, PairingPrompt};
    use tokio::sync::broadcast::Receiver;

    struct LocalActor(ActorHandle);

    #[async_trait]
    impl PairingBackend for LocalActor {
        async fn request(&self, command: Command) -> Result<CommandResult, UiError> {
            let outcome = self.0.execute(command).await;
            Ok(CommandResult {
                error: outcome.error.map(|error| error.ui()),
                ..ok_result()
            })
        }
    }

    let node = |local, remote| {
        let handle = ActorHandle::spawn_embedded_loopback(NetworkConfig {
            name: "gui-pairing".into(),
            virtual_ip: local,
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2ptest0".into(),
            peers: vec![PeerConfig {
                virtual_ip: remote,
                label: None,
            }],
        });
        let service = PairingService::new(Arc::new(LocalActor(handle.clone())));
        (service, handle.subscribe(), handle)
    };
    async fn text(events: &mut Receiver<Event>) -> String {
        loop {
            if let Event::PairingPrompt(
                PairingPrompt::Invite { text, .. } | PairingPrompt::Reply { text, .. },
            ) = events.recv().await.unwrap()
            {
                return text;
            }
        }
    }
    async fn state(events: &mut Receiver<Event>, expected: SessionState) {
        loop {
            if let Event::PeerState { state, .. } = events.recv().await.unwrap() {
                assert_ne!(state, SessionState::Failed);
                if state == expected {
                    return;
                }
            }
        }
    }
    let (left, mut left_events, left_handle) = node(inviter, joiner);
    let (right, mut right_events, right_handle) = node(joiner, inviter);
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        assert!(left.create_invite(joiner).await.unwrap().error.is_none());
        let first = text(&mut left_events).await;
        if !matches!(exchange, Exchange::Ordinary) {
            assert!(right.create_invite(inviter).await.unwrap().error.is_none());
            let second = text(&mut right_events).await;
            if matches!(exchange, Exchange::BothAccept) {
                let (joined_left, joined_right) = tokio::join!(
                    left.join_invite(&second, inviter),
                    right.join_invite(&first, joiner)
                );
                assert!(joined_left.unwrap().error.is_none());
                assert!(joined_right.unwrap().error.is_none());
                let left_reply = text(&mut left_events).await;
                state(&mut left_events, SessionState::Connecting).await;
                let rejected = right.submit_reply(inviter, &left_reply).await.unwrap();
                assert_eq!(rejected.error.unwrap().code, "pairing.not_ready");
                let wrong = left.submit_reply(joiner, &left_reply).await.unwrap();
                assert!(wrong.error.is_some());
            }
        }
        if !matches!(exchange, Exchange::BothAccept) {
            assert!(right
                .join_invite(&first, joiner)
                .await
                .unwrap()
                .error
                .is_none());
        }
        let right_reply = text(&mut right_events).await;
        state(&mut right_events, SessionState::Connecting).await;
        let selected = left.submit_reply(joiner, &right_reply).await.unwrap();
        assert!(selected.error.is_none(), "{:?}", selected.error);
        state(&mut left_events, SessionState::Connecting).await;
        state(&mut left_events, SessionState::Connected).await;
        state(&mut right_events, SessionState::Connected).await;
    })
    .await
    .unwrap();
    left_handle.shutdown().await;
    right_handle.shutdown().await;
}

#[tokio::test]
async fn join_invite_sends_join_then_confirms() {
    let local = ip("10.77.0.2");
    let invite = encode_invite_roster("sdk", ip("10.77.0.1"), &[ip("10.77.0.1"), local]);
    let (service, backend) = service(vec![Ok(ok_result()), Ok(ok_result())]);
    service.join_invite(&invite, local).await.unwrap();
    assert_eq!(
        backend.commands(),
        vec![
            Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite {
                    invite: invite.clone()
                },
            },
            Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::Confirm { accept: true },
            },
        ]
    );
}

#[tokio::test]
async fn rejected_join_does_not_cancel_an_existing_or_retried_attempt() {
    let local = ip("10.77.0.2");
    let invite = encode_invite_roster("sdk", ip("10.77.0.1"), &[ip("10.77.0.1"), local]);
    let (service, backend) = service(vec![Ok(error_result("pairing.not_ready", "配对尚未就绪"))]);
    let result = service.join_invite(&invite, local).await.unwrap();
    assert!(result.error.is_some());
    assert_eq!(
        backend.commands(),
        vec![Command::Pair {
            peer: ip("10.77.0.1"),
            action: PairAction::JoinInvite {
                invite: invite.clone()
            },
        },],
        "a rejected command owns no attempt to cancel"
    );
}

#[tokio::test]
async fn join_invite_mismatch_sends_nothing() {
    let local = ip("10.77.0.2");
    let invite = encode_invite_roster("sdk", ip("10.77.0.1"), &[ip("10.77.0.1"), ip("10.77.0.3")]);
    let (service, backend) = service(Vec::new());
    let error = service.join_invite(&invite, local).await.unwrap_err();
    assert_eq!(error.code, "pairing.address_mismatch");
    assert!(backend.commands().is_empty());
}

#[tokio::test]
async fn cancel_pairing_and_disconnect_never_touch_the_reservation() {
    let (service, backend) = service(vec![Ok(ok_result()), Ok(ok_result()), Ok(ok_result())]);
    service.cancel_pairing(ip("10.77.0.2")).await.unwrap();
    service.disconnect(ip("10.77.0.2")).await.unwrap();
    service.disconnect_all().await.unwrap();
    assert_eq!(
        backend.commands(),
        vec![
            Command::CancelPairing {
                peer: ip("10.77.0.2")
            },
            Command::Disconnect {
                peer: ip("10.77.0.2")
            },
            Command::DisconnectAll,
        ]
    );
}

#[tokio::test]
async fn explicit_reservation_cancel_is_a_distinct_command() {
    let (service, backend) = service(vec![Ok(ok_result())]);
    service
        .cancel_reservation(ip("10.77.0.2"), 7)
        .await
        .unwrap();
    assert_eq!(
        backend.commands(),
        vec![Command::RevokeInvitation {
            epoch: 7,
            peer: ip("10.77.0.2")
        }],
        "cancel pairing must not release the reservation implicitly"
    );
}

#[test]
fn only_text_errors_are_retryable() {
    for code in [
        "pairing.invalid_text",
        "pairing.peer_mismatch",
        "pairing.conflict",
        "pairing.code_mismatch",
    ] {
        assert!(is_retryable_reply_error(&UiError::new(
            code, "pairing", "x", None
        )));
    }
    for code in [
        "pairing.no_active_session",
        "pairing.already_connected",
        "pairing.not_ready",
        "ipc.pipe",
    ] {
        assert!(!is_retryable_reply_error(&UiError::new(
            code, "pairing", "x", None
        )));
    }
}

#[test]
fn add_member_method_and_reserve_mode_are_explicit_and_never_defaulted() {
    assert_eq!(
        AddMemberMethod::parse("invite").unwrap(),
        AddMemberMethod::InviteNew
    );
    assert_eq!(
        AddMemberMethod::parse("paste_invite").unwrap(),
        AddMemberMethod::PasteInvite
    );
    assert_eq!(
        AddMemberMethod::parse("").unwrap_err().code,
        "pairing.invalid_method"
    );
    assert_eq!(
        AddMemberMethod::parse("Invite").unwrap_err().code,
        "pairing.invalid_method"
    );
    assert_eq!(parse_reserve_mode("bare").unwrap(), ReserveMode::Bare);
    assert_eq!(parse_reserve_mode("new").unwrap(), ReserveMode::New);
    assert_eq!(
        parse_reserve_mode("").unwrap_err().code,
        "pairing.invalid_reserve_mode"
    );
}
