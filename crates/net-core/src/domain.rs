//! Runtime domain types shared by the actor, CLI and future frontends.
//!
//! Every type here is serializable and free of SDK/QUIC types (SPEC §6.2).

use serde::{Deserialize, Serialize};

use crate::config::VirtualIp;
use crate::connection_intent::ConnectionIntent;
use crate::error::NetError;
use crate::reservation::ReservationState;

pub use crate::link::LinkStats;

/// Per-peer session state machine (SPEC §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// No session; a fresh `Pair` may start one.
    Idle,
    /// Manual pairing is in progress.
    Pairing,
    /// Pairing succeeded; the authenticated transport is being established.
    Connecting,
    /// Authenticated link is up and DATAGRAM is available.
    Connected,
    /// The managed link lost its path and is retrying.
    Reconnecting,
    /// Terminal failure for this peer until the user pairs again.
    Failed,
    /// The session was closed by the user or engine shutdown.
    Closed,
}

impl SessionState {
    /// Whether this state still owns an active session that must be
    /// disconnected explicitly (ticket 042).
    ///
    /// This is the bare-`disconnect` list and the `Disconnect`/`DisconnectAll`
    /// guard. `Failed` is terminal but still owns a session record, so it is
    /// included; `Pairing` is not an active connected session.
    pub fn is_active_session(self) -> bool {
        matches!(
            self,
            SessionState::Connecting
                | SessionState::Connected
                | SessionState::Reconnecting
                | SessionState::Failed
        )
    }

    /// Whether a bare `invite` may start a fresh session for this address
    /// (ticket 042).
    ///
    /// Only `Idle`, `Closed` and `Failed` are re-invitable. `Pairing` is
    /// already in progress and the remaining states own an active session.
    pub fn is_invite_available(self) -> bool {
        matches!(
            self,
            SessionState::Idle | SessionState::Closed | SessionState::Failed
        )
    }

    /// Whether `Disconnect` can act on this state (SPEC §6.4).
    ///
    /// Same set as [`Self::is_active_session`]: a `Failed` peer must be
    /// disconnectable to reach `Closed`; `Idle` has nothing to disconnect.
    pub fn is_disconnectable(self) -> bool {
        self.is_active_session()
    }

    /// Whether the legacy `Command::CreateNewInvite` compatibility path may
    /// resolve this state.
    ///
    /// The old path predates the read-only candidate query and keeps its
    /// "regenerate an in-progress INVITE" semantics, so it additionally allows
    /// `Pairing`. The current CLI never uses this classification (ticket 042).
    pub fn is_legacy_invite_available(self) -> bool {
        self.is_invite_available() || self == SessionState::Pairing
    }
}

/// How a peer session was established (ticket 021, SPEC §9.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingOrigin {
    /// The user exchanged INVITE/REPLY and checked the comparison code.
    #[default]
    Manual,
    /// An already authenticated peer introduced the two sides; the
    /// comparison code was auto-accepted, so security rests on the introducer.
    Introduced,
}

/// Why a peer gracefully left an authenticated session (ticket 040).
///
/// Carried by `ControlBody::GoingAway`. It is a best-effort notification, not
/// an authentication signal: receiving it only closes the sender's session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoingAwayReason {
    /// The sender's engine is shutting down normally.
    #[default]
    Shutdown,
    /// The user explicitly disconnected this peer.
    Disconnect,
    /// The peer's session ended with the SDK's application close code 0, but
    /// no `GoingAway` was observed.
    ///
    /// This is only produced locally as the close-code fallback (ticket 045).
    /// The close code cannot distinguish a normal shutdown from an explicit
    /// disconnect, so the CLI must not report either one as fact. This variant
    /// is never sent on the control wire.
    RemoteClosed,
}

impl GoingAwayReason {
    /// Stable lowercase name used by logs and JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            GoingAwayReason::Shutdown => "shutdown",
            GoingAwayReason::Disconnect => "disconnect",
            GoingAwayReason::RemoteClosed => "remote_closed",
        }
    }
}

/// Whole-engine state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    /// Engine is starting; no data plane yet.
    Starting,
    /// Engine is running and accepts commands.
    Running,
    /// Engine is shutting down.
    Stopping,
    /// Engine has stopped.
    Stopped,
}

impl EngineState {
    /// Stable lowercase name used by the CLI and JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            EngineState::Starting => "starting",
            EngineState::Running => "running",
            EngineState::Stopping => "stopping",
            EngineState::Stopped => "stopped",
        }
    }
}

/// Commands accepted by the core actor (SPEC §6.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Start the engine and data plane.
    Start,
    /// Stop the engine and clean up resources.
    Stop,
    /// Drive the manual pairing flow for one peer.
    Pair {
        /// Peer being paired with.
        peer: VirtualIp,
        /// Pairing step.
        action: PairAction,
    },
    /// Bare `invite`: reuse the sole active local `Acknowledged` reservation
    /// and generate the connection-stage INVITE (ticket 034). No address is
    /// allocated; several active reservations require an explicit `invite
    /// <IP>`.
    CreateNewInvite,
    /// Cancel an in-flight pairing for one peer.
    CancelPairing {
        /// Peer whose pairing is cancelled.
        peer: VirtualIp,
    },
    /// Config-stage address reservation: allocate the next free address,
    /// generate the short `p2pjoin1:` credential, persist `Offered` and
    /// broadcast it. This is **not** a connection-stage SDK INVITE.
    ///
    /// Bare `reserve` refuses when this node already owns an active local
    /// reservation; [`Command::ReserveNew`] is the explicit opt-in (ticket 036).
    Reserve,
    /// Explicit `reserve new`: allocate a further address even when this node
    /// already owns an active local reservation (ticket 036).
    ReserveNew,
    ReserveAt {
        peer: VirtualIp,
    },
    RevokeInvitation {
        peer: VirtualIp,
        epoch: u64,
    },
    ReserveAccept {
        receipt: String,
    },
    /// Acknowledge a returned `p2pack1:` receipt; advances the owner's
    /// reservation to `Acknowledged`. No roster/peer change.
    ReserveAck {
        /// Short receipt text pasted by the inviter.
        receipt: String,
    },
    /// Owner explicitly releases its reservation for `peer`; persists
    /// `Released` and broadcasts it. There is no automatic expiry.
    ReserveCancel {
        /// Address to release.
        peer: VirtualIp,
    },
    /// Member explicitly removes an orphan remote reservation. Local only,
    /// never broadcast.
    ReserveForget {
        /// Original inviter that owns the remote reservation.
        inviter: VirtualIp,
        /// Assigned address to forget.
        peer: VirtualIp,
    },
    /// Set or clear the local display name of a configured peer (ticket 041).
    ///
    /// The name is a local alias only: it is persisted as `[[peers]] label`,
    /// never broadcast, and never used for identity, trust, routing, address
    /// allocation or membership. `label: None` clears it so a later roster may
    /// learn the peer's hostname again.
    RenamePeer {
        /// Configured peer to rename.
        peer: VirtualIp,
        /// New sanitized name, or `None` to clear the label.
        #[serde(default)]
        label: Option<String>,
    },
    /// Close one peer session, leaving the TUN and other peers untouched.
    Disconnect {
        /// Peer to disconnect.
        peer: VirtualIp,
    },
    /// Close every peer session, keeping the engine and TUN alive.
    DisconnectAll,
    /// Set or change the local connection intent for a member (ticket 23).
    ///
    /// The three intents control game data and direct control separately
    /// (SPEC §18.14): `Disconnected` stops game data both ways but keeps the
    /// restricted control channel for public-change sync; `Detached` also
    /// closes direct control; `Banned` persistently refuses the connection
    /// until [`Command::ClearConnectionIntent`] explicitly lifts it.
    SetConnectionIntent {
        /// Peer whose connection intent is set.
        peer: VirtualIp,
        /// The intent to apply.
        intent: ConnectionIntent,
    },
    /// Explicitly lift the local connection intent for a member (ticket 23):
    /// consent to resume after a disconnect/detach and remove a ban.
    ClearConnectionIntent {
        /// Peer whose connection intent is cleared.
        peer: VirtualIp,
    },
    /// Ask the engine for a status snapshot.
    QueryStatus,
    /// Read-only `invite` candidate query (ticket 038).
    ///
    /// The actor resolves the same candidates a bare `invite` would use:
    /// active local `Acknowledged` reservations when any exist, otherwise the
    /// configured peers. It never allocates, writes a file or starts a session.
    QueryInviteCandidates,
}

/// Where an `invite` candidate comes from (ticket 038).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteCandidateKind {
    /// An active local `Acknowledged` reservation; the address is not a
    /// persisted peer yet.
    Reservation,
    /// A peer already present in `config.peers`, including connected ones.
    ConfiguredPeer,
}

/// One address a bare `invite` may reuse (ticket 038).
///
/// Read-only: it carries no credential or SDK INVITE text. The CLI displays
/// and selects from these values, then asks the actor to start the pairing via
/// `Pair { peer, CreateInvite }` so the choice is revalidated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteCandidate {
    /// Reusable virtual address.
    pub peer: VirtualIp,
    /// Reservation or persisted configured peer.
    pub kind: InviteCandidateKind,
    /// Reservation state when `kind` is `reservation`; omitted otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation: Option<ReservationState>,
    /// Current session state for this address.
    pub session: SessionState,
    /// Display name from `PeerConfig.label`; omitted when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One step of the manual pairing flow (SPEC §9.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PairAction {
    /// Generate this side's INVITE text.
    CreateInvite,
    /// Paste the remote side's INVITE text.
    JoinInvite {
        /// Remote INVITE text.
        invite: String,
    },
    /// Paste the remote side's REPLY text.
    SubmitReply {
        /// Remote REPLY text.
        reply: String,
    },
    /// Accept or reject the displayed comparison code.
    Confirm {
        /// Whether the comparison code matched.
        accept: bool,
    },
}

/// Text the user must exchange out of band during pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairingPrompt {
    /// INVITE text to hand to the remote side.
    Invite {
        /// Peer being paired with.
        peer: VirtualIp,
        /// INVITE text.
        text: String,
    },
    /// REPLY text to hand back to the pairing creator.
    Reply {
        /// Peer being paired with.
        peer: VirtualIp,
        /// REPLY text.
        text: String,
    },
    /// Locally computed comparison code.
    ///
    /// Manual pairing auto-confirms it without a human SAS prompt; it is
    /// carried in the event stream only for diagnostics/compatibility.
    ComparisonCode {
        /// Peer being paired with.
        peer: VirtualIp,
        /// Comparison code.
        code: String,
    },
}

/// A human-facing log record carried through the event stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRecord {
    /// Log level name (`error`, `warn`, `info`, `debug`).
    pub level: String,
    /// Message text (already redacted by the producer).
    pub message: String,
    /// Related peer, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer: Option<VirtualIp>,
}

/// Events broadcast by the core actor (SPEC §6.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    /// Engine lifecycle transition.
    EngineState(EngineState),
    /// Peer session transition.
    PeerState {
        /// Peer whose state changed.
        peer: VirtualIp,
        /// New state.
        state: SessionState,
    },
    /// Pairing text or comparison code for the user.
    PairingPrompt(PairingPrompt),
    /// An introduced pairing flow started.
    IntroductionStarted {
        /// Peer being introduced.
        peer: VirtualIp,
        /// Authenticated peer relaying the pairing signalling.
        introducer: VirtualIp,
        /// Session correlation id (SPEC §6.2/§10.2).
        #[serde(default)]
        session_id: String,
    },
    /// An introduced pairing established a direct link.
    IntroductionSucceeded {
        /// Peer that became directly connected.
        peer: VirtualIp,
        /// Authenticated peer that relayed the pairing signalling.
        introducer: VirtualIp,
        /// Session correlation id (SPEC §6.2/§10.2).
        #[serde(default)]
        session_id: String,
    },
    /// An introduced pairing failed; a later roster/connection event may retry.
    IntroductionFailed {
        /// Peer being introduced.
        peer: VirtualIp,
        /// Authenticated peer that was asked to relay the signalling.
        introducer: VirtualIp,
        /// Session correlation id (SPEC §6.2/§10.2).
        #[serde(default)]
        session_id: String,
        /// Failure reason.
        error: NetError,
    },
    /// Periodic per-peer link statistics.
    LinkStats {
        /// Peer the statistics belong to.
        peer: VirtualIp,
        /// Current counters.
        stats: LinkStats,
    },
    /// Config-stage short join credential generated by `reserve`.
    ///
    /// The text is printed once and never logged; only the CLI that asked for
    /// it sees this event.
    JoinCredential {
        /// Owner/inviter.
        inviter: VirtualIp,
        /// Address assigned to the joiner.
        assigned: VirtualIp,
        /// `p2pjoin1:` text.
        credential: String,
    },
    /// A peer gracefully left and its session was closed automatically
    /// (tickets 040/045).
    ///
    /// Emitted for a valid authenticated `GoingAway`, or when the engine sees
    /// the peer's SDK session end with the graceful application close code 0
    /// (the notification was lost). A crashed or unreachable peer still
    /// follows the `Reconnecting` path.
    PeerLeft {
        /// Peer that left.
        peer: VirtualIp,
        /// Why it left.
        reason: GoingAwayReason,
    },
    /// A peer session reached a terminal failure in the data-plane engine
    /// (ticket 050).
    ///
    /// Emitted next to the matching `PeerState { Failed }` and before the
    /// generic [`Self::Error`] log event. It lets the actor record the specific
    /// reason (for example [`crate::error::TransportError::ReconnectExhausted`])
    /// in `status`, without turning it into a fabricated `PeerLeft`: a terminal
    /// failure means "stop retrying until the user re-pairs", not "the peer
    /// deliberately left".
    PeerFailure {
        /// Peer whose session failed.
        peer: VirtualIp,
        /// Terminal failure reason.
        error: NetError,
    },
    /// A reservation changed state or was merged from a peer.
    ReservationState {
        /// Owner/inviter.
        inviter: VirtualIp,
        /// Assigned address.
        assigned: VirtualIp,
        /// New reservation state.
        state: ReservationState,
        /// Whether this node owns the reservation.
        owner: bool,
        /// Whether the change was written to `reservations.toml`.
        persisted: bool,
    },
    /// Two independent reservations claimed one address; the deterministic
    /// loser was released.
    ReservationConflict {
        /// Contested address.
        assigned: VirtualIp,
        /// Owner of the released reservation.
        inviter: VirtualIp,
        /// Inviter whose reservation won.
        winner: VirtualIp,
        /// Whether the released reservation was local (its joiner must
        /// reconfigure).
        local_lost: bool,
    },
    /// An error worth surfacing.
    Error(NetError),
    /// A log record.
    Log(LogRecord),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::TransportError;
    use serde_json::json;

    fn ip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid test ip")
    }

    #[test]
    fn peer_state_event_json_fields_are_stable() {
        let event = Event::PeerState {
            peer: ip("10.77.0.2"),
            state: SessionState::Connected,
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({"PeerState": {"peer": "10.77.0.2", "state": "connected"}})
        );
    }

    #[test]
    fn engine_state_event_json_fields_are_stable() {
        let event = Event::EngineState(EngineState::Running);
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({"EngineState": "running"})
        );
    }

    #[test]
    fn error_event_json_fields_are_stable() {
        let event = Event::Error(NetError::Transport(TransportError::NoDirectPath));
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({"Error": {"transport": "no_direct_path"}})
        );
    }

    #[test]
    fn link_stats_event_json_fields_are_stable() {
        let event = Event::LinkStats {
            peer: ip("10.77.0.2"),
            stats: LinkStats {
                generation: 3,
                sent_packets: 10,
                sent_bytes: 500,
                received_packets: 9,
                received_bytes: 450,
                drop_queue_full: 1,
                drop_too_large: 2,
                drop_invalid: 5,
                drop_reconnecting: 4,
                effective_mtu: 1160,
                rtt_ms: Some(6),
            },
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({"LinkStats": {
                "peer": "10.77.0.2",
                "stats": {
                    "generation": 3,
                    "sent_packets": 10,
                    "sent_bytes": 500,
                    "received_packets": 9,
                    "received_bytes": 450,
                    "drop_queue_full": 1,
                    "drop_too_large": 2,
                    "drop_invalid": 5,
                    "drop_reconnecting": 4,
                    "effective_mtu": 1160,
                    "rtt_ms": 6
                }
            }})
        );
    }

    #[test]
    fn introduction_event_json_fields_are_stable() {
        let event = Event::IntroductionSucceeded {
            peer: ip("10.77.0.3"),
            introducer: ip("10.77.0.2"),
            session_id: "s-1".to_string(),
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({"IntroductionSucceeded": {
                "peer": "10.77.0.3",
                "introducer": "10.77.0.2",
                "session_id": "s-1"
            }})
        );

        let event = Event::IntroductionFailed {
            peer: ip("10.77.0.3"),
            introducer: ip("10.77.0.2"),
            session_id: "s-1".to_string(),
            error: NetError::Transport(TransportError::NoDirectPath),
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({"IntroductionFailed": {
                "peer": "10.77.0.3",
                "introducer": "10.77.0.2",
                "session_id": "s-1",
                "error": {"transport": "no_direct_path"}
            }})
        );
        assert_eq!(
            serde_json::from_value::<Event>(serde_json::to_value(event).unwrap()).unwrap(),
            Event::IntroductionFailed {
                peer: ip("10.77.0.3"),
                introducer: ip("10.77.0.2"),
                session_id: "s-1".to_string(),
                error: NetError::Transport(TransportError::NoDirectPath),
            }
        );
    }

    #[test]
    fn old_introduction_events_without_session_id_still_deserialize() {
        // Events written before ticket 021 rc.3 review added `session_id` must
        // keep decoding (JSON/CLI compatibility).
        let started: Event = serde_json::from_value(json!({
            "IntroductionStarted": {"peer": "10.77.0.3", "introducer": "10.77.0.2"}
        }))
        .expect("old started event decodes");
        assert_eq!(
            started,
            Event::IntroductionStarted {
                peer: ip("10.77.0.3"),
                introducer: ip("10.77.0.2"),
                session_id: String::new(),
            }
        );

        let failed: Event = serde_json::from_value(json!({
            "IntroductionFailed": {
                "peer": "10.77.0.3",
                "introducer": "10.77.0.2",
                "error": {"transport": "no_direct_path"}
            }
        }))
        .expect("old failed event decodes");
        assert_eq!(
            failed,
            Event::IntroductionFailed {
                peer: ip("10.77.0.3"),
                introducer: ip("10.77.0.2"),
                session_id: String::new(),
                error: NetError::Transport(TransportError::NoDirectPath),
            }
        );
    }

    #[test]
    fn going_away_reason_defaults_to_shutdown_and_serializes_snake_case() {
        assert_eq!(GoingAwayReason::default(), GoingAwayReason::Shutdown);
        assert_eq!(
            serde_json::to_value(GoingAwayReason::Shutdown).unwrap(),
            json!("shutdown")
        );
        assert_eq!(
            serde_json::to_value(GoingAwayReason::Disconnect).unwrap(),
            json!("disconnect")
        );
        assert_eq!(
            serde_json::to_value(GoingAwayReason::RemoteClosed).unwrap(),
            json!("remote_closed")
        );
        assert_eq!(GoingAwayReason::Shutdown.as_str(), "shutdown");
        assert_eq!(GoingAwayReason::Disconnect.as_str(), "disconnect");
        assert_eq!(GoingAwayReason::RemoteClosed.as_str(), "remote_closed");
    }

    #[test]
    fn peer_left_event_json_is_stable_and_roundtrips() {
        for (reason, expected) in [
            (GoingAwayReason::Shutdown, "shutdown"),
            (GoingAwayReason::Disconnect, "disconnect"),
            (GoingAwayReason::RemoteClosed, "remote_closed"),
        ] {
            let event = Event::PeerLeft {
                peer: ip("10.77.0.2"),
                reason,
            };
            let value = serde_json::to_value(&event).unwrap();
            assert_eq!(
                value,
                json!({"PeerLeft": {"peer": "10.77.0.2", "reason": expected}})
            );
            assert_eq!(
                serde_json::from_value::<Event>(value).expect("peer-left event decodes"),
                event
            );
        }
    }

    #[test]
    fn pairing_origin_defaults_to_manual_and_serializes_snake_case() {
        assert_eq!(PairingOrigin::default(), PairingOrigin::Manual);
        assert_eq!(
            serde_json::to_value(PairingOrigin::Manual).unwrap(),
            json!("manual")
        );
        assert_eq!(
            serde_json::to_value(PairingOrigin::Introduced).unwrap(),
            json!("introduced")
        );
    }

    #[test]
    fn pairing_prompt_event_roundtrips() {
        let event = Event::PairingPrompt(PairingPrompt::ComparisonCode {
            peer: ip("10.77.0.2"),
            code: "123456".to_string(),
        });
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), event);
    }

    #[test]
    fn command_json_fields_are_stable() {
        let command = Command::Pair {
            peer: ip("10.77.0.2"),
            action: PairAction::Confirm { accept: true },
        };
        assert_eq!(
            serde_json::to_value(command).unwrap(),
            json!({
                "type": "pair",
                "peer": "10.77.0.2",
                "action": {"action": "confirm", "accept": true}
            })
        );
    }

    #[test]
    fn query_invite_candidates_command_is_stable_and_roundtrips() {
        let command = Command::QueryInviteCandidates;
        assert_eq!(
            serde_json::to_value(&command).unwrap(),
            json!({"type": "query_invite_candidates"})
        );
        let json = serde_json::to_string(&command).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), command);
    }

    #[test]
    fn invite_candidate_json_fields_are_stable() {
        let reservation = InviteCandidate {
            peer: ip("10.77.0.2"),
            kind: InviteCandidateKind::Reservation,
            reservation: Some(ReservationState::Acknowledged),
            session: SessionState::Idle,
            label: Some("fedora-vm".to_string()),
        };
        assert_eq!(
            serde_json::to_value(&reservation).unwrap(),
            json!({
                "peer": "10.77.0.2",
                "kind": "reservation",
                "reservation": "acknowledged",
                "session": "idle",
                "label": "fedora-vm"
            })
        );

        let configured = InviteCandidate {
            peer: ip("10.77.0.3"),
            kind: InviteCandidateKind::ConfiguredPeer,
            reservation: None,
            session: SessionState::Connected,
            label: None,
        };
        assert_eq!(
            serde_json::to_value(&configured).unwrap(),
            json!({
                "peer": "10.77.0.3",
                "kind": "configured_peer",
                "session": "connected"
            })
        );
    }

    #[test]
    fn rename_peer_command_is_stable_and_roundtrips() {
        let command = Command::RenamePeer {
            peer: ip("10.77.0.2"),
            label: Some("老王".to_string()),
        };
        assert_eq!(
            serde_json::to_value(&command).unwrap(),
            json!({
                "type": "rename_peer",
                "peer": "10.77.0.2",
                "label": "老王"
            })
        );
        let json = serde_json::to_string(&command).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), command);

        // `--clear` is an omitted/null label and stays decodable.
        let clear = Command::RenamePeer {
            peer: ip("10.77.0.2"),
            label: None,
        };
        let json = serde_json::to_string(&clear).unwrap();
        assert_eq!(serde_json::from_str::<Command>(&json).unwrap(), clear);
        let without_label: Command =
            serde_json::from_value(json!({"type": "rename_peer", "peer": "10.77.0.2"})).unwrap();
        assert_eq!(without_label, clear);
    }

    #[test]
    fn commands_roundtrip() {
        let commands = vec![
            Command::Start,
            Command::Stop,
            Command::CancelPairing {
                peer: ip("10.77.0.2"),
            },
            Command::RenamePeer {
                peer: ip("10.77.0.2"),
                label: Some("老王".to_string()),
            },
            Command::RenamePeer {
                peer: ip("10.77.0.2"),
                label: None,
            },
            Command::Disconnect {
                peer: ip("10.77.0.2"),
            },
            Command::DisconnectAll,
            Command::SetConnectionIntent {
                peer: ip("10.77.0.2"),
                intent: ConnectionIntent::Disconnected,
            },
            Command::SetConnectionIntent {
                peer: ip("10.77.0.2"),
                intent: ConnectionIntent::Detached,
            },
            Command::SetConnectionIntent {
                peer: ip("10.77.0.2"),
                intent: ConnectionIntent::Banned,
            },
            Command::ClearConnectionIntent {
                peer: ip("10.77.0.2"),
            },
            Command::QueryStatus,
            Command::QueryInviteCandidates,
            Command::Reserve,
            Command::ReserveNew,
            Command::ReserveAck {
                receipt: "p2pack1:xxx".to_string(),
            },
            Command::ReserveCancel {
                peer: ip("10.77.0.3"),
            },
            Command::ReserveForget {
                inviter: ip("10.77.0.1"),
                peer: ip("10.77.0.3"),
            },
            Command::Pair {
                peer: ip("10.77.0.2"),
                action: PairAction::JoinInvite {
                    invite: "p2pnet1:xxx".to_string(),
                },
            },
        ];
        for command in commands {
            let json = serde_json::to_string(&command).unwrap();
            assert_eq!(
                serde_json::from_str::<Command>(&json).unwrap(),
                command,
                "roundtrip failed for {json}"
            );
        }
    }

    #[test]
    fn session_state_availability_classification_is_single_sourced() {
        use SessionState::*;
        let all = [
            Idle,
            Pairing,
            Connecting,
            Connected,
            Reconnecting,
            Failed,
            Closed,
        ];

        // Bare `disconnect` and the actor's Disconnect guard.
        let active: Vec<SessionState> = all
            .iter()
            .copied()
            .filter(|s| s.is_active_session())
            .collect();
        assert_eq!(active, vec![Connecting, Connected, Reconnecting, Failed]);
        for state in [Connecting, Connected, Reconnecting, Failed] {
            assert!(state.is_disconnectable(), "{state:?} is disconnectable");
        }
        for state in [Idle, Pairing, Closed] {
            assert!(
                !state.is_disconnectable(),
                "{state:?} is not disconnectable"
            );
        }

        // Bare `invite` candidates exclude Pairing and active sessions.
        let invitable: Vec<SessionState> = all
            .iter()
            .copied()
            .filter(|s| s.is_invite_available())
            .collect();
        assert_eq!(invitable, vec![Idle, Failed, Closed]);

        // The retained legacy compatibility path may supersede `Pairing`.
        let legacy: Vec<SessionState> = all
            .iter()
            .copied()
            .filter(|s| s.is_legacy_invite_available())
            .collect();
        assert_eq!(legacy, vec![Idle, Pairing, Failed, Closed]);
    }
}
