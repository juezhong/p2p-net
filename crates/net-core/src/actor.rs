//! Serializing engine actor (SPEC §6.2, §6.4 and §9).
//!
//! One task owns the [`DataPlaneHandle`] and the per-peer session table. It
//! consumes [`Command`]s serially, broadcasts [`Event`]s and never blocks on
//! slow SDK work: pairing creation, transport connection and DATAGRAM link
//! creation run in child tasks and report back through an internal channel.
//!
//! The actor enforces the v0.1 pairing rules: one pairing per peer at a time
//! (a new request supersedes the previous one), no application-level pairing
//! or connection timeout, and a `Connected` session only after the link
//! reports a usable DATAGRAM size.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::assisted::{
    classify, coordinator_candidates, pair_role, verify_peer_identity, AssistedPath, OnlineMember,
    PairRole, Reachability,
};
use crate::config::{load_config, NetworkConfig, PeerConfig, VirtualIp};
use crate::config_init::derive_self_ip;
use crate::config_store::{write_peers_atomic, Owner};
use crate::connection_intent::{ConnectionIntent, IntentStore, MemberIntentState};
#[cfg(all(unix, feature = "control-socket"))]
use crate::control::{ControlHandler, ControlRequest, ControlResponse};
use crate::credential::{JoinNonce, JoinReceipt};
use crate::domain::{
    Command, EngineState, Event, GoingAwayReason, InviteCandidate, InviteCandidateKind, PairAction,
    PairingOrigin, PairingPrompt, SessionState,
};
use crate::embedded::{ConfigStore, EngineSnapshot};
use crate::engine::DataPlaneHandle;
use crate::error::{ConfigError, NetError, PairingError, TransportError};
use crate::event::{EventEmitter, SequencedEvent};
use crate::introduction::{
    is_deterministic_creator, validate_address_reservation, validate_pair_offer, ControlBody,
    ControlDedup, ControlMessage, ControlTransport, ValidatedPairOffer,
};
use crate::link::{LinkStats, PacketLink};
use crate::member_identity::{MemberDirectory, MemberId, MembershipPolicy, PublicMember};
use crate::pairing::{address_mismatch_message, decode_envelope, Pairing};
use crate::reservation::{
    allocate_offered_for, bare_reserve_refusal, reservation_path_for, reservation_write_hint,
    Reservation, ReservationBook, ReservationError, ReservationKey, ReservationState, ReserveMode,
    DEFAULT_TTL,
};
use crate::roster;
use crate::sdk_link::transport_tuning;
use crate::util::catch_panic;

/// Capacity of the actor command channel.
const COMMAND_CHANNEL_CAPACITY: usize = 32;
/// Maximum automatic introduction attempts per target between success/failure.
const MAX_INTRODUCTIONS: u32 = 3;
/// Base retry delay after a failed introduction (grows linearly, capped).
const INTRODUCTION_BACKOFF: Duration = Duration::from_millis(250);
/// Per-peer cap for delivering a `GoingAway` notice (ticket 040).
///
/// This bounds only the best-effort shutdown/disconnect flush; it is not an
/// application-level connection or pairing timeout.
const GOING_AWAY_PER_PEER_TIMEOUT: Duration = Duration::from_millis(500);
/// Overall cap for one best-effort `GoingAway` burst (ticket 040).
const GOING_AWAY_TOTAL_TIMEOUT: Duration = Duration::from_millis(2000);
/// Short bounded window after the last `GoingAway` write, inside the overall
/// budget, so the quinn driver can put the stream data on the wire before the
/// link is torn down. This is a delivery window, not an application timeout
/// (ticket 045).
const GOING_AWAY_FLUSH_WINDOW: Duration = Duration::from_millis(150);

/// Current Unix time in seconds, used only for the reservation audit field.
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Random identifier of this engine instance, embedded in every control
/// `msg_id` (ticket 044).
///
/// Message counters reset on every process start, so an id such as
/// `"{virtual_ip}-{counter}"` would repeat across restarts and be rejected as
/// a replay by peers that still remember the previous session. Sixteen random
/// bytes from the OS CSPRNG (`/dev/urandom` on Unix, `BCryptGenRandom` on
/// Windows, the same dependency-free source used for join nonces) keep ids
/// unique per engine instance; `msg_id` remains an opaque string and the
/// control protocol version stays 1.
fn random_instance_id() -> String {
    let mut bytes = [0u8; 16];
    if crate::util::fill_os_random(&mut bytes).is_err() {
        // Defensive fallback only (OS randomness unavailable): mix several
        // restart-changing sources, never just a pid or a timestamp. Unlike
        // join nonces this id is not a secret and must not block startup.
        static FALLBACK_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let sequence = u128::from(FALLBACK_SEQUENCE.fetch_add(1, Ordering::Relaxed));
        let pid = u128::from(std::process::id());
        let mixed =
            nanos ^ pid.wrapping_shl(64) ^ sequence.wrapping_shl(96) ^ nanos.rotate_left(29);
        bytes.copy_from_slice(&mixed.to_be_bytes());
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// One in-flight pairing session, abstracted so tests can replace the SDK.
///
/// Production uses [`Pairing`]; the actor only sees envelope text, the
/// comparison code and the resulting [`PacketLink`].
#[async_trait]
pub(crate) trait PairingFlow: Send + Sync {
    /// Submit the remote REPLY; returns the comparison code when ready.
    fn submit_reply(&mut self, reply: &str) -> Result<Option<String>, NetError>;

    /// Current comparison code, if both sides are ready.
    fn comparison_code(&self) -> Option<&str>;

    /// Record the comparison-code decision.
    fn confirm(&mut self) -> Result<(), NetError>;

    /// Establish the authenticated transport and wrap it as a packet link.
    async fn connect(self: Box<Self>) -> Result<Box<dyn PacketLink>, NetError>;
}

/// Creates pairing flows and their out-of-band text.
#[async_trait]
pub(crate) trait PairingBackend: Send + Sync {
    /// Creator side. `roster` is the connection-stage address book (ticket
    /// 034); it never carries a recommended configuration address.
    async fn create(
        &self,
        peer: VirtualIp,
        self_ip: VirtualIp,
        roster: Vec<VirtualIp>,
        origin: PairingOrigin,
    ) -> Result<(Box<dyn PairingFlow>, String), NetError>;

    /// Joiner side.
    async fn join(
        &self,
        invite: &str,
        peer: VirtualIp,
        self_ip: VirtualIp,
    ) -> Result<(Box<dyn PairingFlow>, String), NetError>;
}

/// Production backend wrapping [`Pairing`] and [`QuicDatagramLink`].
struct SdkPairingBackend;

#[async_trait]
impl PairingBackend for SdkPairingBackend {
    async fn create(
        &self,
        peer: VirtualIp,
        self_ip: VirtualIp,
        roster: Vec<VirtualIp>,
        origin: PairingOrigin,
    ) -> Result<(Box<dyn PairingFlow>, String), NetError> {
        let (pairing, text) = Pairing::create_for_origin(peer, self_ip, roster, origin).await?;
        Ok((Box::new(pairing), text))
    }

    async fn join(
        &self,
        invite: &str,
        peer: VirtualIp,
        self_ip: VirtualIp,
    ) -> Result<(Box<dyn PairingFlow>, String), NetError> {
        let (pairing, text) = Pairing::join(invite, peer, self_ip).await?;
        Ok((Box::new(pairing), text))
    }
}

#[async_trait]
impl PairingFlow for Pairing {
    fn submit_reply(&mut self, reply: &str) -> Result<Option<String>, NetError> {
        Pairing::submit_reply(self, reply)?;
        Ok(self.comparison_code().map(str::to_owned))
    }

    fn comparison_code(&self) -> Option<&str> {
        Pairing::comparison_code(self)
    }

    fn confirm(&mut self) -> Result<(), NetError> {
        Pairing::confirm(self)
    }

    async fn connect(self: Box<Self>) -> Result<Box<dyn PacketLink>, NetError> {
        let tuning = transport_tuning();
        let transport = Pairing::connect(*self, tuning.clone()).await?;
        let link = crate::sdk_link::QuicDatagramLink::new(&transport, &tuning).await?;
        Ok(Box::new(link) as Box<dyn PacketLink>)
    }
}

/// Status of one configured peer in a [`StatusSnapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerStatus {
    /// Peer virtual IP.
    pub peer: VirtualIp,
    /// Current session state.
    pub state: SessionState,
    /// Link generation, when a link exists.
    pub generation: Option<u64>,
    /// Current link round-trip time in milliseconds, when a link exists.
    pub rtt_ms: Option<f64>,
    /// Per-link counters and effective MTU; zeroed when no link exists.
    pub stats: LinkStats,
    /// Whether this session was manual or introduced (ticket 021).
    #[serde(default, skip_serializing_if = "is_manual_origin")]
    pub origin: PairingOrigin,
    /// Introducer when `origin` is introduced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub introduced_by: Option<VirtualIp>,
    /// Whether an authenticated control stream is available for this peer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub control_available: bool,
    /// Display-only name learned from the peer or set as a label (ticket 039).
    ///
    /// Never an identity: names may collide and are never used for trust,
    /// routing, address allocation or membership. Omitted from JSON when
    /// absent so old snapshots stay byte-for-byte stable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Most recent graceful-leave reason received from this peer (tickets
    /// 040/045).
    ///
    /// Set by a valid authenticated `GoingAway`, or by the engine's graceful
    /// close-code fallback; cleared by a local disconnect, a new pairing or a
    /// successful reconnect. Omitted from JSON when absent so old snapshots
    /// stay byte-for-byte stable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_left: Option<GoingAwayReason>,
    /// Specific terminal engine failure for a `Failed` peer (ticket 050).
    ///
    /// For example `Transport(ReconnectExhausted)` means the bootstrap was
    /// lost and the 60-second terminal window expired without recovery. This
    /// is not a graceful leave: the peer may be unreachable or restarted and
    /// needs a manual re-pair. Cleared by a new pairing, a successful
    /// connection/reconnection, or a local disconnect; omitted from JSON when
    /// absent so old snapshots stay byte-for-byte stable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<NetError>,
    /// The local connection intent applied to this member (ticket 23).
    ///
    /// `Disconnected` stops game data but keeps control; `Detached` also
    /// closes direct control; `Banned` persistently refuses the connection.
    /// Omitted from JSON when absent so old snapshots stay byte-for-byte
    /// stable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<ConnectionIntent>,
}

fn is_manual_origin(origin: &PairingOrigin) -> bool {
    *origin == PairingOrigin::Manual
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Whether an explicit display name is really an IP literal (ticket 041).
///
/// Names and addresses are different inputs. Rejecting IP-shaped names keeps
/// `disconnect <target>` unambiguous: the IP branch always wins, so a name
/// such as `10.77.0.9` could never be typed. Dashed IPv4-ish values that do
/// not parse are still rejected to avoid near-miss aliases.
fn looks_like_ip_address(name: &str) -> bool {
    if name.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    name.contains('.')
        && name
            .chars()
            .all(|character| character.is_ascii_digit() || character == '.')
}

/// One config-stage address reservation shown by `status`/`peers`
/// (ticket 033).
///
/// A reservation exists before the joiner connects. It is not a configured
/// peer: `status`/`peers` list it separately so an address that has merely been
/// handed out in a credential is never mistaken for a persisted member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservationStatus {
    #[serde(default)]
    pub epoch: u64,
    /// Assigned virtual IP (kept first for display compatibility).
    pub peer: VirtualIp,
    /// Owner/inviter that generated the reservation.
    pub inviter: VirtualIp,
    /// Persistent reservation state (`offered`/`acknowledged`).
    pub state: ReservationState,
    /// Session state, if a connection-stage invite is also live.
    pub session: SessionState,
    /// Whether this node created the reservation.
    pub owner: bool,
    /// Whether the state was written to `reservations.toml`.
    pub persisted: bool,
    /// Whether an offline write is still waiting for the engine's first
    /// broadcast (ticket 035). Omitted from JSON while false so old snapshots
    /// stay byte-for-byte stable.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending_broadcast: bool,
}

/// Aggregate introduction activity for `status`/`doctor` (ticket 021).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IntroductionStatus {
    /// Introduction flows started as the deterministic creator or target.
    #[serde(default)]
    pub started: u64,
    /// Introduced pairings that reached `Connected`.
    #[serde(default)]
    pub succeeded: u64,
    /// Introduction flows that failed or were rejected.
    #[serde(default)]
    pub failed: u64,
    /// PairOffer/PairAnswer/PairCommit/PairReject messages forwarded one hop.
    #[serde(default)]
    pub forwarded: u64,
    /// Incoming control messages rejected by target validation or routing.
    #[serde(default)]
    pub rejected: u64,
    /// Replayed `(from, msg_id)` control messages dropped.
    #[serde(default)]
    pub replays: u64,
    /// Control frames rejected for size/framing/JSON errors.
    #[serde(default)]
    pub malformed: u64,
}

impl IntroductionStatus {
    fn is_empty(&self) -> bool {
        *self == IntroductionStatus::default()
    }
}

/// Point-in-time snapshot returned by `QueryStatus` (SPEC §6.2, §10.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    /// Whole-engine state.
    pub engine: EngineState,
    /// One entry per configured peer, in configuration order.
    pub peers: Vec<PeerStatus>,
    /// Peers that connected successfully but whose address-book write failed.
    ///
    /// They are still connected, so `status`/`peers` must not hide them; a
    /// later successful merge persists them. Omitted while empty so existing
    /// snapshots stay byte-for-byte stable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unpersisted_peers: Vec<VirtualIp>,
    /// Absolute path of the configuration file the engine loaded, if any.
    ///
    /// Attaching clients compare this with their requested path so two
    /// different configurations are never silently mixed. Omitted when the
    /// engine has no writable configuration path (old-output compatibility).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<PathBuf>,
    /// Temporary addresses reserved by invitations, sorted by address
    /// (ticket 027/033). Never confused with persisted peers. Pairing cancel,
    /// rejection, connection failure or engine exit does not release them;
    /// only an explicit reservation cancel/delete or deleting the
    /// reservation/config file does (ticket 031/033).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reservations: Vec<ReservationStatus>,
    /// Reservation store fault that currently blocks new allocation.
    ///
    /// A corrupt/unreadable `reservations.toml` is never treated as "no
    /// reservations" (ticket 033).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_error: Option<String>,
    /// Data-plane-wide count of packets whose destination is not in the
    /// address book (ticket 046).
    #[serde(default)]
    pub drop_unknown_address: u64,
    /// Data-plane-wide count of packets to a known peer address that has no
    /// active session (ticket 046).
    #[serde(default)]
    pub drop_peer_offline: u64,
    /// Data-plane-wide count of malformed packets (SPEC §5.3).
    #[serde(default)]
    pub drop_invalid: u64,
    /// Introduction counters; omitted while untouched so existing JSON stays
    /// byte-for-byte stable (ticket 021).
    #[serde(default, skip_serializing_if = "IntroductionStatus::is_empty")]
    pub introduction: IntroductionStatus,
}

/// Result of one [`ActorHandle::execute`] call.
#[derive(Debug, Clone, Default)]
pub struct CommandOutcome {
    /// Events produced by this command.
    pub events: Vec<Event>,
    /// Command failure; `None` means success.
    pub error: Option<NetError>,
    /// Status snapshot, only for `QueryStatus`.
    pub status: Option<StatusSnapshot>,
    /// Read-only candidates, only for `QueryInviteCandidates` (ticket 038).
    pub invite_candidates: Option<Vec<InviteCandidate>>,
}

impl CommandOutcome {
    fn success(events: Vec<Event>) -> Self {
        Self {
            events,
            error: None,
            status: None,
            invite_candidates: None,
        }
    }

    fn failure(error: NetError) -> Self {
        Self {
            events: Vec::new(),
            error: Some(error),
            status: None,
            invite_candidates: None,
        }
    }
}

/// Cloneable control surface for the running actor.
#[derive(Clone)]
pub struct ActorHandle {
    commands: mpsc::Sender<ActorMessage>,
    events: EventEmitter,
}

impl ActorHandle {
    /// Spawn the actor. Manual pairing has no application-level timeout.
    pub fn spawn(
        config: NetworkConfig,
        data_plane: DataPlaneHandle,
        events: broadcast::Sender<Event>,
    ) -> Self {
        Self::spawn_inner(
            config,
            data_plane,
            events,
            None,
            None,
            Arc::new(SdkPairingBackend),
            crate::sys::local_hostname(),
        )
    }

    /// Spawn the actor with a writable configuration path (ticket 020).
    ///
    /// The actor is the single writer: when an invite registers a new peer it
    /// atomically rewrites this file (mode 0600, `owner` restored) and rolls
    /// its in-memory address book back if the write fails. Tests that do not
    /// need persistence keep using [`ActorHandle::spawn`].
    pub fn spawn_persistent(
        config: NetworkConfig,
        data_plane: DataPlaneHandle,
        events: broadcast::Sender<Event>,
        config_path: PathBuf,
        owner: Option<Owner>,
    ) -> Self {
        Self::spawn_inner(
            config,
            data_plane,
            events,
            Some(config_path),
            owner,
            Arc::new(SdkPairingBackend),
            crate::sys::local_hostname(),
        )
    }

    /// Spawn the actor for the embedded facade.
    ///
    /// The emitter may carry a sequenced channel, and every event the actor
    /// emits is assigned a sequence number at the same serialization point that
    /// updates its own state (SPEC §18.4.3). The platform hostname is injected
    /// instead of being read from `/proc`.
    pub(crate) fn spawn_embedded(
        config: NetworkConfig,
        data_plane: DataPlaneHandle,
        events: EventEmitter,
        config_store: Option<Arc<dyn ConfigStore>>,
        hostname: Option<String>,
        member_directory: Option<MemberDirectory>,
        self_member_id: Option<MemberId>,
    ) -> Self {
        let config_path = config_store
            .as_ref()
            .and_then(|store| store.config_path().map(PathBuf::from));
        Self::spawn_inner_with_emitter(
            config,
            data_plane,
            events,
            config_path,
            // Windows user-file ownership is enforced by the ConfigStore's
            // impersonation seam, not by Unix uid/gid restoration.
            None,
            Arc::new(SdkPairingBackend),
            hostname,
            config_store,
            true,
            member_directory,
            self_member_id,
        )
    }

    fn spawn_inner(
        config: NetworkConfig,
        data_plane: DataPlaneHandle,
        events: broadcast::Sender<Event>,
        config_path: Option<PathBuf>,
        owner: Option<Owner>,
        backend: Arc<dyn PairingBackend>,
        hostname: Option<String>,
    ) -> Self {
        Self::spawn_inner_with_emitter(
            config,
            data_plane,
            EventEmitter::raw(events),
            config_path,
            owner,
            backend,
            hostname,
            None,
            false,
            None,
            None,
        )
    }

    // The CLI, embedded facade and tests share one spawn path; the extra
    // persistence seam is the only recent addition.
    #[allow(clippy::too_many_arguments)]
    fn spawn_inner_with_emitter(
        config: NetworkConfig,
        data_plane: DataPlaneHandle,
        events: EventEmitter,
        config_path: Option<PathBuf>,
        owner: Option<Owner>,
        backend: Arc<dyn PairingBackend>,
        hostname: Option<String>,
        config_store: Option<Arc<dyn ConfigStore>>,
        embedded: bool,
        member_directory: Option<MemberDirectory>,
        self_member_id: Option<MemberId>,
    ) -> Self {
        let (commands, command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (feedback_tx, feedback_rx) = mpsc::unbounded_channel();
        let engine_events = events.subscribe();
        let stop = data_plane.stop_sender();
        let task_events = events.clone();
        let reservation_path = config_path.as_deref().map(reservation_path_for);
        let (reservations, reservation_error) = if let Some(store) = &config_store {
            match store.load_reservations() {
                Ok(book) => (book, None),
                Err(error) => {
                    warn!(
                        event = "reservation_store_unavailable",
                        category = "config",
                        error = %error,
                        "reservation file is unreadable; new address allocation is blocked"
                    );
                    (ReservationBook::new(), Some(error.to_string()))
                }
            }
        } else {
            match &reservation_path {
                Some(path) => match ReservationBook::load(path) {
                    Ok(book) => (book, None),
                    Err(error) => {
                        warn!(
                            event = "reservation_store_unavailable",
                            category = "config",
                            path = %path.display(),
                            error = %error,
                            "reservation file is unreadable; new address allocation is blocked"
                        );
                        (ReservationBook::new(), Some(error.to_string()))
                    }
                },
                None => (ReservationBook::new(), None),
            }
        };
        let reservations_synced = reservation_path.is_none() && config_store.is_none();
        // Seed drop classification with the committed address book and every
        // active reservation, so pings to a known-but-offline address are
        // reported as peer-offline drops from the first packet (ticket 046).
        for peer in &config.peers {
            data_plane.remember_address(peer.virtual_ip);
        }
        for peer in reservations.active_assigned() {
            data_plane.remember_address(peer);
        }
        let created_here =
            config_path
                .as_deref()
                .and_then(|path| match crate::config::read_config_file(path) {
                    Ok(file)
                        if file.network.virtual_ip == config.virtual_ip
                            && file.peers.is_empty() =>
                    {
                        file.local.created_here
                    }
                    _ => Some(false),
                });
        let actor = Actor {
            embedded,
            created_here,
            config,
            hostname: hostname.and_then(|name| crate::sys::sanitize_display_name(&name)),
            config_path,
            owner,
            config_store,
            data_plane: Some(data_plane),
            events: events.clone(),
            commands: command_rx,
            feedback_rx,
            feedback_tx,
            engine_events,
            fatal: events.fatal_receiver(),
            engine: EngineState::Starting,
            sessions: SessionTable::new(),
            backend,
            controls: HashMap::new(),
            rosters: HashMap::new(),
            member_directory,
            self_member_id,
            reservations,
            reservation_path,
            reservation_error,
            unpersisted_reservations: BTreeSet::new(),
            reservations_synced,
            unpersisted: BTreeSet::new(),
            introduced_by: HashMap::new(),
            peer_failures: HashMap::new(),
            intents: HashMap::new(),
            banned: BTreeSet::new(),
            banned_members: BTreeSet::new(),
            introductions: HashMap::new(),
            dedup: ControlDedup::default(),
            intro_stats: IntroductionStatus::default(),
            intro_attempts: HashMap::new(),
            intro_next_at: HashMap::new(),
            intro_tried_introducers: HashMap::new(),
            instance_id: random_instance_id(),
            message_counter: 1,
        };
        tokio::spawn(async move {
            if let Err(message) = catch_panic(actor.run()).await {
                // Best-effort cleanup: stop the data plane and surface a fatal
                // error so `run` exits 7 (SPEC §10.1, §10.5).
                let _ = task_events.send(Event::Error(NetError::fatal_panic(format!(
                    "engine actor panicked: {message}"
                ))));
                stop.send_replace(true);
            }
        });
        Self { commands, events }
    }

    /// Subscribe to the actor's event broadcast.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Execute one command and wait for its outcome.
    pub async fn execute(&self, command: Command) -> CommandOutcome {
        let (reply, response) = oneshot::channel();
        if self
            .commands
            .send(ActorMessage::Execute { command, reply })
            .await
            .is_err()
        {
            return CommandOutcome::failure(NetError::EngineNotRunning(
                "engine actor is not running".to_string(),
            ));
        }
        match response.await {
            Ok(outcome) => outcome,
            Err(_) => CommandOutcome::failure(NetError::EngineNotRunning(
                "engine actor stopped before replying".to_string(),
            )),
        }
    }

    /// Ask the actor to shut down and wait until it has stopped the data plane.
    pub async fn shutdown(&self) {
        let (reply, done) = oneshot::channel();
        if self
            .commands
            .send(ActorMessage::Shutdown { reply })
            .await
            .is_ok()
        {
            let _ = done.await;
        }
    }

    /// Ask the actor to shut down without waiting for completion.
    ///
    /// Safe to call more than once: once the actor has exited, the command
    /// channel is closed and later requests are dropped.
    pub async fn request_shutdown(&self) {
        let (reply, _done) = oneshot::channel();
        let _ = self.commands.send(ActorMessage::Shutdown { reply }).await;
    }

    /// Best-effort shutdown used by `Drop`; never blocks and never panics.
    pub(crate) fn request_shutdown_best_effort(&self) {
        let (reply, _done) = oneshot::channel();
        if let Err(error) = self.commands.try_send(ActorMessage::Shutdown { reply }) {
            warn!(
                event = "engine_drop_shutdown_skipped",
                category = "engine",
                error = %error,
                "best-effort engine shutdown could not be queued"
            );
        }
    }

    /// Atomically pair the current status snapshot with the event sequence.
    pub async fn snapshot(&self) -> Result<EngineSnapshot, NetError> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(ActorMessage::Snapshot { reply })
            .await
            .map_err(|_| NetError::EngineNotRunning("engine actor is not running".to_string()))?;
        response.await.map_err(|_| {
            NetError::EngineNotRunning("engine actor stopped before replying".to_string())
        })
    }

    /// Register a sequenced receiver and take a snapshot in the actor's
    /// serialization point, so any event delivered after registration carries
    /// `seq > snapshot.event_seq` (SPEC §18.4.3).
    pub async fn subscribe_sequenced(
        &self,
    ) -> Result<(EngineSnapshot, broadcast::Receiver<SequencedEvent>), NetError> {
        let (reply, response) = oneshot::channel();
        self.commands
            .send(ActorMessage::SubscribeSequenced { reply })
            .await
            .map_err(|_| NetError::EngineNotRunning("engine actor is not running".to_string()))?;
        response
            .await
            .map_err(|_| {
                NetError::EngineNotRunning("engine actor stopped before replying".to_string())
            })?
            .ok_or_else(|| {
                NetError::Internal("embedded event sequencing is unavailable".to_string())
            })
    }

    /// The sequenced emitter, for command-result sequencing.
    pub(crate) fn emitter(&self) -> &EventEmitter {
        &self.events
    }
}

#[cfg(all(unix, feature = "control-socket"))]
#[async_trait]
impl ControlHandler for ActorHandle {
    async fn handle(&self, request: ControlRequest) -> ControlResponse {
        let outcome = self.execute(request.command).await;
        ControlResponse {
            ok: outcome.error.is_none(),
            events: outcome.events,
            error: outcome.error,
            status: outcome.status,
            invite_candidates: outcome.invite_candidates,
        }
    }
}

enum ActorMessage {
    Execute {
        command: Command,
        reply: oneshot::Sender<CommandOutcome>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
    Snapshot {
        reply: oneshot::Sender<EngineSnapshot>,
    },
    SubscribeSequenced {
        reply: oneshot::Sender<Option<(EngineSnapshot, broadcast::Receiver<SequencedEvent>)>>,
    },
}

/// Which pairing text a child task is producing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    Invite,
    Reply,
}

/// Parameters for one (manual or introduced) pairing flow.
struct PairingStart {
    peer: VirtualIp,
    kind: PromptKind,
    invite: Option<String>,
    /// Connection-stage address book carried by a creator INVITE (ticket 034).
    roster: Vec<VirtualIp>,
    /// Peers to merge into the local address book and persist only after the
    /// authenticated connection succeeds (ticket 026). Cancellation, failure
    /// and timeout leave the configuration untouched.
    commit: Option<Vec<VirtualIp>>,
    origin: PairingOrigin,
    introduced_by: Option<VirtualIp>,
    reply: Option<oneshot::Sender<CommandOutcome>>,
    /// Events produced earlier in the same command that must travel with the
    /// pairing outcome. Ticket 037 uses this so one `reserve ack` command
    /// reports the config-stage acknowledgement **and** the generated
    /// connection-stage INVITE (or the acknowledgement plus an actionable
    /// error when INVITE generation fails).
    success_prefix: Vec<Event>,
}

enum Feedback {
    PairingCreated {
        peer: VirtualIp,
        pairing_id: u64,
        kind: PromptKind,
        rollback: Option<Box<PeerRecord>>,
        result: Result<(Box<dyn PairingFlow>, String), NetError>,
    },
    Connected {
        peer: VirtualIp,
        pairing_id: u64,
        result: Result<Box<dyn PacketLink>, NetError>,
    },
    /// One decoded control frame arrived from `channel_from`'s authenticated
    /// control stream.
    Control {
        channel_from: VirtualIp,
        message: ControlMessage,
    },
}

struct CrossedCreator {
    flow: Box<dyn PairingFlow>,
    commit: Option<Vec<VirtualIp>>,
}

struct PeerRecord {
    state: SessionState,
    pairing_id: u64,
    pairing: Option<Box<dyn PairingFlow>>,
    prompt: Option<PromptKind>,
    crossed_creator: Option<CrossedCreator>,
    reply_accepted: bool,
    job: Option<JoinHandle<()>>,
    /// When this peer's pairing flow started, for `duration_ms` audit logs.
    started_at: Option<Instant>,
    pending: Option<oneshot::Sender<CommandOutcome>>,
    /// Peers to commit (persist + broadcast) once the connection succeeds.
    commit: Option<Vec<VirtualIp>>,
    /// Manual pairing or introduced pairing.
    origin: PairingOrigin,
    /// Introducer for an introduced session.
    introduced_by: Option<VirtualIp>,
    /// Earlier-stage events returned together with the generated text (ticket
    /// 037).
    success_prefix: Vec<Event>,
    /// Most recent graceful-leave notice received from this peer (ticket 040).
    remote_left: Option<GoingAwayReason>,
}

impl PeerRecord {
    fn idle() -> Self {
        Self {
            state: SessionState::Idle,
            pairing_id: 0,
            pairing: None,
            prompt: None,
            crossed_creator: None,
            reply_accepted: false,
            job: None,
            started_at: None,
            pending: None,
            commit: None,
            origin: PairingOrigin::Manual,
            introduced_by: None,
            success_prefix: Vec::new(),
            remote_left: None,
        }
    }

    fn abort_job(&mut self) {
        if let Some(job) = self.job.take() {
            job.abort();
        }
    }

    fn resolve(&mut self, outcome: CommandOutcome) {
        if let Some(reply) = self.pending.take() {
            let _ = reply.send(outcome);
        }
    }
}

struct SessionTable {
    records: HashMap<VirtualIp, PeerRecord>,
    next_pairing_id: u64,
}

impl SessionTable {
    fn new() -> Self {
        Self {
            records: HashMap::new(),
            next_pairing_id: 1,
        }
    }

    fn state(&self, peer: VirtualIp) -> SessionState {
        self.records
            .get(&peer)
            .map(|record| record.state)
            .unwrap_or(SessionState::Idle)
    }

    /// Milliseconds since the peer's pairing flow started, if one has.
    fn elapsed_ms(&self, peer: VirtualIp) -> Option<u64> {
        self.records
            .get(&peer)
            .and_then(|record| record.started_at)
            .map(|started| started.elapsed().as_millis() as u64)
    }

    fn get_mut(&mut self, peer: VirtualIp) -> Option<&mut PeerRecord> {
        self.records.get_mut(&peer)
    }

    /// Start a pairing session, replacing any previous one for `peer`.
    ///
    /// The session has no deadline: it ends only on an explicit cancel, an
    /// engine stop, process exit, a successful commit or a connection failure.
    fn start_pairing(&mut self, peer: VirtualIp) -> Result<(u64, Option<PeerRecord>), NetError> {
        ensure_pairing_allowed(self.state(peer))?;
        let pairing_id = self.next_pairing_id;
        self.next_pairing_id += 1;
        let previous = self.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Pairing,
                pairing_id,
                pairing: None,
                prompt: None,
                crossed_creator: None,
                reply_accepted: false,
                job: None,
                started_at: Some(Instant::now()),
                pending: None,
                commit: None,
                origin: PairingOrigin::Manual,
                introduced_by: None,
                success_prefix: Vec::new(),
                remote_left: None,
            },
        );
        Ok((pairing_id, previous))
    }
}

/// Whether an invite may start a fresh session for this address (ticket 042).
///
/// Only `Idle`, `Closed` and `Failed` are re-invitable. Pairing is already in
/// progress and the remaining states own an established/active session that
/// must be disconnected explicitly first.
fn invite_available(state: SessionState) -> bool {
    state.is_invite_available()
}

/// States the legacy `Command::CreateNewInvite` may still resolve.
///
/// The compatibility command predates the read-only candidate query and keeps
/// its "regenerate an in-progress INVITE" semantics: `Pairing` may be
/// superseded by a fresh `Pair` (SPEC §6.4). The interactive CLI never uses
/// this path; its bare `invite` goes through `QueryInviteCandidates`, which
/// excludes `Pairing` as well (ticket 042).
fn legacy_invite_available(state: SessionState) -> bool {
    state.is_legacy_invite_available()
}

/// A configured peer may always start a new pairing; an active session must be
/// disconnected first.
fn ensure_pairing_allowed(state: SessionState) -> Result<(), NetError> {
    match state {
        SessionState::Idle
        | SessionState::Pairing
        | SessionState::Failed
        | SessionState::Closed => Ok(()),
        SessionState::Connecting | SessionState::Connected | SessionState::Reconnecting => {
            Err(PairingError::AlreadyConnected.into())
        }
    }
}

/// `Disconnect` clears any session that still owns a link or a terminal
/// failure: a `Failed` peer must be disconnectable to reach `Closed`
/// (SPEC §6.4). `Idle` has nothing to disconnect.
fn ensure_disconnectable(state: SessionState) -> Result<(), NetError> {
    if state.is_disconnectable() {
        Ok(())
    } else {
        Err(PairingError::NotConnected.into())
    }
}

/// Emit the command error and answer the requester with the same failure.
fn fail_command(events: &EventEmitter, error: NetError, reply: oneshot::Sender<CommandOutcome>) {
    events.send(Event::Error(error.clone()));
    let _ = reply.send(CommandOutcome::failure(error));
}

/// A resolved coordinated path to a known member (ticket 43).
struct AssistedPlan {
    /// Ordered common-online coordinators (identity-aware when available).
    coordinators: Vec<VirtualIp>,
}

/// Which half of an introduced pairing this node is running.
#[derive(Debug, Clone, PartialEq, Eq)]
enum IntroSession {
    /// Deterministic creator; sends the offer and later the commit.
    Creator {
        target: VirtualIp,
        introducer: VirtualIp,
        session_id: String,
    },
    /// Target; joins the INVITE and waits for the commit before connecting.
    Target {
        creator: VirtualIp,
        introducer: VirtualIp,
        session_id: String,
    },
}

impl IntroSession {
    fn introducer(&self) -> VirtualIp {
        match self {
            IntroSession::Creator { introducer, .. } | IntroSession::Target { introducer, .. } => {
                *introducer
            }
        }
    }

    fn session_id(&self) -> &str {
        match self {
            IntroSession::Creator { session_id, .. } | IntroSession::Target { session_id, .. } => {
                session_id
            }
        }
    }
}

/// A failed reservation write, preserving the Unix ownership hint.
enum ReservationSaveError {
    /// Direct file path (Unix CLI): keep the chown/chmod guidance verbatim.
    Direct {
        path: PathBuf,
        error: ReservationError,
    },
    /// ConfigStore seam (Windows engine): already a mapped `NetError`.
    Store(NetError),
}

impl ReservationSaveError {
    /// Map to the stable error shape shown to the user.
    fn into_net_error(self) -> NetError {
        match self {
            Self::Direct { path, error } => {
                ConfigError::ReservationStore(reservation_write_hint(&path, &error)).into()
            }
            Self::Store(error) => error,
        }
    }

    /// Log-friendly detail without changing the direct-path hint.
    fn detail(&self) -> String {
        match self {
            Self::Direct { error, .. } => error.to_string(),
            Self::Store(error) => error.to_string(),
        }
    }
}

struct Actor {
    embedded: bool,
    created_here: Option<bool>,
    config: NetworkConfig,
    /// This host's display name read once at startup (ticket 039).
    ///
    /// Display only: it never enters trust, routing, address allocation or
    /// membership. `None` when `/proc/sys/kernel/hostname` is unreadable or
    /// invalid.
    hostname: Option<String>,
    /// Writable configuration path; `None` keeps registration in memory only.
    config_path: Option<PathBuf>,
    /// Persistence seam (SPEC §18.4.2). When set, runtime writes go through it
    /// so the Windows engine can impersonate the GUI caller; the Linux CLI
    /// keeps the direct `config_path`/`owner` path.
    config_store: Option<Arc<dyn ConfigStore>>,
    /// `sudo` caller ownership restored on every write.
    owner: Option<Owner>,
    data_plane: Option<DataPlaneHandle>,
    events: EventEmitter,
    commands: mpsc::Receiver<ActorMessage>,
    feedback_rx: mpsc::UnboundedReceiver<Feedback>,
    feedback_tx: mpsc::UnboundedSender<Feedback>,
    engine_events: broadcast::Receiver<Event>,
    /// Sequence-exhaustion signal from the embedded event emitter.
    fatal: watch::Receiver<bool>,
    engine: EngineState,
    sessions: SessionTable,
    backend: Arc<dyn PairingBackend>,
    /// Authenticated control stream per connected peer.
    controls: HashMap<VirtualIp, Arc<dyn ControlTransport>>,
    /// Latest address book received from each peer.
    rosters: HashMap<VirtualIp, Vec<VirtualIp>>,
    /// Member-identity directory for the network being run (ticket 18).
    ///
    /// `None` keeps the v0.1 Linux CLI / in-memory tests on the address-only
    /// roster sync; the v0.2 embedded engine supplies the active network's
    /// directory. The directory is exchanged as part of the roster sync and
    /// merged by stable member id, never by clock or IP.
    member_directory: Option<MemberDirectory>,
    /// This device's own authenticated member identity (ticket 43).
    ///
    /// The SDK peer fingerprint that this node advertises as its `creator_id`
    /// in an introduced `PairOffer` and checks as the expected `target_id` of
    /// an incoming offer. `None` keeps the v0.1 address-only behavior: the
    /// identity fields stay empty and an incoming offer with an identity is
    /// not rejected (a node that does not know itself cannot confirm a target).
    /// The stable identity source (a persisted SDK certificate) is supplied by
    /// the embedder; the actor only consumes it, it never re-derives NAT/auth.
    self_member_id: Option<MemberId>,
    /// Persistent reservation book: local owner entries plus remote entries
    /// (ticket 033). Loaded from `reservations.toml` at startup and written
    /// before a state change is broadcast or used by the allocator.
    reservations: ReservationBook,
    /// Reservation file path (next to `config.toml`); `None` keeps the book in
    /// memory only (tests / no writable configuration path).
    reservation_path: Option<PathBuf>,
    /// Unreadable/unwritable reservation store. While set, every new address
    /// allocation is blocked instead of silently starting from an empty book.
    reservation_error: Option<String>,
    /// Entries kept in memory after a failed write; they still make the
    /// allocator skip the address but `status` marks them "not persisted".
    ///
    /// Naming note: this is the reservation-file counterpart of
    /// [`Self::unpersisted`] (connected peers). A key here has no durable
    /// `reservations.toml` entry; a read-back failure after a successful rename
    /// reconciles memory from disk and removes the marker instead.
    unpersisted_reservations: BTreeSet<ReservationKey>,
    /// Whether a reservation snapshot was exchanged after the roster sync.
    /// New allocation is refused until this is true for a node with peers.
    reservations_synced: bool,
    /// Connected peers whose address-book write failed. Kept in memory so
    /// `status` cannot hide them and a later merge cannot drop them.
    ///
    /// Naming note: this set feeds [`StatusSnapshot::unpersisted_peers`]; it is
    /// distinct from [`Self::unpersisted_reservations`], which tracks
    /// config-stage reservation entries kept only in memory. `peers` means
    /// committed members, `reservations` means address half-states.
    unpersisted: BTreeSet<VirtualIp>,
    /// Peers successfully introduced by an authenticated introducer.
    introduced_by: HashMap<VirtualIp, VirtualIp>,
    /// Most recent terminal engine failure per peer (ticket 050).
    ///
    /// Surfaced as `PeerStatus::last_failure` so `status` can explain why a
    /// peer stopped retrying (for example `ReconnectExhausted`). Cleared by a
    /// new pairing, a new `Connected` generation, or a local disconnect.
    peer_failures: HashMap<VirtualIp, NetError>,
    /// Runtime connection intent per peer (ticket 23): 断开/彻底断开 are
    /// per-run and keyed by address, matching the actor's session model.
    intents: HashMap<VirtualIp, MemberIntentState>,
    /// In-memory ban list (禁止连接): address-keyed for the current run.
    /// When a member directory with identity is present, bans are also stored
    /// by [`MemberId`] in [`IntentStore`] (per network id) and reloaded on
    /// start, so "禁止连接跨重启有效" (ticket 23). Without an identity context
    /// (v0.1 CLI / address-only tests) the ban stays in memory only.
    banned: BTreeSet<VirtualIp>,
    /// Persistent `MemberId` hexadecimal ids currently banned (ticket 23).
    /// Loaded from [`IntentStore`] at startup and updated on ban/clear.
    banned_members: BTreeSet<String>,
    /// In-flight introduced pairing per peer (creator or target side).
    introductions: HashMap<VirtualIp, IntroSession>,
    /// Bounded `(from, msg_id)` replay filter.
    dedup: ControlDedup,
    intro_stats: IntroductionStatus,
    /// Automatic introduction attempts per target since the last reset.
    intro_attempts: HashMap<VirtualIp, u32>,
    /// Earliest time the next automatic attempt may start.
    intro_next_at: HashMap<VirtualIp, Instant>,
    /// Introducers already tried and failed for a target in this round
    /// (ticket 24): the next evaluation skips them so B dropping out lets the
    /// flow fall back to D.
    intro_tried_introducers: HashMap<VirtualIp, BTreeSet<VirtualIp>>,
    /// Random id of this engine start (ticket 044). It is embedded in every
    /// control `msg_id` so counters that reset on restart cannot collide with a
    /// previous instance's ids.
    instance_id: String,
    /// Sender-unique message id sequence within this engine instance.
    message_counter: u64,
}

impl Actor {
    async fn run(mut self) {
        // Ticket 23: reload persistent MemberId-keyed bans before serving so a
        // ban survives an engine restart until explicitly lifted locally.
        self.reload_persistent_bans();
        // A reservation whose address is already a persisted peer is stale
        // (the peer table is the committed state); drop it before serving.
        self.prune_persisted();
        // Ticket 035: an offline reservation that conflicts with a persisted
        // peer or another reservation blocks allocation instead of being
        // silently overwritten. Only an explicit `reserve cancel` clears it.
        self.detect_pending_broadcast_conflicts();
        self.rebroadcast_pending_reservations().await;
        self.engine = EngineState::Running;
        info!(
            event = "engine_started",
            category = "engine",
            "engine actor started"
        );
        let _ = self.events.send(Event::EngineState(EngineState::Running));

        loop {
            tokio::select! {
                biased;
                message = self.commands.recv() => match message {
                    Some(ActorMessage::Execute { command, reply }) => {
                        self.handle_command(command, reply).await;
                        self.sync_known_addresses();
                    }
                    Some(ActorMessage::Shutdown { reply }) => {
                        self.shutdown_engine().await;
                        let _ = reply.send(());
                        return;
                    }
                    Some(ActorMessage::Snapshot { reply }) => {
                        let _ = reply.send(self.engine_snapshot());
                    }
                    Some(ActorMessage::SubscribeSequenced { reply }) => {
                        // Register the receiver before reading the snapshot so
                        // any event emitted afterwards has seq greater than the
                        // snapshot baseline (SPEC §18.4.3).
                        let receiver = self.events.subscribe_sequenced();
                        let snapshot = self.engine_snapshot();
                        let _ = reply.send(receiver.map(|receiver| (snapshot, receiver)));
                    }
                    None => {
                        self.shutdown_engine().await;
                        return;
                    }
                },
                feedback = self.feedback_rx.recv() => {
                    if let Some(feedback) = feedback {
                        self.handle_feedback(feedback).await;
                        self.sync_known_addresses();
                    }
                }
                event = self.engine_events.recv() => match event {
                    Ok(event) => self.observe_engine_event(event),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {}
                },
                _ = self.fatal.changed() => {
                    // The shared sequence space is exhausted; a non-wrapping
                    // event channel cannot continue, so stop the engine
                    // (SPEC §18.4.3).
                    warn!(
                        event = "event_sequence_exhausted",
                        category = "engine",
                        "event sequence exhausted; stopping the engine"
                    );
                    self.shutdown_engine().await;
                    return;
                }
            }
        }
    }

    /// Build a status snapshot atomically paired with the event sequence.
    ///
    /// The emitter guard freezes sequence assignment while status is computed,
    /// so every event with `seq <= event_seq` has already taken effect in the
    /// returned status.
    fn engine_snapshot(&self) -> EngineSnapshot {
        let guard = self.events.snapshot_guard();
        let event_seq = guard.last_seq();
        let status = self.status();
        EngineSnapshot {
            status,
            event_seq,
            instance_id: self.instance_id.clone(),
        }
    }

    async fn handle_command(&mut self, command: Command, reply: oneshot::Sender<CommandOutcome>) {
        match command {
            Command::Start => {
                if self.engine != EngineState::Running {
                    self.engine = EngineState::Running;
                    let _ = self.events.send(Event::EngineState(EngineState::Running));
                }
                let _ = reply.send(CommandOutcome::default());
            }
            Command::Stop => {
                self.shutdown_engine().await;
                let _ = reply.send(CommandOutcome::default());
            }
            Command::Pair { peer, action } => self.handle_pair(peer, action, reply).await,
            Command::CreateNewInvite => self.create_invite(None, reply).await,
            Command::CancelPairing { peer } => self.handle_cancel_pairing(peer, reply),
            Command::RenamePeer { peer, label } => self.handle_rename_peer(peer, label, reply),
            Command::Disconnect { peer } => self.handle_disconnect(peer, reply).await,
            Command::DisconnectAll => self.handle_disconnect_all(reply).await,
            Command::SetConnectionIntent { peer, intent } => {
                self.handle_set_intent(peer, intent, reply).await
            }
            Command::ClearConnectionIntent { peer } => self.handle_clear_intent(peer, reply).await,
            Command::Reserve => self.handle_reserve(ReserveMode::Bare, reply).await,
            Command::ReserveNew => self.handle_reserve(ReserveMode::New, reply).await,
            Command::ReserveAt { peer } => self.handle_reserve(ReserveMode::At(peer), reply).await,
            Command::ReserveAck { receipt } => self.handle_reserve_ack(&receipt, true, reply).await,
            Command::ReserveAccept { receipt } => {
                self.handle_reserve_ack(&receipt, false, reply).await
            }
            Command::ReserveCancel { peer } => self.handle_reserve_cancel(peer, reply).await,
            Command::RevokeInvitation { peer, epoch } => {
                if self.reservations.find_local(peer).is_some_and(|entry| {
                    entry.inviter == self.config.virtual_ip && entry.epoch == epoch
                }) && !self.committed_addresses().contains(&peer)
                {
                    self.handle_reserve_cancel(peer, reply).await;
                } else {
                    fail_command(
                        &self.events,
                        ConfigError::Reservation(format!(
                            "{peer} 不再是所选的本机邀请，请刷新后重新核对"
                        ))
                        .into(),
                        reply,
                    );
                }
            }
            Command::ReserveForget { inviter, peer } => {
                self.handle_reserve_forget(inviter, peer, reply)
            }
            Command::QueryStatus => {
                let status = self.status();
                let _ = reply.send(CommandOutcome {
                    status: Some(status),
                    ..CommandOutcome::default()
                });
            }
            Command::QueryInviteCandidates => {
                // Zero candidates is reported by the actor so the CLI shows
                // the same dynamic, actionable text (including an Offered
                // reservation hint) as `CreateNewInvite`.
                let outcome = match self.queryable_invite_candidates() {
                    Ok(candidates) => CommandOutcome {
                        invite_candidates: Some(candidates),
                        ..CommandOutcome::default()
                    },
                    Err(error) => CommandOutcome::failure(error),
                };
                let _ = reply.send(outcome);
            }
        }
    }

    /// Persist an explicit local display name for a configured peer
    /// (ticket 041).
    ///
    /// The value is sanitized exactly like a learned hostname. Empty/control
    /// text and IP-shaped names are rejected. The write is atomic and the
    /// in-memory config changes only after it succeeds, so a failed rename is
    /// visible now and cannot silently disappear on restart. No control
    /// message, credential, INVITE/REPLY, trust, route, address or membership
    /// state is touched: the name is a local alias.
    fn handle_rename_peer(
        &mut self,
        peer: VirtualIp,
        label: Option<String>,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        let sanitized = match label {
            None => None,
            Some(raw) => {
                let Some(name) = crate::sys::sanitize_display_name(&raw) else {
                    return fail_command(
                        &self.events,
                        ConfigError::InvalidPeerName(
                            "name must be non-empty and contain no control characters".to_string(),
                        )
                        .into(),
                        reply,
                    );
                };
                if looks_like_ip_address(&name) {
                    return fail_command(
                        &self.events,
                        ConfigError::InvalidPeerName(format!(
                            "{name:?} looks like an IP address; enter the IP directly instead"
                        ))
                        .into(),
                        reply,
                    );
                }
                Some(name)
            }
        };
        let Some(index) = self
            .config
            .peers
            .iter()
            .position(|configured| configured.virtual_ip == peer)
        else {
            return fail_command(
                &self.events,
                ConfigError::NotConfiguredPeer(peer.get()).into(),
                reply,
            );
        };
        let mut next = self.config.clone();
        next.peers[index].label = sanitized;
        if !self.has_peer_store() {
            return fail_command(
                &self.events,
                ConfigError::Persist(
                    "engine has no config file to persist the peer name".to_string(),
                )
                .into(),
                reply,
            );
        }
        if let Err(error) = self.persist_peers(&next.peers) {
            // Memory keeps the previous name; the failure is surfaced instead
            // of pretending the rename succeeded.
            return fail_command(&self.events, error, reply);
        }
        self.config = next;
        let _ = reply.send(CommandOutcome::default());
    }

    async fn handle_pair(
        &mut self,
        peer: VirtualIp,
        action: PairAction,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        // Ticket 026: nothing is persisted or broadcast until the
        // authenticated connection succeeds. `commit` carries the peers to
        // merge on success; cancellation, rejection, timeout and process exit
        // simply drop it (the address stays available for a later invite).
        match action {
            PairAction::CreateInvite => self.create_invite(Some(peer), reply).await,
            PairAction::JoinInvite { invite } => {
                // Ticket 23: joining another member's invite is local consent
                // to resume, but never lifts a ban.
                if self.is_banned(peer) {
                    return fail_command(
                        &self.events,
                        ConfigError::Membership(
                            "本机已禁止连接该成员，请先显式解除禁止后再连接".to_string(),
                        )
                        .into(),
                        reply,
                    );
                }
                if let Some(state) = self.intents.get_mut(&peer) {
                    state.paused = false;
                    state.detached = false;
                }
                let candidates = match self.merge_invite_roster(&invite, peer) {
                    Ok(candidates) => candidates,
                    Err(error) => return fail_command(&self.events, error, reply),
                };
                // Validate the imported roster now (self/duplicate/subnet/peer
                // limit) without writing it; the write happens only after the
                // connection succeeds (ticket 026).
                let mut probe = self.config.clone();
                if let Err(error) = roster::merge_peers(&mut probe, &candidates) {
                    return fail_command(&self.events, error.into(), reply);
                }
                let _ = self.start_pairing(PairingStart {
                    peer,
                    kind: PromptKind::Reply,
                    invite: Some(invite),
                    roster: Vec::new(),
                    // Import the INVITE address book only after connecting.
                    commit: Some(candidates),
                    origin: PairingOrigin::Manual,
                    introduced_by: None,
                    reply: Some(reply),
                    success_prefix: Vec::new(),
                });
            }
            PairAction::SubmitReply { reply: text } => self.submit_reply(peer, text, reply),
            PairAction::Confirm { accept } => self.confirm_pairing(peer, accept, reply),
        }
    }

    /// Start a connection-stage invitation that **reuses** an existing address
    /// (ticket 034). It never allocates or recommends a new configuration
    /// address: allocation belongs to the config-stage `reserve` path only.
    ///
    /// `requested` is `Some(peer)` for `invite <IP>` (a configured peer or an
    /// active local reservation) and `None` for bare `invite` (the sole active
    /// `Acknowledged` reservation). Ambiguous or missing reservations fail with
    /// an actionable config-category error.
    async fn create_invite(
        &mut self,
        requested: Option<VirtualIp>,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        let assigned = match self.reuse_invite_address(requested) {
            Ok(assigned) => assigned,
            Err(error) => return fail_command(&self.events, error, reply),
        };
        self.start_connection_invite(assigned, Vec::new(), reply);
    }

    /// Start the connection-stage INVITE for an address that is already
    /// configured or reserved (ticket 034/037). It never allocates.
    ///
    /// `success_prefix` carries earlier-stage events from the same command
    /// (the `reserve ack` acknowledgement) so they are returned together with
    /// the INVITE, or with an actionable error if generation fails.
    fn start_connection_invite(
        &mut self,
        assigned: VirtualIp,
        success_prefix: Vec<Event>,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        // Ticket 22: when this runtime carries a member directory and this
        // device's identity, a closed invite permission refuses every new
        // invitation from a non-creator member. The creator may always invite;
        // when identity is absent (v0.1 CLI / tests without identity) the old
        // address-only behavior is kept.
        if let Err(error) = self.ensure_member_can_invite() {
            fail_command(&self.events, error, reply);
            return;
        }
        // Ticket 23: a local ban refuses every connection attempt (manual
        // invite included) until the user explicitly clears it.
        if self.is_banned(assigned) {
            fail_command(
                &self.events,
                ConfigError::Membership(
                    "本机已禁止连接该成员，请先显式解除禁止后再连接".to_string(),
                )
                .into(),
                reply,
            );
            return;
        }
        if let Some(state) = self.intents.get_mut(&assigned) {
            // Explicit local connect is consent to resume a per-run pause.
            state.paused = false;
            state.detached = false;
        }
        // Ticket 43: connecting (and retrying) a known member that a common
        // online coordinator can reach must exchange signaling through that
        // coordinator, not generate another manual INVITE code. A reserved
        // address that is not a member yet keeps the manual invite path.
        let known_member = self
            .config
            .peers
            .iter()
            .any(|entry| entry.virtual_ip == assigned);
        if known_member {
            if let Some(plan) = self.assisted_plan(assigned) {
                let coordinator = plan.coordinators[0];
                self.start_assisted_connect(assigned, coordinator, reply);
                return;
            }
            // Ticket 24: distinguished reachability for a known member when no
            // coordinated path exists. `Unreachable` (identity unknown to the
            // directory) and `NoDirectPath` (every common online member tried)
            // are distinct errors; `ManualExchange` (no common member) keeps
            // the manual INVITE path and is logged.
            match self.assisted_reachability(assigned) {
                Some(Reachability::Unreachable) => {
                    warn!(
                        peer = %assigned,
                        event = "assisted_reachability",
                        category = "introduction",
                        reachability = "unreachable",
                        "target member identity is not in the local member directory"
                    );
                    fail_command(&self.events, TransportError::Unreachable.into(), reply);
                    return;
                }
                Some(Reachability::NoDirectPath) => {
                    warn!(
                        peer = %assigned,
                        event = "assisted_reachability",
                        category = "introduction",
                        reachability = "no_direct_path",
                        "no direct path remains for this member"
                    );
                    fail_command(&self.events, TransportError::NoDirectPath.into(), reply);
                    return;
                }
                Some(Reachability::ManualExchange) => {
                    info!(
                        peer = %assigned,
                        event = "assisted_reachability",
                        category = "introduction",
                        reachability = "manual_exchange",
                        "no common online member; manual exchange required"
                    );
                }
                Some(Reachability::Reachable(_)) | None => {}
            }
        }
        // The INVITE roster names the inviter, every known member and the
        // reused reservation address (ticket 034). It never carries the
        // address as a recommendation on the wire.
        let mut book = roster::address_book(&self.config);
        if !book.contains(&assigned) {
            book.push(assigned);
        }
        // A configured peer is already a member; a reserved address must be
        // committed only after the authenticated connection succeeds.
        let needs_commit = !self
            .config
            .peers
            .iter()
            .any(|entry| entry.virtual_ip == assigned);
        let _ = self.start_pairing(PairingStart {
            peer: assigned,
            kind: PromptKind::Invite,
            invite: None,
            roster: book,
            commit: needs_commit.then(|| vec![assigned]),
            origin: PairingOrigin::Manual,
            introduced_by: None,
            reply: Some(reply),
            success_prefix,
        });
    }

    /// Build a fresh local owner entry (`Offered`/`Acknowledged`/`Released`).
    ///
    /// The entry is marked `pending_broadcast` before the write so a crash
    /// between the atomic write and the broadcast is recoverable: the engine
    /// rebroadcasts pending local entries on startup and clears the marker only
    /// after a successful send (ticket 035).
    fn next_owner_entry(
        &self,
        assigned: VirtualIp,
        nonce: JoinNonce,
        state: ReservationState,
    ) -> Reservation {
        Reservation::new(
            self.config.virtual_ip,
            assigned,
            nonce,
            state,
            true,
            self.reservations.next_epoch(self.config.virtual_ip),
            now_secs(),
        )
        .with_pending_broadcast(true)
    }

    /// Whether runtime peer writes have a destination (store or path).
    fn has_peer_store(&self) -> bool {
        self.config_store.is_some() || self.config_path.is_some()
    }

    /// Persist the peer table through the configured seam.
    ///
    /// When a [`ConfigStore`] is present (Windows engine), this goes through
    /// its caller-impersonation wrapper; the Unix CLI keeps the existing
    /// atomic writer and `owner` restoration (SPEC §18.4.2, §18.6.3).
    fn persist_peers(&self, peers: &[PeerConfig]) -> Result<(), NetError> {
        if let Some(store) = &self.config_store {
            return store.write_peers(peers);
        }
        let Some(path) = &self.config_path else {
            return Err(ConfigError::Persist(
                "engine has no config file to persist peers".to_string(),
            )
            .into());
        };
        write_peers_atomic(path, peers, self.owner).map_err(NetError::from)
    }

    /// Persist one reservation book through the configured seam.
    fn save_reservations(&self, book: &ReservationBook) -> Result<(), ReservationSaveError> {
        if let Some(store) = &self.config_store {
            return store
                .write_reservations(book)
                .map_err(ReservationSaveError::Store);
        }
        let Some(path) = &self.reservation_path else {
            return Ok(());
        };
        book.save(path, self.owner)
            .map_err(|error| ReservationSaveError::Direct {
                path: path.clone(),
                error,
            })
    }

    /// Write one owner change to disk **before** exposing it to the actor or
    /// broadcasting it. A failure leaves the in-memory book untouched, unless
    /// the write already renamed a new file into place (for example a
    /// post-rename read-back failure); in that case memory is reconciled from
    /// disk so the allocator cannot hand the same address out twice.
    fn commit_owner_entry(&mut self, entry: Reservation) -> Result<Reservation, NetError> {
        let key = entry.key();
        let mut next = self.reservations.clone();
        next.merge(entry.clone());
        let reservation_path = self.reservation_path.clone();
        if self.config_store.is_some() || reservation_path.is_some() {
            if let Err(error) = self.save_reservations(&next) {
                if let Some(path) = &reservation_path {
                    self.reconcile_reservations_from_disk(path, &entry);
                }
                return Err(error.into_net_error());
            }
        }
        let stored = next.find(&key).cloned().unwrap_or_else(|| entry.clone());
        if stored.state != entry.state || stored.epoch < entry.epoch {
            // The tombstone or a stale entry swallowed the change; never
            // report success for a state that was not actually written.
            return Err(ConfigError::Reservation(format!(
                "地址 {} 的预留状态未能推进到 {}",
                entry.assigned,
                entry.state.as_str()
            ))
            .into());
        }
        self.reservations = next;
        self.unpersisted_reservations.clear();
        self.reservation_error = None;
        Ok(stored)
    }

    /// Re-read the reservation file after a failed save.
    ///
    /// The rename may already have replaced the file even when the writer
    /// reported an error (post-rename read-back failure). Adopting the on-disk
    /// book keeps the allocator consistent with what is durable; a read failure
    /// is logged and memory is left unchanged.
    fn reconcile_reservations_from_disk(&mut self, path: &std::path::Path, intended: &Reservation) {
        let loaded = match &self.config_store {
            Some(store) => store.load_reservations().map_err(|error| error.to_string()),
            None => ReservationBook::load(path).map_err(|error| error.to_string()),
        };
        match loaded {
            Ok(on_disk) => {
                let landed = on_disk.find(&intended.key()).is_some_and(|stored| {
                    stored.state == intended.state && stored.epoch >= intended.epoch
                });
                if landed {
                    self.unpersisted_reservations.remove(&intended.key());
                }
                self.reservations = on_disk;
                self.reservation_error = None;
            }
            Err(error) => warn!(
                event = "reservation_reconcile_failed",
                category = "config",
                path = %path.display(),
                error = %error,
                "could not re-read the reservation file after a failed write"
            ),
        }
    }

    /// Persist the current book (used after merging a remote entry).
    fn persist_current_book(&mut self) -> Result<(), NetError> {
        if self.config_store.is_none() && self.reservation_path.is_none() {
            return Ok(());
        }
        self.save_reservations(&self.reservations.clone())
            .map_err(ReservationSaveError::into_net_error)
    }

    /// `reserve`: allocate the next address, generate the short credential,
    /// persist `Offered`, then broadcast. Nothing usable is printed before the
    /// write succeeds.
    ///
    /// Bare `reserve` refuses while this node owns an active local reservation
    /// so a repeated command does not silently create orphan addresses;
    /// `reserve new` is the explicit opt-in (ticket 036).
    async fn handle_reserve(&mut self, mode: ReserveMode, reply: oneshot::Sender<CommandOutcome>) {
        if !mode.allows_existing() {
            if let Some(message) = bare_reserve_refusal(&self.reservations.active_owner_addresses())
            {
                return fail_command(
                    &self.events,
                    ConfigError::Reservation(message).into(),
                    reply,
                );
            }
        }
        match self.reserve_inner(mode).await {
            Ok((entry, credential)) => {
                // Only the short credential and the joiner steps are printed;
                // the assigned IP is embedded in the credential and must not
                // be shown as something the user has to copy.
                let event = Event::JoinCredential {
                    inviter: entry.inviter,
                    assigned: entry.assigned,
                    credential,
                };
                // The short credential is a command outcome for the CLI, but
                // the embedded GUI receives it on the sequenced event stream.
                self.events.send_sequenced_only(event.clone());
                let _ = reply.send(CommandOutcome::success(vec![event]));
            }
            Err(error) => fail_command(&self.events, error, reply),
        }
    }

    async fn reserve_inner(
        &mut self,
        mode: ReserveMode,
    ) -> Result<(Reservation, String), NetError> {
        let draft = self.draft_reservation(mode)?;
        let stored = self.commit_owner_entry(draft.reservation)?;
        self.broadcast_reservation(&stored).await;
        Ok((stored, draft.credential))
    }

    fn draft_reservation(
        &self,
        mode: ReserveMode,
    ) -> Result<crate::reservation::OfferedReservation, NetError> {
        self.ensure_may_allocate_new_address()?;
        let mut allocation_config = self.config.clone();
        let mut members: Vec<_> = self
            .committed_addresses()
            .into_iter()
            .chain(self.rosters.keys().copied())
            .collect();
        members.sort_unstable();
        roster::merge_peers(&mut allocation_config, &members)?;
        // Allocation, nonce, credential and `Offered` construction are shared
        // with the offline config stage so the two paths cannot drift (ticket
        // 035).
        let initial_creator =
            self.created_here == Some(true) && self.rosters.is_empty() && self.controls.is_empty();
        let unsettled: Vec<_> = self
            .unpersisted_reservations
            .iter()
            .map(|(_, assigned, _)| *assigned)
            .collect();
        allocate_offered_for(
            &allocation_config,
            &self.reservations,
            true,
            mode,
            initial_creator,
            &unsettled,
        )
        .map_err(NetError::from)
    }

    /// `reserve ack`: validate the returned short receipt and advance the
    /// owner reservation from `Offered` to `Acknowledged`.
    async fn handle_reserve_ack(
        &mut self,
        text: &str,
        connect: bool,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        let receipt = match JoinReceipt::decode(text) {
            Ok(receipt) => receipt,
            Err(error) => {
                return fail_command(
                    &self.events,
                    ConfigError::Reservation(format!("回执无效：{error}")).into(),
                    reply,
                )
            }
        };
        if receipt.inviter() != self.config.virtual_ip {
            return fail_command(
                &self.events,
                ConfigError::Reservation(format!(
                    "回执的邀请方 {} 不是本机 {}",
                    receipt.inviter(),
                    self.config.virtual_ip
                ))
                .into(),
                reply,
            );
        }
        let Some(entry) = self.reservations.find_local(receipt.assigned()).cloned() else {
            return fail_command(
                &self.events,
                ConfigError::Reservation(format!(
                    "没有找到地址 {} 的未取消预留；请先执行 reserve",
                    receipt.assigned()
                ))
                .into(),
                reply,
            );
        };
        if entry.nonce != receipt.nonce() {
            return fail_command(
                &self.events,
                ConfigError::Reservation(format!(
                    "回执 nonce 与地址 {} 的预留不匹配；请确认回执属于本次 reserve",
                    entry.assigned
                ))
                .into(),
                reply,
            );
        }
        if entry.state == ReservationState::Acknowledged {
            let event = self.reservation_event(&entry, self.reservation_persisted(&entry));
            self.events.send_sequenced_only(event.clone());
            // Ticket 037: a repeated acknowledgement still returns the
            // connection-stage INVITE for the same address (it never
            // allocates or rolls the reservation back).
            if connect {
                self.start_connection_invite(entry.assigned, vec![event], reply);
            } else {
                let _ = reply.send(CommandOutcome::success(vec![event]));
            }
            return;
        }
        let updated =
            self.next_owner_entry(entry.assigned, entry.nonce, ReservationState::Acknowledged);
        match self.commit_owner_entry(updated) {
            Ok(stored) => {
                self.broadcast_reservation(&stored).await;
                // Ticket 037: after the acknowledgement is durably written and
                // broadcast, generate the connection-stage INVITE for that
                // same address. Never allocate a new one.
                let event = self.reservation_event(&stored, true);
                self.events.send_sequenced_only(event.clone());
                if connect {
                    self.start_connection_invite(stored.assigned, vec![event], reply);
                } else {
                    let _ = reply.send(CommandOutcome::success(vec![event]));
                }
            }
            Err(error) => fail_command(&self.events, error, reply),
        }
    }

    /// `reserve cancel <IP>`: explicit owner release. Writes `Released` before
    /// broadcasting; no expiry and no automatic release exists.
    async fn handle_reserve_cancel(
        &mut self,
        peer: VirtualIp,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        // Prefer an active reservation: after an earlier cancel, a `Released`
        // tombstone for the same address may still exist. Falling back to it
        // keeps a repeated cancel idempotent.
        let entry = self
            .reservations
            .find_local(peer)
            .or_else(|| self.reservations.find_local_any(peer))
            .cloned();
        let Some(entry) = entry else {
            return fail_command(
                &self.events,
                ConfigError::Reservation(format!("本机没有地址 {peer} 的预留")).into(),
                reply,
            );
        };
        if entry.state == ReservationState::Released {
            let event = self.reservation_event(&entry, self.reservation_persisted(&entry));
            self.events.send_sequenced_only(event.clone());
            let _ = reply.send(CommandOutcome::success(vec![event]));
            return;
        }
        let updated = self.next_owner_entry(peer, entry.nonce, ReservationState::Released);
        match self.commit_owner_entry(updated) {
            Ok(stored) => {
                // A live connection-stage invite for this address must not
                // later commit the released slot.
                self.cancel_active_pairing(peer);
                self.broadcast_reservation(&stored).await;
                let event = self.reservation_event(&stored, true);
                self.events.send_sequenced_only(event.clone());
                let _ = reply.send(CommandOutcome::success(vec![event]));
            }
            Err(error) => fail_command(&self.events, error, reply),
        }
    }

    /// `reserve forget <INVITER> <IP>`: member removes one orphan remote entry.
    /// Local-only: never broadcast, never touches the owner's file.
    fn handle_reserve_forget(
        &mut self,
        inviter: VirtualIp,
        peer: VirtualIp,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        let Some(entry) = self.reservations.find_active_remote(inviter, peer).cloned() else {
            let tombstone =
                self.reservations.entries().iter().any(|entry| {
                    !entry.owner && entry.inviter == inviter && entry.assigned == peer
                });
            let message = if tombstone {
                format!("{inviter} 对地址 {peer} 的预留已经释放，无需 forget")
            } else {
                format!("没有找到 {inviter} 对地址 {peer} 的远程预留")
            };
            return fail_command(
                &self.events,
                ConfigError::Reservation(message).into(),
                reply,
            );
        };
        let mut next = self.reservations.clone();
        next.forget_remote(inviter, peer);
        let reservation_path = self.reservation_path.clone();
        if self.config_store.is_some() || reservation_path.is_some() {
            if let Err(error) = self.save_reservations(&next) {
                // The rename may already have removed the entry; adopt disk so
                // memory and the file do not diverge.
                if let Some(path) = &reservation_path {
                    self.reconcile_reservations_from_disk(path, &entry);
                }
                return fail_command(&self.events, error.into_net_error(), reply);
            }
        }
        self.reservations = next;
        let known: HashSet<ReservationKey> = self
            .reservations
            .entries()
            .iter()
            .map(Reservation::key)
            .collect();
        self.unpersisted_reservations
            .retain(|key| known.contains(key));
        let event = Event::ReservationState {
            inviter,
            assigned: peer,
            state: ReservationState::Released,
            owner: false,
            persisted: true,
        };
        self.events.send_sequenced_only(event.clone());
        let _ = reply.send(CommandOutcome::success(vec![event]));
    }

    fn reservation_event(&self, entry: &Reservation, persisted: bool) -> Event {
        Event::ReservationState {
            inviter: entry.inviter,
            assigned: entry.assigned,
            state: entry.state,
            owner: entry.owner,
            persisted,
        }
    }

    fn reservation_persisted(&self, entry: &Reservation) -> bool {
        self.reservation_path.is_none() || !self.unpersisted_reservations.contains(&entry.key())
    }

    /// Stop an in-flight pairing session without touching reservations.
    fn cancel_active_pairing(&mut self, peer: VirtualIp) -> Option<Event> {
        let record = self.sessions.get_mut(peer)?;
        if !matches!(
            record.state,
            SessionState::Pairing | SessionState::Connecting
        ) {
            return None;
        }
        record.abort_job();
        record.resolve(CommandOutcome::failure(
            PairingError::NoActiveSession.into(),
        ));
        record.pairing = None;
        record.crossed_creator = None;
        record.commit = None;
        record.state = SessionState::Idle;
        // Ticket 43: cancelling must also drop the coordination session so a
        // later retry is not refused forever with `NotReady` while the stale
        // introduction still names this peer.
        self.introductions.remove(&peer);
        self.introduced_by.remove(&peer);
        self.intro_attempts.remove(&peer);
        self.intro_next_at.remove(&peer);
        self.intro_tried_introducers.remove(&peer);
        let event = Event::PeerState {
            peer,
            state: SessionState::Idle,
        };
        let _ = self.events.send(event.clone());
        Some(event)
    }

    /// Broadcast one reservation to every currently connected control peer.
    ///
    /// Returns whether at least one peer received it with no send error. A
    /// pending local entry is cleared (and the file rewritten) only then; with
    /// no connected control peer nothing was broadcast, so the marker stays for
    /// the next connection's snapshot (ticket 035).
    async fn broadcast_reservation(&mut self, entry: &Reservation) -> bool {
        let peers: Vec<VirtualIp> = self.controls.keys().copied().collect();
        if peers.is_empty() {
            return false;
        }
        let mut all_sent = true;
        for peer in peers {
            let message = self.reservation_message(entry, peer, DEFAULT_TTL);
            if self.send_control(peer, &message).await.is_err() {
                all_sent = false;
            }
        }
        if all_sent && entry.pending_broadcast {
            self.mark_pending_broadcast_sent(&entry.key());
        }
        all_sent
    }

    /// Clear one entry's pending marker and persist the book.
    ///
    /// On a save failure memory keeps the marker so the entry can be retried
    /// (the file may still say pending); the broadcast itself succeeded.
    fn mark_pending_broadcast_sent(&mut self, key: &ReservationKey) {
        let mut next = self.reservations.clone();
        if !next.mark_broadcast(key) {
            return;
        }
        if let Err(error) = self.save_reservations(&next) {
            warn!(
                event = "reservation_broadcast_marker_persist_failed",
                category = "config",
                path = %self
                    .reservation_path
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                error = %error.detail(),
                "could not persist the cleared pending-broadcast marker"
            );
            return;
        }
        self.reservations = next;
    }

    /// Clear every pending marker after a full snapshot was delivered.
    fn clear_pending_broadcast_after_snapshot(&mut self) {
        let mut next = self.reservations.clone();
        if !next.clear_pending_broadcast() {
            return;
        }
        if let Err(error) = self.save_reservations(&next) {
            warn!(
                event = "reservation_broadcast_marker_persist_failed",
                category = "config",
                path = %self
                    .reservation_path
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                error = %error.detail(),
                "could not persist cleared pending-broadcast markers"
            );
            return;
        }
        self.reservations = next;
    }

    /// Addresses this node treats as committed: the persisted peer table plus
    /// every member named by a synced roster (ticket 035).
    ///
    /// The local peer table is authoritative for `prune_persisted`, but a
    /// roster that names an address the local table has not persisted yet is
    /// still a committed member for conflict purposes. At startup both are
    /// empty, so this cannot change the normal path.
    fn committed_addresses(&self) -> HashSet<VirtualIp> {
        let mut addresses: HashSet<VirtualIp> = self
            .config
            .peers
            .iter()
            .map(|peer| peer.virtual_ip)
            .collect();
        for roster in self.rosters.values() {
            addresses.extend(roster.iter().copied());
        }
        addresses
    }

    /// Detect a pending offline reservation that cannot be broadcast safely.
    ///
    /// Ticket 035: a conflict with a synced roster or another reservation
    /// fails closed; the entry is kept (never silently pruned) and allocation
    /// stays blocked until an explicit `reserve cancel`. A pending entry whose
    /// address is already in the local peer table was committed and is pruned
    /// by [`Self::prune_persisted`] before this runs.
    fn detect_pending_broadcast_conflicts(&mut self) {
        if self.reservation_error.is_some() {
            return;
        }
        let persisted = self.committed_addresses();
        let Some(message) = self.reservations.pending_broadcast_conflict(&persisted) else {
            return;
        };
        warn!(
            event = "reservation_pending_conflict",
            category = "config",
            error = %message,
            "a pending offline reservation conflicts with committed state"
        );
        self.reservation_error = Some(message.clone());
        let _ = self
            .events
            .send(Event::Error(ConfigError::ReservationStore(message).into()));
    }

    /// Rebroadcast every pending local reservation (ticket 035 startup path).
    ///
    /// With no connected peer this is a no-op that keeps the markers; the next
    /// authenticated control connection sends a full snapshot and clears them.
    async fn rebroadcast_pending_reservations(&mut self) {
        if self.reservation_error.is_some() {
            return;
        }
        let entries: Vec<Reservation> = self
            .reservations
            .pending_broadcast_entries()
            .cloned()
            .collect();
        for entry in entries {
            self.broadcast_reservation(&entry).await;
        }
    }

    /// Send this node's full reservation book (including tombstones) to `peer`.
    ///
    /// Receiving a snapshot merges idempotently; absence from a snapshot never
    /// deletes an entry. A successful send marks the reservation-sync gate and
    /// clears pending-broadcast markers: the snapshot delivered them to the
    /// connected mesh, and later peers receive the same snapshot on connect.
    /// While a pending conflict is unresolved, conflicting local entries are
    /// withheld rather than published (ticket 035 fails closed).
    ///
    /// An entry assigned to `peer` is skipped: that address is about to (or
    /// already did) become the peer's persisted address, and the peer rejects
    /// it as "assigns this node's own address" (ticket 048). The entry itself
    /// is untouched; promotion/cleanup stays with `prune_persisted`.
    async fn send_reservation_snapshot(&mut self, peer: VirtualIp) {
        let suppress_pending = self.reservation_error.is_some();
        let entries: Vec<Reservation> = self
            .reservations
            .entries()
            .iter()
            .filter(|entry| entry.assigned != peer)
            .filter(|entry| !(suppress_pending && entry.owner && entry.pending_broadcast))
            .cloned()
            .collect();
        let mut sent = true;
        for entry in entries {
            let message = self.reservation_message(&entry, peer, DEFAULT_TTL);
            if self.send_control(peer, &message).await.is_err() {
                sent = false;
                break;
            }
        }
        if sent && self.controls.contains_key(&peer) {
            self.reservations_synced = true;
            if !suppress_pending {
                self.clear_pending_broadcast_after_snapshot();
            }
        }
    }

    /// Forward a reservation one hop (used by the receive path).
    async fn forward_reservation(
        &mut self,
        entry: &Reservation,
        except: VirtualIp,
        origin: VirtualIp,
        ttl: u8,
    ) {
        if ttl == 0 {
            return;
        }
        let peers: Vec<VirtualIp> = self
            .controls
            .keys()
            .copied()
            .filter(|peer| *peer != except)
            .collect();
        for peer in peers {
            let message = self.reservation_message_with_origin(entry, peer, origin, ttl - 1);
            let _ = self.send_control(peer, &message).await;
        }
    }

    fn reservation_message(
        &mut self,
        entry: &Reservation,
        to: VirtualIp,
        ttl: u8,
    ) -> ControlMessage {
        let origin = self.config.virtual_ip;
        self.reservation_message_with_origin(entry, to, origin, ttl)
    }

    fn reservation_message_with_origin(
        &mut self,
        entry: &Reservation,
        to: VirtualIp,
        origin: VirtualIp,
        ttl: u8,
    ) -> ControlMessage {
        let roster = if entry.owner {
            let mut book = roster::address_book(&self.config);
            if !book.contains(&entry.assigned) {
                book.push(entry.assigned);
            }
            book
        } else {
            Vec::new()
        };
        self.next_message(
            to,
            ControlBody::AddressReservation {
                state: entry.state,
                inviter: entry.inviter,
                assigned: entry.assigned,
                nonce: entry.nonce,
                roster,
                epoch: entry.epoch,
                origin,
                ttl,
            },
        )
    }

    /// Resolve the address a **config-stage** `reserve` should allocate.
    ///
    /// This is the only path allowed to hand out a new address: it walks the
    /// persisted peers plus every active reservation (local and remote). The
    /// connection stage never calls it (ticket 034).
    ///
    /// Test-only helper: production allocation now goes through the shared
    /// [`allocate_offered_for`] core.
    #[cfg(test)]
    fn allocate_reservation_address(&self) -> Result<VirtualIp, NetError> {
        Ok(self
            .draft_reservation(ReserveMode::New)?
            .reservation
            .assigned)
    }

    /// Resolve the address a **connection-stage** INVITE should reuse.
    ///
    /// `Some(peer)` (`invite <IP>`) accepts an already configured peer or an
    /// active local reservation (`Offered`/`Acknowledged`). Bare `invite`
    /// accepts the sole active local `Acknowledged` reservation. Nothing here
    /// allocates: multiple active reservations require an explicit choice and
    /// no reservation at all points the user back to the config-stage
    /// `reserve`/`reserve ack` flow.
    fn reuse_invite_address(&self, requested: Option<VirtualIp>) -> Result<VirtualIp, NetError> {
        match requested {
            Some(peer) => {
                if self
                    .config
                    .peers
                    .iter()
                    .any(|entry| entry.virtual_ip == peer)
                {
                    return Ok(peer);
                }
                if peer == self.config.virtual_ip {
                    return Err(ConfigError::PeerIsSelf(peer.get()).into());
                }
                if !self.config.virtual_ip.is_same_subnet(peer) {
                    return Err(ConfigError::PeerNotInSubnet(peer.get()).into());
                }
                if self.reservations.find_local(peer).is_some() {
                    return Ok(peer);
                }
                Err(ConfigError::PeerNotConfigured(peer.get()).into())
            }
            None => self.resolve_bare_invite(),
        }
    }

    /// Read-only candidate set for a bare `invite` (ticket 038, revised by 042).
    ///
    /// Tier 1: active local `Acknowledged` reservations whose address has no
    /// active session. When any exists they are the only candidates and
    /// configured peers are never mixed in. An `Offered` reservation is not a
    /// candidate until `reserve ack` confirms it. Tier 2: with no such
    /// reservation, every configured peer without an active session.
    ///
    /// `Pairing`/`Connecting`/`Connected`/`Reconnecting` are never candidates:
    /// an active session must be disconnected explicitly, not re-invited.
    /// Nothing here allocates or writes a file.
    ///
    /// A corrupt reservation store still fails closed: treating it as "no
    /// reservations" could reuse the wrong address.
    fn invite_candidates(&self) -> Result<Vec<InviteCandidate>, NetError> {
        self.invite_candidates_where(invite_available)
    }

    /// Legacy candidate set for `Command::CreateNewInvite` (ticket 038 compat).
    ///
    /// Same reservation-first tiers, but an in-progress `Pairing` target may
    /// still be superseded so an old client can regenerate its INVITE. The
    /// interactive CLI never sees this set (ticket 042).
    fn legacy_bare_invite_candidates(&self) -> Result<Vec<InviteCandidate>, NetError> {
        self.invite_candidates_where(legacy_invite_available)
    }

    fn invite_candidates_where(
        &self,
        available: fn(SessionState) -> bool,
    ) -> Result<Vec<InviteCandidate>, NetError> {
        if let Some(error) = &self.reservation_error {
            return Err(ConfigError::ReservationStore(error.clone()).into());
        }
        let mut acknowledged: Vec<&Reservation> = self
            .reservations
            .entries()
            .iter()
            .filter(|entry| {
                entry.owner
                    && entry.state == ReservationState::Acknowledged
                    && available(self.sessions.state(entry.assigned))
            })
            .collect();
        if !acknowledged.is_empty() {
            acknowledged.sort_by_key(|entry| entry.assigned);
            return Ok(acknowledged
                .into_iter()
                .map(|entry| self.reservation_candidate(entry))
                .collect());
        }
        Ok(self
            .config
            .peers
            .iter()
            .filter(|peer| available(self.sessions.state(peer.virtual_ip)))
            .map(|peer| self.configured_candidate(peer))
            .collect())
    }

    /// Candidate set for the read-only query: like [`Self::invite_candidates`]
    /// but with no candidates reported as the actionable zero-candidate error.
    fn queryable_invite_candidates(&self) -> Result<Vec<InviteCandidate>, NetError> {
        let candidates = self.invite_candidates()?;
        if candidates.is_empty() {
            return Err(self.no_invite_candidates_error());
        }
        Ok(candidates)
    }

    /// Actionable error for an empty candidate set.
    ///
    /// All targets already in an active session need an explicit `disconnect`
    /// first; an actually empty configuration keeps the ticket-038 guidance to
    /// reserve/ack or add a configured peer.
    fn no_invite_candidates_error(&self) -> NetError {
        if self.has_only_active_invite_targets() {
            return ConfigError::Reservation(self.all_invite_targets_active_message()).into();
        }
        ConfigError::Reservation(self.no_invite_candidates_message()).into()
    }

    /// Whether there are invite targets but every one of them owns an active
    /// session, so the only way forward is an explicit disconnect (ticket 042).
    fn has_only_active_invite_targets(&self) -> bool {
        let configured_blocked = !self.config.peers.is_empty()
            && self
                .config
                .peers
                .iter()
                .all(|peer| !invite_available(self.sessions.state(peer.virtual_ip)));
        let acknowledged: Vec<&Reservation> = self
            .reservations
            .entries()
            .iter()
            .filter(|entry| entry.owner && entry.state == ReservationState::Acknowledged)
            .collect();
        let reservations_blocked = !acknowledged.is_empty()
            && acknowledged
                .iter()
                .all(|entry| !invite_available(self.sessions.state(entry.assigned)));
        configured_blocked || reservations_blocked
    }

    /// Session states of the invite tier that produced the empty candidate set.
    ///
    /// Mirrors [`Self::invite_candidates_where`]: active local `Acknowledged`
    /// reservations when any exist, otherwise configured peers.
    fn blocked_invite_target_states(&self) -> Vec<SessionState> {
        let acknowledged: Vec<&Reservation> = self
            .reservations
            .entries()
            .iter()
            .filter(|entry| entry.owner && entry.state == ReservationState::Acknowledged)
            .collect();
        if !acknowledged.is_empty() {
            return acknowledged
                .iter()
                .map(|entry| self.sessions.state(entry.assigned))
                .collect();
        }
        self.config
            .peers
            .iter()
            .map(|peer| self.sessions.state(peer.virtual_ip))
            .collect()
    }

    /// Error shown when every available target is already active.
    ///
    /// A `Pairing`-only state cannot be cleared through bare `disconnect`
    /// (that list excludes `Pairing`), so it must not point there. An explicit
    /// `invite <IP>` can replace an in-progress pairing; waiting is the other
    /// option (ticket 042 follow-up).
    fn all_invite_targets_active_message(&self) -> String {
        let states = self.blocked_invite_target_states();
        let pairing_only =
            !states.is_empty() && states.iter().all(|state| *state == SessionState::Pairing);
        if pairing_only {
            return format!(
                "{}所有可邀请目标都在配对中；请用显式 `invite <IP>` 重新发起（会替换进行中的配对），或等待当前配对结束；裸 `disconnect` 不会列出配对中的 peer。",
                self.offered_reservation_hint()
            );
        }
        let pairing_hint = if states.contains(&SessionState::Pairing) {
            "其中仍在配对中的目标不会被裸 `disconnect` 列出；请等待配对结束，或用显式 `invite <IP>` 替换。"
        } else {
            ""
        };
        format!(
            "{}\
             所有可邀请目标都处于活动会话（配对中/连接中/已连接/重连中）；\
             请先执行裸 `disconnect`，在活动会话列表中选择要断开的 peer，再重新 `invite`；\
             {pairing_hint}不会自动断开或复用活动会话。",
            self.offered_reservation_hint()
        )
    }

    /// Resolve the legacy `Command::CreateNewInvite` to exactly one address,
    /// never choosing silently when several candidates exist.
    fn resolve_bare_invite(&self) -> Result<VirtualIp, NetError> {
        let candidates = self.legacy_bare_invite_candidates()?;
        match candidates.as_slice() {
            [] => Err(self.no_invite_candidates_error()),
            [only] => Ok(only.peer),
            many => {
                let all_reservations = many
                    .iter()
                    .all(|candidate| candidate.kind == InviteCandidateKind::Reservation);
                let list = many
                    .iter()
                    .map(|candidate| match candidate.kind {
                        InviteCandidateKind::Reservation => {
                            let state = candidate
                                .reservation
                                .map(ReservationState::as_str)
                                .unwrap_or("acknowledged");
                            format!("{} ({state})", candidate.peer)
                        }
                        InviteCandidateKind::ConfiguredPeer => candidate.peer.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let scope = if all_reservations {
                    "本机有多个活跃预留"
                } else {
                    "本机有多个已配置成员"
                };
                Err(ConfigError::Reservation(format!(
                    "{scope}：{list}；请用 invite <IP> 显式选择要重新邀请的地址（reserve list / status 查看），连接阶段不会自动分配或选择"
                ))
                .into())
            }
        }
    }

    fn reservation_candidate(&self, entry: &Reservation) -> InviteCandidate {
        InviteCandidate {
            peer: entry.assigned,
            kind: InviteCandidateKind::Reservation,
            reservation: Some(entry.state),
            session: self.sessions.state(entry.assigned),
            label: self.peer_label(entry.assigned),
        }
    }

    fn configured_candidate(&self, peer: &PeerConfig) -> InviteCandidate {
        InviteCandidate {
            peer: peer.virtual_ip,
            kind: InviteCandidateKind::ConfiguredPeer,
            reservation: None,
            session: self.sessions.state(peer.virtual_ip),
            // Ticket 038/039: the candidate label must be sanitized exactly like
            // `PeerStatus.display_name`, so an unsafe configured label never
            // reaches the invite list.
            label: crate::sys::sanitize_display_name(peer.label.as_deref().unwrap_or("")),
        }
    }

    /// Display name from the configured peer entry, sanitized like
    /// `PeerStatus.display_name`.
    fn peer_label(&self, peer: VirtualIp) -> Option<String> {
        self.config
            .peers
            .iter()
            .find(|entry| entry.virtual_ip == peer)
            .and_then(|entry| {
                crate::sys::sanitize_display_name(entry.label.as_deref().unwrap_or(""))
            })
    }

    /// Hint naming local `Offered` reservations that are not candidates yet.
    fn offered_reservation_hint(&self) -> String {
        let mut offered: Vec<VirtualIp> = self
            .reservations
            .entries()
            .iter()
            .filter(|entry| entry.owner && entry.state == ReservationState::Offered)
            .map(|entry| entry.assigned)
            .collect();
        offered.sort();
        offered.dedup();
        if offered.is_empty() {
            return String::new();
        }
        let list = offered
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "本机预留 {list} 尚未确认（offered），不作为候选；请先在 config 阶段执行 reserve ack 确认回执。"
        )
    }

    /// Zero-candidate error that names both supported paths (ticket 038).
    fn no_invite_candidates_message(&self) -> String {
        let offered_hint = self.offered_reservation_hint();
        format!(
            "{offered_hint}本机没有可复用的已确认预留，也没有已配置成员可重新邀请；\
             新成员请先在 config 阶段执行 reserve 生成短入网凭证，并用 reserve ack 确认回执；\
             已有成员请确认配置中已写入该 peer，或用 invite <IP> 显式复用已配置/预留地址。\
             连接阶段不分配地址。"
        )
    }

    /// A node may hand out a brand-new address only with a merged address
    /// book and a synced reservation snapshot: either it is the initial
    /// creator with no peers, or it has a connected control stream, at least
    /// one roster from that peer, and has exchanged reservation snapshots. A
    /// control stream alone is not enough—it may still carry a stale book.
    ///
    /// A corrupt reservation store always blocks allocation, even for the
    /// initial creator: treating it as "no reservations" could hand out an
    /// address twice (ticket 033).
    fn ensure_may_allocate_new_address(&self) -> Result<(), NetError> {
        if let Some(error) = &self.reservation_error {
            return Err(ConfigError::ReservationStore(error.clone()).into());
        }
        // Recompute pending conflicts on every allocation so a later command
        // cannot accidentally clear the fail-closed state while a conflicting
        // offline reservation is still unresolved (ticket 035). Rosters count
        // as committed members in addition to the local peer table.
        let persisted = self.committed_addresses();
        if let Some(message) = self.reservations.pending_broadcast_conflict(&persisted) {
            return Err(ConfigError::ReservationStore(message).into());
        }
        if !self.controls.is_empty() && !self.rosters.is_empty() && self.reservations_synced {
            return Ok(());
        }
        if crate::config::allows_initial_allocation(&self.config, self.created_here)
            && (self.created_here.is_none()
                || (self.controls.is_empty() && self.rosters.is_empty()))
        {
            return Ok(());
        }
        Err(PairingError::NotReady(
            "本机已有 peer（或不是初始创建者），但地址簿尚未合并（还没有完成已连接 peer 的 roster 与预留快照同步）；请先连接并完成同步后再分配新地址"
                .to_string(),
        )
        .into())
    }

    /// Decode and validate a joining INVITE, returning the peers to register
    /// once the connection succeeds.
    fn merge_invite_roster(
        &self,
        invite: &str,
        peer: VirtualIp,
    ) -> Result<Vec<VirtualIp>, NetError> {
        let envelope = decode_envelope(invite)?;
        envelope.validate()?;
        if envelope.ip != peer {
            return Err(PairingError::PeerMismatch {
                expected: peer,
                actual: envelope.ip,
            }
            .into());
        }
        // Ticket 034: the joiner keeps the address already written by
        // `config init`. A roster-bearing INVITE must name this node; a legacy
        // v2 envelope must assign exactly this address. Neither case ever
        // tells the joiner to change its own address. Check the legacy value
        // first so a stale `assigned_ip` gets the more specific message.
        if let Some(assigned) = envelope.assigned_ip {
            if assigned != self.config.virtual_ip {
                return Err(PairingError::InvalidText(address_mismatch_message(
                    assigned,
                    self.config.virtual_ip,
                ))
                .into());
            }
        }
        let roster = match envelope.roster {
            Some(roster) => {
                if !roster.contains(&self.config.virtual_ip) {
                    return Err(PairingError::InvalidText(format!(
                        "INVITE 的地址簿不包含本机配置地址 {}；连接阶段不分配地址，请让邀请方使用同一预留地址重新 invite",
                        self.config.virtual_ip
                    ))
                    .into());
                }
                if !roster.contains(&envelope.ip) {
                    return Err(PairingError::InvalidText(
                        "INVITE 的地址簿不包含邀请方地址".to_string(),
                    )
                    .into());
                }
                roster
            }
            None => {
                // SPEC §9.1: fully legacy INVITEs are decode-only. The old
                // rule derived the joiner address from the creator's address;
                // this node does not change its address here, it requires the
                // configuration made by `config init` to already match.
                let expected = derive_self_ip(envelope.ip);
                if expected != self.config.virtual_ip {
                    return Err(PairingError::InvalidText(format!(
                        "旧版 INVITE 未携带 roster；按 legacy 规则本机地址应为 {expected}，但当前配置为 {}。连接阶段不分配地址，请让邀请方使用同一预留地址重新 invite（不要修改本机地址）",
                        self.config.virtual_ip
                    ))
                    .into());
                }
                vec![envelope.ip]
            }
        };
        // The inviter must be bound to something already trusted locally.
        // With a non-empty address book it has to be one of the known peers.
        // With an empty book there is no trusted inviter; only the legacy
        // creator±1 rule provides a binding, so a roster-bearing INVITE from an
        // arbitrary inviter is refused with a pointer to the config stage
        // (ticket 035/036). This preserves the legitimate first join, whose
        // `config init` credential already wrote the inviter into the peer
        // table, and fully legacy INVITEs for the derived address.
        if self.config.peers.is_empty() {
            let expected = derive_self_ip(envelope.ip);
            if expected != self.config.virtual_ip {
                return Err(PairingError::InvalidText(format!(
                    "本机地址簿为空，无法确认邀请方 {} 与本机地址 {} 的绑定。\
                     请先用 `p2p-net config init` 粘贴邀请方的 p2pjoin1: 短入网凭证（会写入邀请方地址），\
                     再在连接阶段粘贴 INVITE；不要仅用 --address 登记地址后直接 join",
                    envelope.ip, self.config.virtual_ip
                ))
                .into());
            }
        } else if !self
            .config
            .peers
            .iter()
            .any(|entry| entry.virtual_ip == envelope.ip)
        {
            return Err(PairingError::InvalidText(format!(
                "INVITE 的邀请方 {} 不在本机地址簿；请确认粘贴的是同一网络、同一预留地址生成的 INVITE",
                envelope.ip
            ))
            .into());
        }
        Ok(roster)
    }

    /// Merge peers into the address book, then persist the new book.
    ///
    /// The merge happens on a clone, so a validation or write failure leaves
    /// the in-memory address book untouched *unless* the write failed after
    /// the rename. In that case the file may already hold the new table, so
    /// memory is reconciled from disk instead of keeping the old config (a
    /// later write must never resurrect the old peer table).
    ///
    /// Peers that are connected but whose earlier write failed are always
    /// included, so a merge built from a stale `self.config` cannot drop them.
    fn merge_peers_and_persist(&mut self, peers: &[VirtualIp]) -> Result<(), NetError> {
        let mut next = self.config.clone();
        roster::merge_peers(&mut next, peers)?;
        for peer in &self.unpersisted {
            if *peer != next.virtual_ip && !next.peers.iter().any(|known| known.virtual_ip == *peer)
            {
                next.peers.push(PeerConfig {
                    virtual_ip: *peer,
                    label: None,
                });
            }
        }
        next.validate()?;
        if next != self.config {
            if let Some(path) = self.config_path.clone() {
                // Only the peer table changes; handwritten `[log]` and runtime
                // `--virtual-ip/--tun-name/--mtu` overrides are preserved.
                if let Err(error) = self.persist_peers(&next.peers) {
                    // The rename may already have replaced the file: re-read
                    // it and make memory match disk before reporting failure.
                    self.reconcile_from_disk(&path);
                    self.prune_persisted();
                    return Err(error);
                }
            }
            self.config = next;
        }
        self.prune_persisted();
        Ok(())
    }

    /// Re-read the configuration file after a failed write so memory and disk
    /// cannot diverge. A read failure is logged; memory is left unchanged.
    fn reconcile_from_disk(&mut self, path: &std::path::Path) {
        match load_config(path) {
            Ok(config) => self.config = config,
            Err(error) => warn!(
                event = "config_reconcile_failed",
                category = "config",
                path = %path.display(),
                error = %error,
                "could not re-read the configuration after a failed write"
            ),
        }
    }

    /// Drop reservations and unpersisted markers for peers now in the config.
    fn prune_persisted(&mut self) {
        let persisted: HashSet<VirtualIp> = self
            .config
            .peers
            .iter()
            .map(|peer| peer.virtual_ip)
            .collect();
        // A roster merge or a successful connection commits the address into
        // the peer table; it must not also remain a pending reservation.
        if self.reservations.retain_unpersisted(&persisted) {
            if let Err(error) = self.persist_current_book() {
                warn!(
                    event = "reservation_prune_persist_failed",
                    category = "config",
                    error = %error,
                    "could not persist the reservation book after committing addresses"
                );
                self.reservation_error = Some(error.to_string());
            }
        }
        self.unpersisted_reservations
            .retain(|(_, assigned, _)| !persisted.contains(assigned));
        self.unpersisted.retain(|peer| !persisted.contains(peer));
    }

    fn start_pairing(&mut self, start: PairingStart) -> bool {
        let PairingStart {
            peer,
            kind,
            invite,
            roster,
            commit,
            origin,
            introduced_by,
            reply,
            success_prefix,
        } = start;
        let switching = self.embedded
            && kind == PromptKind::Reply
            && origin == PairingOrigin::Manual
            && self.sessions.records.get(&peer).is_some_and(|record| {
                record.state == SessionState::Pairing
                    && record.origin == PairingOrigin::Manual
                    && record.prompt == Some(PromptKind::Invite)
                    && !record.reply_accepted
            });
        let attempt =
            if self.embedded && self.sessions.state(peer) == SessionState::Pairing && !switching {
                Err(PairingError::NotReady("该成员正在配对，请先取消再重试".into()).into())
            } else {
                self.sessions.start_pairing(peer)
            };
        let (pairing_id, previous) = match attempt {
            Ok(started) => started,
            Err(error) => {
                // Ticket 037: a command that already reported a config-stage
                // success (e.g. `reserve ack`) still reports that success and
                // fails closed with the pairing error.
                if let Some(reply) = reply {
                    let _ = self.events.send(Event::Error(error.clone()));
                    let _ = reply.send(CommandOutcome {
                        events: success_prefix,
                        error: Some(error),
                        status: None,
                        invite_candidates: None,
                    });
                } else {
                    let _ = self.events.send(Event::Error(error));
                }
                return false;
            }
        };
        // A new pairing attempt supersedes any previous terminal failure
        // (ticket 050); it is still visible until the pairing actually starts.
        self.peer_failures.remove(&peer);
        if let Some(record) = self.sessions.get_mut(peer) {
            record.pending = reply;
            record.commit = commit;
            record.origin = origin;
            record.introduced_by = introduced_by;
            record.success_prefix = success_prefix;
        }
        let mut rollback = None;
        if switching {
            rollback = previous.map(Box::new);
        } else if let Some(mut previous) = previous {
            previous.abort_job();
            previous.resolve(CommandOutcome::failure(
                PairingError::NoActiveSession.into(),
            ));
        }
        info!(
            peer = %peer,
            event = "pairing_started",
            category = "pairing",
            origin = ?origin,
            "pairing flow started"
        );
        let _ = self.events.send(Event::PeerState {
            peer,
            state: SessionState::Pairing,
        });

        let feedback = self.feedback_tx.clone();
        let self_ip = self.config.virtual_ip;
        let backend = Arc::clone(&self.backend);
        let job = tokio::spawn(async move {
            let result = match (kind, invite, roster) {
                // Ticket 034: the creator's INVITE carries the address book
                // only; it never recommends a configuration address.
                (PromptKind::Invite, _, roster) => {
                    backend.create(peer, self_ip, roster, origin).await
                }
                (PromptKind::Reply, Some(invite), _) => backend.join(&invite, peer, self_ip).await,
                (PromptKind::Reply, None, _) => {
                    Err(NetError::Internal("missing invite text".to_string()))
                }
            };
            let _ = feedback.send(Feedback::PairingCreated {
                peer,
                pairing_id,
                kind,
                rollback,
                result,
            });
        });
        if let Some(record) = self.sessions.get_mut(peer) {
            record.job = Some(job);
        }
        true
    }

    fn submit_reply(
        &mut self,
        peer: VirtualIp,
        text: String,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        match self.submit_reply_inner(peer, &text) {
            Ok(code) => {
                let mut events = Vec::new();
                if let Some(code) = code {
                    let event = Event::PairingPrompt(PairingPrompt::ComparisonCode { peer, code });
                    events.push(event.clone());
                    let _ = self.events.send(event);
                }
                let _ = reply.send(CommandOutcome::success(events));
            }
            Err(error) => fail_command(&self.events, error, reply),
        }
    }

    /// Submit a REPLY without a CLI waiter (introduced pairing).
    fn submit_reply_inner(
        &mut self,
        peer: VirtualIp,
        text: &str,
    ) -> Result<Option<String>, NetError> {
        let Some(record) = self.sessions.records.get_mut(&peer) else {
            return Err(PairingError::NoActiveSession.into());
        };
        let answering = self.embedded && record.prompt == Some(PromptKind::Reply);
        if record.state != SessionState::Pairing
            && !(answering && record.state == SessionState::Connecting)
        {
            return Err(PairingError::NoActiveSession.into());
        }
        if record.reply_accepted {
            return Err(PairingError::NotReady("已接受该成员的应答".into()).into());
        }
        if answering {
            let Some(creator) = record.crossed_creator.as_mut() else {
                return Err(PairingError::NotReady(format!(
                    "请将本机应答发给 {peer}，由对方提交后等待连接。无需取消或重新邀请。"
                ))
                .into());
            };
            let envelope = decode_envelope(text)?;
            if envelope.roster.is_some() || envelope.assigned_ip.is_some() {
                return Err(
                    PairingError::InvalidText("请提交对方的应答，而不是邀请".into()).into(),
                );
            }
            let code = creator.flow.submit_reply(text)?;
            let creator = record
                .crossed_creator
                .take()
                .ok_or(PairingError::NoActiveSession)?;
            record.abort_job();
            record.pairing_id = self.sessions.next_pairing_id;
            self.sessions.next_pairing_id += 1;
            record.pairing = Some(creator.flow);
            record.commit = creator.commit;
            record.prompt = Some(PromptKind::Invite);
            record.reply_accepted = true;
            record.state = SessionState::Pairing;
            let _ = self.events.send(Event::PeerState {
                peer,
                state: SessionState::Pairing,
            });
            return Ok(code);
        }
        let Some(pairing) = record.pairing.as_mut() else {
            return Err(PairingError::NotReady("配对文本尚未生成".to_string()).into());
        };
        let code = pairing.submit_reply(text)?;
        record.reply_accepted = true;
        Ok(code)
    }

    fn confirm_pairing(
        &mut self,
        peer: VirtualIp,
        accept: bool,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        let mut reply = Some(reply);
        if let Err(error) = self.confirm_pairing_inner(peer, accept, &mut reply) {
            match reply.take() {
                Some(reply) => fail_command(&self.events, error, reply),
                None => {
                    let _ = self.events.send(Event::Error(error));
                }
            }
        }
    }

    /// Confirm (or reject) a pairing. `reply` is the CLI command waiter; it is
    /// absent for automatically introduced pairings.
    fn confirm_pairing_inner(
        &mut self,
        peer: VirtualIp,
        accept: bool,
        reply: &mut Option<oneshot::Sender<CommandOutcome>>,
    ) -> Result<(), NetError> {
        let idle_event = Event::PeerState {
            peer,
            state: SessionState::Idle,
        };
        let Some(record) = self.sessions.get_mut(peer) else {
            return Err(PairingError::NoActiveSession.into());
        };
        if record.state != SessionState::Pairing {
            return Err(PairingError::NoActiveSession.into());
        }
        if !accept {
            info!(
                peer = %peer,
                event = "pairing_rejected",
                category = "pairing",
                "operator rejected the comparison code"
            );
            record.abort_job();
            record.resolve(CommandOutcome::failure(PairingError::Rejected.into()));
            record.pairing = None;
            record.crossed_creator = None;
            record.commit = None;
            record.state = SessionState::Idle;
            let _ = self.events.send(idle_event.clone());
            if let Some(reply) = reply.take() {
                let _ = reply.send(CommandOutcome::failure(PairingError::Rejected.into()));
            }
            return Ok(());
        }
        let Some(mut pairing) = record.pairing.take() else {
            return Err(PairingError::NotReady("配对文本尚未生成".to_string()).into());
        };
        if pairing.comparison_code().is_none() {
            record.pairing = Some(pairing);
            return Err(PairingError::NotReady("比较码尚未就绪".to_string()).into());
        }
        if let Err(error) = pairing.confirm() {
            record.crossed_creator = None;
            record.state = SessionState::Failed;
            record.commit = None;
            let _ = self.events.send(Event::PeerState {
                peer,
                state: SessionState::Failed,
            });
            return Err(error);
        }

        info!(
            peer = %peer,
            event = "pairing_confirmed",
            category = "pairing",
            "comparison code accepted; connecting transport"
        );
        record.abort_job();
        record.state = SessionState::Connecting;
        let pairing_id = record.pairing_id;
        let connecting = Event::PeerState {
            peer,
            state: SessionState::Connecting,
        };
        let _ = self.events.send(connecting.clone());
        if let Some(reply) = reply.take() {
            if self.embedded {
                let _ = reply.send(CommandOutcome::success(vec![connecting]));
            } else {
                record.pending = Some(reply);
            }
        }

        let feedback = self.feedback_tx.clone();
        let job = tokio::spawn(async move {
            // The SDK worker keeps its own `Arc`; the actor only sees the
            // packet link and never stores an SDK type (SPEC §4.2).
            let result = pairing.connect().await;
            let _ = feedback.send(Feedback::Connected {
                peer,
                pairing_id,
                result,
            });
        });
        if let Some(record) = self.sessions.get_mut(peer) {
            record.job = Some(job);
        }
        Ok(())
    }

    fn handle_cancel_pairing(&mut self, peer: VirtualIp, reply: oneshot::Sender<CommandOutcome>) {
        if let Some(event) = self.cancel_active_pairing(peer) {
            let _ = reply.send(CommandOutcome::success(vec![event]));
        } else if self.sessions.state(peer) == SessionState::Idle {
            let _ = reply.send(CommandOutcome::default());
        } else {
            fail_command(&self.events, PairingError::NoActiveSession.into(), reply);
        }
    }

    async fn handle_disconnect(&mut self, peer: VirtualIp, reply: oneshot::Sender<CommandOutcome>) {
        if let Err(error) = ensure_disconnectable(self.sessions.state(peer)) {
            return fail_command(&self.events, error, reply);
        }
        // Tell the peer before tearing the link down so it closes this session
        // instead of reconnecting forever (ticket 040). Best effort only.
        self.announce_going_away(&[peer], GoingAwayReason::Disconnect)
            .await;
        let generation = self
            .data_plane
            .as_ref()
            .and_then(|plane| plane.stats(peer))
            .map(|stats| stats.generation);
        if let Some(generation) = generation {
            info!(
                peer = %peer,
                session_generation = generation,
                event = "disconnected",
                category = "session",
                "peer disconnected by user"
            );
        } else {
            info!(
                peer = %peer,
                event = "disconnected",
                category = "session",
                "peer disconnected by user"
            );
        }
        let closed = Event::PeerState {
            peer,
            state: SessionState::Closed,
        };
        self.close_peer(peer);
        let _ = self.events.send(closed.clone());
        let _ = reply.send(CommandOutcome::success(vec![closed]));
    }

    async fn handle_disconnect_all(&mut self, reply: oneshot::Sender<CommandOutcome>) {
        let peers: Vec<VirtualIp> = self
            .sessions
            .records
            .iter()
            .filter(|(_, record)| ensure_disconnectable(record.state).is_ok())
            .map(|(peer, _)| *peer)
            .collect();
        // Every active peer gets one direct notice before any link closes
        // (ticket 040); full mesh means this is a broadcast without a relay.
        self.announce_going_away(&peers, GoingAwayReason::Disconnect)
            .await;
        let count = peers.len();
        let mut events = Vec::new();
        for peer in peers {
            info!(
                peer = %peer,
                event = "disconnected",
                category = "session",
                "peer disconnected by disconnect --all"
            );
            self.close_peer(peer);
            let event = Event::PeerState {
                peer,
                state: SessionState::Closed,
            };
            let _ = self.events.send(event.clone());
            events.push(event);
        }
        info!(
            event = "disconnect_all",
            category = "session",
            peers = count,
            "all sessions disconnected; TUN kept alive"
        );
        let _ = reply.send(CommandOutcome::success(events));
    }

    fn close_peer(&mut self, peer: VirtualIp) {
        // A local disconnect clears the terminal-failure explanation.
        self.peer_failures.remove(&peer);
        if let Some(mut record) = self.sessions.records.remove(&peer) {
            record.abort_job();
            record.resolve(CommandOutcome::failure(NetError::Internal(
                "session closed".to_string(),
            )));
        }
        self.controls.remove(&peer);
        self.introductions.remove(&peer);
        if let Some(plane) = self.data_plane.as_ref() {
            plane.remove_peer(peer);
        }
        let mut record = PeerRecord::idle();
        record.state = SessionState::Closed;
        self.sessions.records.insert(peer, record);
    }

    /// Whether a member is a known connection target: a configured peer or an
    /// address with a live session. Identity is not required for the per-run
    /// intents (断开/彻底断开); the persistent ban stays `MemberId`-keyed.
    fn is_known_connection_target(&self, peer: VirtualIp) -> bool {
        self.config
            .peers
            .iter()
            .any(|entry| entry.virtual_ip == peer)
            || self
                .sessions
                .records
                .get(&peer)
                .is_some_and(|record| record.state != SessionState::Idle)
    }

    /// The effective local intent shown by `status` for a peer.
    fn effective_intent(&self, peer: VirtualIp) -> Option<ConnectionIntent> {
        if self.is_banned(peer) {
            return Some(ConnectionIntent::Banned);
        }
        match self.intents.get(&peer) {
            Some(state) if state.detached => Some(ConnectionIntent::Detached),
            Some(state) if state.paused => Some(ConnectionIntent::Disconnected),
            _ => None,
        }
    }

    /// Whether an automatic (non-consensual) connection may start for `peer`.
    ///
    /// Automatic introduction can neither lift a pause/detach nor bypass a ban
    /// (decisions Q49/Q71, ticket 23).
    fn intent_automatic_connect_allowed(&self, peer: VirtualIp) -> bool {
        !self.is_banned(peer)
            && !self
                .intents
                .get(&peer)
                .is_some_and(|state| state.paused || state.detached)
    }

    /// Whether a 断开 intent keeps the control channel alive when the data
    /// link closes (ticket 23). Only a plain disconnect (`paused && !detached`)
    /// does; a detach/ban or an ordinary close drops the control channel.
    fn intent_keeps_control(&self, peer: VirtualIp) -> bool {
        !self.is_banned(peer)
            && self
                .intents
                .get(&peer)
                .is_some_and(|state| state.paused && !state.detached)
    }

    /// Set a connection intent for a known member (ticket 23).
    ///
    /// `Disconnected` removes the data-plane link (game data stops both ways)
    /// but keeps the authenticated control channel; `Detached` also drops the
    /// control channel; `Banned` drops both and records a local ban that blocks
    /// every further connection attempt until [`Self::handle_clear_intent`].
    async fn handle_set_intent(
        &mut self,
        peer: VirtualIp,
        intent: ConnectionIntent,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        if !self.is_known_connection_target(peer) {
            return fail_command(
                &self.events,
                ConfigError::NotConfiguredPeer(peer.get()).into(),
                reply,
            );
        }
        // An in-flight pairing must not complete after the intent is set: it
        // would otherwise re-add the data link (or control) and bypass the
        // user's decision. `cancel_active_pairing` is a no-op for a peer that
        // is already Connected, which the branches below handle directly.
        self.cancel_active_pairing(peer);
        match intent {
            ConnectionIntent::Disconnected => {
                // Stop game data only; the control channel survives for
                // public-change sync.
                if let Some(plane) = self.data_plane.as_ref() {
                    plane.remove_peer(peer);
                }
                let state = self.intents.entry(peer).or_default();
                state.paused = true;
                info!(
                    peer = %peer,
                    intent = "disconnected",
                    event = "connection_intent",
                    category = "session",
                    "peer data paused; control kept"
                );
            }
            ConnectionIntent::Detached => {
                if let Some(plane) = self.data_plane.as_ref() {
                    plane.remove_peer(peer);
                }
                self.controls.remove(&peer);
                let state = self.intents.entry(peer).or_default();
                state.paused = true;
                state.detached = true;
                info!(
                    peer = %peer,
                    intent = "detached",
                    event = "connection_intent",
                    category = "session",
                    "peer data and direct control paused"
                );
            }
            ConnectionIntent::Banned => {
                if let Some(plane) = self.data_plane.as_ref() {
                    plane.remove_peer(peer);
                }
                self.controls.remove(&peer);
                self.introductions.remove(&peer);
                self.banned.insert(peer);
                if let Some(member_id) = self.directory_member_id(peer) {
                    self.banned_members.insert(member_id.hex());
                    if let Some((store, network_id)) = self.persistent_intent_context() {
                        if let Err(error) = store.ban(&network_id, &member_id) {
                            warn!(
                                peer = %peer,
                                event = "connection_intent_persist_failed",
                                category = "session",
                                error = %error,
                                "ban kept in memory but could not be persisted across restart"
                            );
                            let error = NetError::Config(error);
                            let _ = self.events.send(Event::Error(error.clone()));
                            let _ = reply.send(CommandOutcome::failure(error));
                            return;
                        }
                    }
                }
                info!(
                    peer = %peer,
                    intent = "banned",
                    event = "connection_intent",
                    category = "session",
                    "peer connection banned"
                );
            }
        }
        let _ = reply.send(CommandOutcome::default());
    }

    /// Explicitly lift a local connection intent (ticket 23): consent to resume
    /// after a disconnect/detach and remove a ban.
    async fn handle_clear_intent(
        &mut self,
        peer: VirtualIp,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        // An unknown target is an error; a known peer with nothing set is a
        // no-op success (mirrors `CancelPairing` on an idle peer).
        if !self.is_known_connection_target(peer) {
            return fail_command(
                &self.events,
                ConfigError::NotConfiguredPeer(peer.get()).into(),
                reply,
            );
        }
        if let Some(member_id) = self.directory_member_id(peer) {
            if let Some((store, network_id)) = self.persistent_intent_context() {
                if let Err(error) = store.lift(&network_id, &member_id) {
                    warn!(
                        peer = %peer,
                        event = "connection_intent_lift_failed",
                        category = "session",
                        error = %error,
                        "could not lift the persisted ban"
                    );
                    let error = NetError::Config(error);
                    let _ = self.events.send(Event::Error(error.clone()));
                    let _ = reply.send(CommandOutcome::failure(error));
                    return;
                }
            }
            self.banned_members.remove(&member_id.hex());
        }
        self.banned.remove(&peer);
        self.intents.remove(&peer);
        info!(
            peer = %peer,
            event = "connection_intent_cleared",
            category = "session",
            "connection intent cleared"
        );
        let _ = reply.send(CommandOutcome::default());
    }

    async fn handle_feedback(&mut self, feedback: Feedback) {
        match feedback {
            Feedback::PairingCreated {
                peer,
                pairing_id,
                kind,
                rollback,
                result,
            } => {
                let current = self.sessions.records.get(&peer).is_some_and(|record| {
                    record.pairing_id == pairing_id && record.state == SessionState::Pairing
                });
                if !current {
                    return;
                }
                let origin = self
                    .sessions
                    .records
                    .get(&peer)
                    .map(|record| record.origin)
                    .unwrap_or_default();
                match result {
                    Ok((pairing, text)) => {
                        debug!(
                            peer = %peer,
                            event = "pairing_text_ready",
                            category = "pairing",
                            "pairing text is ready (text is never logged)"
                        );
                        let code = pairing.comparison_code().map(str::to_owned);
                        if origin == PairingOrigin::Manual {
                            let mut events = Vec::new();
                            let prompt = match kind {
                                PromptKind::Invite => PairingPrompt::Invite { peer, text },
                                PromptKind::Reply => PairingPrompt::Reply { peer, text },
                            };
                            let prompt_event = Event::PairingPrompt(prompt);
                            events.push(prompt_event.clone());
                            let _ = self.events.send(prompt_event);
                            if let Some(code) = code {
                                let event = Event::PairingPrompt(PairingPrompt::ComparisonCode {
                                    peer,
                                    code,
                                });
                                events.push(event.clone());
                                let _ = self.events.send(event);
                            }
                            if let Some(record) = self.sessions.get_mut(peer) {
                                record.pairing = Some(pairing);
                                record.prompt = Some(kind);
                                if self.config.virtual_ip < peer {
                                    record.crossed_creator = rollback.and_then(|previous| {
                                        Some(CrossedCreator {
                                            flow: previous.pairing?,
                                            commit: previous.commit,
                                        })
                                    });
                                }
                                record.job = None;
                                // Ticket 037: prefix with earlier-stage events
                                // from the same command (e.g. the `reserve
                                // ack` acknowledgement).
                                let mut all = std::mem::take(&mut record.success_prefix);
                                all.extend(events);
                                record.resolve(CommandOutcome::success(all));
                            }
                        } else {
                            if let Some(record) = self.sessions.get_mut(peer) {
                                record.pairing = Some(pairing);
                                record.job = None;
                            }
                            self.dispatch_introduced_text(peer, kind, text).await;
                        }
                    }
                    Err(error) => {
                        if let Some(previous) = rollback {
                            if let Some(record) = self.sessions.get_mut(peer) {
                                record.resolve(CommandOutcome::failure(error.clone()));
                                *record = *previous;
                                record.pairing_id = pairing_id;
                            }
                            let _ = self.events.send(Event::Error(error));
                            return;
                        }
                        let duration_ms = self.sessions.elapsed_ms(peer).unwrap_or(0);
                        warn!(
                            peer = %peer,
                            event = "pairing_failed",
                            category = error.category(),
                            duration_ms,
                            error = %error,
                            "pairing failed"
                        );
                        if let Some(record) = self.sessions.get_mut(peer) {
                            record.abort_job();
                            record.pairing = None;
                            record.job = None;
                            record.commit = None;
                            record.state = SessionState::Failed;
                            // Ticket 037: when the failed pairing belonged to
                            // a command that already persisted a config-stage
                            // success (`reserve ack`), keep that success in the
                            // outcome and make the error actionable.
                            let prefix = std::mem::take(&mut record.success_prefix);
                            if prefix.is_empty() {
                                record.resolve(CommandOutcome::failure(error.clone()));
                            } else {
                                let actionable = ConfigError::Reservation(format!(
                                    "预留已确认并写入文件，但连接 INVITE 生成失败：{error}；\
                                     请确认引擎已启动并完成 roster/预留快照同步，再执行 invite {} 生成连接 INVITE。",
                                    peer
                                ));
                                record.resolve(CommandOutcome {
                                    events: prefix,
                                    error: Some(actionable.into()),
                                    status: None,
                                    invite_candidates: None,
                                });
                            }
                        }
                        if origin == PairingOrigin::Introduced {
                            let introducer = self.control_introducer(peer);
                            self.fail_introduction(peer, introducer, error);
                        } else {
                            let _ = self.events.send(Event::Error(error.clone()));
                            let _ = self.events.send(Event::PeerState {
                                peer,
                                state: SessionState::Failed,
                            });
                        }
                    }
                }
            }
            Feedback::Connected {
                peer,
                pairing_id,
                result,
            } => {
                let current = self.sessions.records.get(&peer).is_some_and(|record| {
                    record.pairing_id == pairing_id && record.state == SessionState::Connecting
                });
                if !current {
                    // A superseded/cancelled connection: dropping the link
                    // shuts its managed worker down.
                    return;
                }
                let (origin, introduced_by) = self
                    .sessions
                    .records
                    .get(&peer)
                    .map(|record| (record.origin, record.introduced_by))
                    .unwrap_or((PairingOrigin::Manual, None));
                match result {
                    Ok(link) => {
                        // Ticket 021: take the control handle before the link
                        // moves into the data-plane task.
                        let control = link.control();
                        if let Some(plane) = self.data_plane.as_ref() {
                            plane.add_peer(peer, link);
                        }
                        if let Some(control) = control {
                            self.attach_control(peer, control);
                            // Exchange reservation snapshots immediately after
                            // the authenticated control channel is up; new
                            // allocation waits for this sync (ticket 033).
                            self.send_reservation_snapshot(peer).await;
                        }
                        let generation = self
                            .data_plane
                            .as_ref()
                            .and_then(|plane| plane.stats(peer))
                            .map(|stats| stats.generation)
                            .unwrap_or(0);
                        let duration_ms = self.sessions.elapsed_ms(peer).unwrap_or(0);
                        info!(
                            peer = %peer,
                            session_generation = generation,
                            event = "connected",
                            category = "session",
                            duration_ms,
                            origin = ?origin,
                            "peer connected"
                        );
                        let commit = if let Some(record) = self.sessions.get_mut(peer) {
                            record.state = SessionState::Connected;
                            record.crossed_creator = None;
                            record.job = None;
                            // A successful (re)connection clears any earlier
                            // graceful-leave marker (ticket 040) and terminal
                            // failure explanation (ticket 050).
                            record.remote_left = None;
                            self.peer_failures.remove(&peer);
                            record.commit.take()
                        } else {
                            None
                        };
                        // Ticket 026/027/032: persist BEFORE reporting
                        // success. Only a successful write may resolve the
                        // command as success or broadcast the roster.
                        let persist_result = match commit {
                            Some(peers) => self.merge_peers_and_persist(&peers),
                            None => Ok(()),
                        };
                        let persisted = persist_result.is_ok();
                        match persist_result {
                            Ok(()) => {
                                self.unpersisted.remove(&peer);
                                // The successful merge promoted the reserved
                                // address to a persisted peer and already
                                // removed it from the reservation table.
                                let event = Event::PeerState {
                                    peer,
                                    state: SessionState::Connected,
                                };
                                // The CLI reads this outcome directly, so the
                                // sequenced stream needs its own copy.
                                self.events.send_sequenced_only(event.clone());
                                if let Some(record) = self.sessions.get_mut(peer) {
                                    record.resolve(CommandOutcome::success(vec![event]));
                                }
                            }
                            Err(error) => {
                                // The transport is up even though the book was
                                // not written. Never let `status` hide it, and
                                // keep it protected from stale merges (the
                                // reservation is also kept, matching the
                                // existing failed-write policy).
                                if !self
                                    .config
                                    .peers
                                    .iter()
                                    .any(|known| known.virtual_ip == peer)
                                {
                                    self.unpersisted.insert(peer);
                                }
                                let error = NetError::Config(ConfigError::Persist(format!(
                                    "peer {peer} 已连接，但地址簿未保存：{error}；请修复配置权限后重试，或断开该 peer"
                                )));
                                warn!(
                                    peer = %peer,
                                    event = "roster_commit_failed",
                                    category = "pairing",
                                    error = %error,
                                    "connected but could not persist the address book"
                                );
                                if let Some(record) = self.sessions.get_mut(peer) {
                                    record.resolve(CommandOutcome::failure(error.clone()));
                                }
                                let _ = self.events.send(Event::Error(error));
                            }
                        }
                        // The engine independently broadcasts `Connected`.
                        // Announce it in both outcomes: the link is usable.
                        let _ = self.events.send(Event::PeerState {
                            peer,
                            state: SessionState::Connected,
                        });
                        let session_id = self
                            .introductions
                            .remove(&peer)
                            .map(|session| session.session_id().to_string())
                            .unwrap_or_default();
                        self.intro_attempts.remove(&peer);
                        self.intro_next_at.remove(&peer);
                        self.intro_tried_introducers.remove(&peer);
                        if origin == PairingOrigin::Introduced {
                            let introducer =
                                introduced_by.unwrap_or_else(|| self.control_introducer(peer));
                            self.introduced_by.insert(peer, introducer);
                            if persisted {
                                self.intro_stats.succeeded =
                                    self.intro_stats.succeeded.saturating_add(1);
                                info!(
                                    peer = %peer,
                                    introducer = %introducer,
                                    session = %session_id,
                                    event = "introduction_succeeded",
                                    category = "introduction",
                                    "introduced peer connected; comparison code auto-accepted (trust the introducer)"
                                );
                                let _ = self.events.send(Event::IntroductionSucceeded {
                                    peer,
                                    introducer,
                                    session_id,
                                });
                            }
                        }
                        if persisted {
                            self.broadcast_roster().await;
                            self.evaluate_introductions().await;
                        }
                    }
                    Err(error) => {
                        let duration_ms = self.sessions.elapsed_ms(peer).unwrap_or(0);
                        warn!(
                            peer = %peer,
                            event = "connection_failed",
                            category = error.category(),
                            duration_ms,
                            error = %error,
                            "peer connection failed"
                        );
                        if let Some(record) = self.sessions.get_mut(peer) {
                            record.state = SessionState::Failed;
                            record.crossed_creator = None;
                            record.job = None;
                            record.commit = None;
                            record.resolve(CommandOutcome::failure(error.clone()));
                        }
                        if self.embedded && origin == PairingOrigin::Manual {
                            self.peer_failures.insert(peer, error.clone());
                        }
                        if origin == PairingOrigin::Introduced {
                            let introducer =
                                introduced_by.unwrap_or_else(|| self.control_introducer(peer));
                            self.fail_introduction(peer, introducer, error);
                        } else {
                            let _ = self.events.send(Event::Error(error.clone()));
                            let _ = self.events.send(Event::PeerState {
                                peer,
                                state: SessionState::Failed,
                            });
                        }
                    }
                }
            }
            Feedback::Control {
                channel_from,
                message,
            } => {
                self.handle_control(channel_from, message).await;
            }
        }
    }

    /// The introducer recorded for an in-flight/successful introduction.
    fn control_introducer(&self, peer: VirtualIp) -> VirtualIp {
        self.introductions
            .get(&peer)
            .map(IntroSession::introducer)
            .or_else(|| self.introduced_by.get(&peer).copied())
            .unwrap_or(peer)
    }

    /// Roster carried by an already generated INVITE.
    ///
    /// The `PairOffer` roster must equal the roster the target decodes from the
    /// INVITE; reading the live address book here can race with a roster merge
    /// after the INVITE was created. Legacy INVITEs without a roster fall back
    /// to the current address book.
    fn offer_roster(invite: &str, address_book: Vec<VirtualIp>) -> Vec<VirtualIp> {
        decode_envelope(invite)
            .ok()
            .and_then(|envelope| envelope.roster)
            .unwrap_or(address_book)
    }

    /// Export-safe member directory snapshot, if this runtime runs one.
    fn directory_snapshot(&self) -> Option<Vec<PublicMember>> {
        self.member_directory
            .as_ref()
            .and_then(|directory| directory.public_members().ok())
    }

    /// Resolve a member identity from the directory by virtual address.
    fn directory_member_id(&self, address: VirtualIp) -> Option<MemberId> {
        self.directory_snapshot()?
            .iter()
            .find(|entry| entry.address == address)
            .and_then(|entry| MemberId::from_hex(&entry.id).ok())
    }

    /// This device's authenticated identity, supplied or resolved from the
    /// directory entry bound to this node's configured address.
    fn effective_self_member_id(&self) -> Option<MemberId> {
        self.self_member_id
            .or_else(|| self.directory_member_id(self.config.virtual_ip))
    }

    /// Whether this device may invite new members under the local membership
    /// policy (ticket 22).
    ///
    /// Returns `Ok(())` when no identity context is present (v0.1 CLI and
    /// address-only tests). With a directory and a self identity, a closed
    /// invite permission refuses a non-creator member before any pairing
    /// state is created.
    fn ensure_member_can_invite(&self) -> Result<(), NetError> {
        let (Some(directory), Some(self_id)) = (
            self.member_directory.as_ref(),
            self.effective_self_member_id(),
        ) else {
            return Ok(());
        };
        match directory.can_invite(self_id) {
            Ok(true) => Ok(()),
            Ok(false) => Err(ConfigError::Membership(
                "网络创建者已关闭成员邀请权限，只有创建者可以邀请新成员".to_string(),
            )
            .into()),
            Err(error) => Err(error.into()),
        }
    }

    /// Persistent intent store plus network id, when this runtime carries a
    /// member directory and its own identity (ticket 23). Without that context
    /// (v0.1 CLI / address-only tests) bans stay in memory only.
    fn persistent_intent_context(&self) -> Option<(IntentStore, String)> {
        let directory = self.member_directory.as_ref()?;
        self.effective_self_member_id()?;
        Some((
            IntentStore::new(directory.data_dir()),
            directory.network_id().to_string(),
        ))
    }

    /// Load persistent `MemberId`-keyed bans from [`IntentStore`] into the
    /// in-memory sets (ticket 23), mapping each banned id to its directory
    /// address when known.
    ///
    /// A read failure is logged and leaves the in-memory state unchanged; it
    /// never silently treats an unreadable store as "no bans".
    fn reload_persistent_bans(&mut self) {
        self.banned.clear();
        self.banned_members.clear();
        let Some((store, network_id)) = self.persistent_intent_context() else {
            return;
        };
        let ids = match store.list_banned(&network_id) {
            Ok(ids) => ids,
            Err(error) => {
                warn!(
                    event = "connection_intent_unavailable",
                    category = "session",
                    error = %error,
                    "connection intent file is unreadable; persistent bans were not loaded"
                );
                return;
            }
        };
        for id in ids {
            if let Ok(member_id) = MemberId::from_hex(&id) {
                if let Some(member) = self
                    .member_directory
                    .as_ref()
                    .and_then(|directory| directory.resolve(member_id).ok().flatten())
                {
                    self.banned.insert(member.address());
                }
            }
            self.banned_members.insert(id);
        }
    }

    /// Whether `peer` is locally banned (禁止连接), including bans loaded from
    /// the persistent `MemberId`-keyed store (ticket 23).
    fn is_banned(&self, peer: VirtualIp) -> bool {
        self.banned.contains(&peer)
            || self
                .directory_member_id(peer)
                .is_some_and(|id| self.banned_members.contains(&id.hex()))
    }

    /// Resolve the coordinated path to `target` using ticket 24's assisted
    /// decisions (identity-ordered common online members, directory-resolved
    /// target). Returns `None` when no identity-aware path is available.
    fn assisted_plan(&self, target: VirtualIp) -> Option<AssistedPlan> {
        self.effective_self_member_id()?;
        let directory = self.directory_snapshot()?;
        let target_id = directory
            .iter()
            .find(|entry| entry.address == target)
            .and_then(|entry| MemberId::from_hex(&entry.id).ok())?;
        let connected: Vec<VirtualIp> = self.controls.keys().copied().collect();
        let roster = self.rosters.get(&target).map(Vec::as_slice);
        let online: Vec<OnlineMember> = connected
            .iter()
            .copied()
            .filter_map(|address| {
                directory
                    .iter()
                    .find(|entry| entry.address == address)
                    .and_then(|entry| MemberId::from_hex(&entry.id).ok())
                    .map(|id| OnlineMember::new(id, address))
            })
            .collect();
        let mut coordinators = match classify(target_id, &directory, &online, roster) {
            Reachability::Reachable(AssistedPath::Coordinated { coordinators, .. }) => coordinators
                .into_iter()
                .map(|member| member.address)
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        if coordinators.is_empty() {
            // Connected peers without a directory identity still cannot be the
            // basis for identity; the address-level ordering is only a
            // fallback for peers the directory has not named yet.
            coordinators = coordinator_candidates(target, &connected, roster);
        }
        coordinators.retain(|address| *address != target);
        if coordinators.is_empty() {
            return None;
        }
        Some(AssistedPlan { coordinators })
    }

    /// Classify how this node can reach `target` (ticket 24), exposing the
    /// `Unreachable` / `NoDirectPath` / `ManualExchange` distinction that
    /// [`Self::assisted_plan`] discards when no coordinated path exists.
    ///
    /// Returns `None` when this runtime has no identity context (v0.1 CLI /
    /// tests without directory or self identity).
    fn assisted_reachability(&self, target: VirtualIp) -> Option<Reachability> {
        let directory = self.directory_snapshot()?;
        self.effective_self_member_id()?;
        let Some(target_id) = directory
            .iter()
            .find(|entry| entry.address == target)
            .and_then(|entry| MemberId::from_hex(&entry.id).ok())
        else {
            return Some(Reachability::Unreachable);
        };
        let connected: Vec<VirtualIp> = self.controls.keys().copied().collect();
        let roster = self.rosters.get(&target).map(Vec::as_slice);
        let online: Vec<OnlineMember> = connected
            .iter()
            .copied()
            .filter_map(|address| {
                directory
                    .iter()
                    .find(|entry| entry.address == address)
                    .and_then(|entry| MemberId::from_hex(&entry.id).ok())
                    .map(|id| OnlineMember::new(id, address))
            })
            .collect();
        let tried = self.intro_tried_introducers.get(&target);
        let all_tried = |addresses: &[VirtualIp]| {
            !addresses.is_empty()
                && addresses
                    .iter()
                    .all(|address| tried.is_some_and(|set| set.contains(address)))
        };
        Some(match classify(target_id, &directory, &online, roster) {
            Reachability::Reachable(AssistedPath::Coordinated {
                target_address,
                coordinators,
            }) => {
                let addresses: Vec<VirtualIp> =
                    coordinators.iter().map(|member| member.address).collect();
                if all_tried(&addresses) {
                    Reachability::NoDirectPath
                } else {
                    Reachability::Reachable(AssistedPath::Coordinated {
                        target_address,
                        coordinators,
                    })
                }
            }
            Reachability::Unreachable => Reachability::Unreachable,
            Reachability::ManualExchange | Reachability::NoDirectPath => {
                let candidates = coordinator_candidates(target, &connected, roster);
                if all_tried(&candidates) {
                    Reachability::NoDirectPath
                } else {
                    Reachability::ManualExchange
                }
            }
        })
    }

    /// Ordered coordinator addresses for an automatic/eager introduction.
    fn coordinator_candidates_for(&self, target: VirtualIp) -> Vec<VirtualIp> {
        if let Some(plan) = self.assisted_plan(target) {
            return plan.coordinators;
        }
        let connected: Vec<VirtualIp> = self.controls.keys().copied().collect();
        let roster = self.rosters.get(&target).map(Vec::as_slice);
        coordinator_candidates(target, &connected, roster)
    }

    /// Whether this node is the deterministic initiator for `target`.
    ///
    /// With identities on both sides (ticket 15 + directory) the role is the
    /// identity-ordered [`pair_role`] rule from ticket 24, so any IP order can
    /// initiate and simultaneous requests converge. Without identities, keep
    /// the v0.1 smaller-IP rule.
    fn introduction_initiator_for(&self, target: VirtualIp) -> bool {
        match (
            self.effective_self_member_id(),
            self.directory_member_id(target),
        ) {
            (Some(local), Some(remote)) => pair_role(local, remote) == PairRole::Creator,
            _ => is_deterministic_creator(self.config.virtual_ip, target),
        }
    }

    /// Validate the identity fields of an introduced `PairOffer` (ticket 24/43).
    ///
    /// The coordinator is never the basis for identity: the target id must
    /// name this node when known, and a creator id must match the directory
    /// entry and the SDK INVITE certificate when those are available. Legacy
    /// offers without identities remain decodable and accepted.
    fn validate_pair_offer_identity(&self, offer: &ValidatedPairOffer) -> Result<(), String> {
        if !offer.target_id.is_empty() {
            let Ok(target_id) = MemberId::from_hex(&offer.target_id) else {
                return Err("invalid target identity".to_string());
            };
            if let Some(self_id) = self.effective_self_member_id() {
                if target_id != self_id {
                    return Err("offer targets another member".to_string());
                }
            }
        }
        if !offer.creator_id.is_empty() {
            let Ok(claim) = MemberId::from_hex(&offer.creator_id) else {
                return Err("invalid creator identity".to_string());
            };
            if let Some(known) = self.directory_member_id(offer.creator) {
                if known != claim {
                    return Err("offer creator identity differs from the directory".to_string());
                }
            }
            // Bind to the SDK certificate when the INVITE is a real SDK one;
            // the mock/legacy envelopes used in tests carry no certificate.
            // The offer carries the `p2pnet1` envelope, so decode it first;
            // `verify_peer_identity` is the shared certificate-bound check.
            if let Ok(envelope) = decode_envelope(&offer.invite) {
                if let Ok(certificate_id) = MemberId::from_invite(&envelope.sdk, now_secs()) {
                    if !verify_peer_identity(claim, certificate_id.digest()) {
                        return Err("offer creator identity differs from the invite certificate"
                            .to_string());
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether an incoming offer should replace our own outgoing creator offer
    /// (ticket 24 simultaneous-request convergence).
    fn incoming_offer_wins(&self, offer: &ValidatedPairOffer) -> bool {
        let Some(local) = self.effective_self_member_id() else {
            return false;
        };
        let Ok(remote) = MemberId::from_hex(&offer.creator_id) else {
            return false;
        };
        pair_role(local, remote) == PairRole::Target
    }

    /// Drop our outgoing creator introduction in favour of the winning
    /// incoming offer, so only one connection is attempted.
    fn abandon_outgoing_introduction(&mut self, peer: VirtualIp) {
        self.introductions.remove(&peer);
        self.introduced_by.remove(&peer);
        self.intro_tried_introducers.remove(&peer);
        if let Some(record) = self.sessions.records.get_mut(&peer) {
            record.abort_job();
            record.pairing = None;
            record.job = None;
            record.commit = None;
            record.crossed_creator = None;
        }
        self.sessions.records.remove(&peer);
    }

    /// Send the appropriate control message after pairing text is ready.
    async fn dispatch_introduced_text(&mut self, peer: VirtualIp, kind: PromptKind, text: String) {
        let Some(session) = self.introductions.get(&peer).cloned() else {
            return;
        };
        match (kind, session) {
            (
                PromptKind::Invite,
                IntroSession::Creator {
                    target,
                    introducer,
                    session_id,
                },
            ) if target == peer => {
                let roster = Self::offer_roster(&text, roster::address_book(&self.config));
                let creator_id = self
                    .effective_self_member_id()
                    .map(|id| id.hex())
                    .unwrap_or_default();
                let target_id = self
                    .directory_member_id(target)
                    .map(|id| id.hex())
                    .unwrap_or_default();
                let message = self.next_message(
                    target,
                    ControlBody::PairOffer {
                        session_id,
                        invite: text,
                        roster,
                        creator_id,
                        target_id,
                    },
                );
                if self.send_control(introducer, &message).await.is_err() {
                    let error = NetError::Internal(
                        "could not send the pair offer to the introducer".to_string(),
                    );
                    self.fail_introduction(target, introducer, error);
                }
            }
            (
                PromptKind::Reply,
                IntroSession::Target {
                    creator,
                    introducer,
                    session_id,
                },
            ) if creator == peer => {
                let message = self.next_message(
                    creator,
                    ControlBody::PairAnswer {
                        session_id,
                        reply: text,
                    },
                );
                if self.send_control(introducer, &message).await.is_err() {
                    let error = NetError::Internal("could not send the pair answer".to_string());
                    self.fail_introduction(creator, introducer, error);
                }
            }
            _ => {}
        }
    }

    async fn handle_control(&mut self, channel_from: VirtualIp, message: ControlMessage) {
        if !self.dedup.record(message.from, &message.msg_id) {
            self.intro_stats.replays = self.intro_stats.replays.saturating_add(1);
            debug!(
                peer = %message.from,
                channel_from = %channel_from,
                msg_id = %message.msg_id,
                replays = self.intro_stats.replays,
                event = "control_replay_dropped",
                category = "introduction",
                "dropped a replayed control message"
            );
            return;
        }
        let self_ip = self.config.virtual_ip;
        if message.from == self_ip {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        }

        // Introducer role: forward exactly once to the final recipient. The
        // author may be unknown locally; the target validates the offer.
        if message.to != self_ip {
            self.forward_control(channel_from, message).await;
            return;
        }

        // A PairOffer addressed to this node may name a creator that is not in
        // the local address book yet; `handle_pair_offer` validates it and
        // merges the offered roster. An AddressReservation may have been
        // forwarded by a connected peer and names its own inviter, so the
        // envelope author need not be a configured peer; the channel is
        // authenticated and the body is validated below.
        let is_offer = matches!(&message.body, ControlBody::PairOffer { .. });
        let is_reservation = matches!(&message.body, ControlBody::AddressReservation { .. });
        let is_going_away = matches!(&message.body, ControlBody::GoingAway { .. });
        let known = self
            .config
            .peers
            .iter()
            .any(|entry| entry.virtual_ip == message.from)
            // An introduced target has not persisted the creator yet; the
            // in-flight introduction is the authority until it succeeds.
            || self.introductions.contains_key(&message.from);
        if !is_offer && !is_reservation && !is_going_away && !known {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        }

        match message.body.clone() {
            ControlBody::Roster {
                members,
                names,
                directory,
                creator,
                invite_open,
                removals,
                ..
            } => {
                if channel_from != message.from {
                    self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
                    return;
                }
                let policy = MembershipPolicy {
                    creator,
                    invite_open,
                    removals,
                };
                self.handle_roster(message.from, members, names, directory, policy)
                    .await;
            }
            ControlBody::AddressReservation { .. } => {
                self.handle_address_reservation(channel_from, message).await;
            }
            ControlBody::PairOffer { .. } => {
                self.handle_pair_offer(channel_from, message).await;
            }
            ControlBody::PairAnswer { .. } => {
                self.handle_pair_answer(channel_from, message).await;
            }
            ControlBody::PairCommit { .. } => {
                self.handle_pair_commit(channel_from, message).await;
            }
            ControlBody::PairReject { reason, .. } => {
                self.handle_pair_reject(channel_from, message, reason);
            }
            ControlBody::GoingAway { reason } => {
                self.handle_going_away(channel_from, message.from, reason);
            }
        }
    }

    /// Handle a graceful-leave notice from `from` (ticket 040).
    ///
    /// Accepted only when it arrived directly on `from`'s own authenticated
    /// control stream, is addressed to this node (checked by the caller), and
    /// `from` is a configured peer or a known live session. On acceptance the
    /// peer's session is closed immediately so a later SDK `Reconnecting`
    /// event cannot revive it; no config, reservation, roster or trust state is
    /// touched.
    fn handle_going_away(
        &mut self,
        channel_from: VirtualIp,
        from: VirtualIp,
        reason: GoingAwayReason,
    ) {
        let configured = self
            .config
            .peers
            .iter()
            .any(|entry| entry.virtual_ip == from);
        let known_session = self
            .sessions
            .records
            .get(&from)
            .is_some_and(|record| record.state != SessionState::Idle);
        if channel_from != from || (!configured && !known_session) {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        }
        info!(
            peer = %from,
            reason = reason.as_str(),
            event = "peer_left",
            category = "session",
            "peer gracefully left; closing the session instead of reconnecting"
        );
        self.close_peer(from);
        // `close_peer` installs a fresh `Closed` record; keep the reason so
        // `peers`/`status` can explain why the session ended.
        if let Some(record) = self.sessions.get_mut(from) {
            record.remote_left = Some(reason);
        }
        self.introductions.remove(&from);
        self.introduced_by.remove(&from);
        self.intro_attempts.remove(&from);
        self.intro_next_at.remove(&from);
        let _ = self.events.send(Event::PeerLeft { peer: from, reason });
        let _ = self.events.send(Event::PeerState {
            peer: from,
            state: SessionState::Closed,
        });
    }

    async fn forward_control(&mut self, channel_from: VirtualIp, message: ControlMessage) {
        if !message.is_forwardable() {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        }
        // Reservations carry a hop count, not a deadline: decrement it on the
        // single-hop forwarding path so a message cannot loop.
        let mut message = message;
        if let ControlBody::AddressReservation { ttl, .. } = &mut message.body {
            if *ttl == 0 {
                self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
                return;
            }
            *ttl -= 1;
        }
        if self.controls.contains_key(&message.to) {
            match self.send_control(message.to, &message).await {
                Ok(()) => {
                    self.intro_stats.forwarded = self.intro_stats.forwarded.saturating_add(1);
                }
                Err(_) => {
                    self.intro_stats.failed = self.intro_stats.failed.saturating_add(1);
                }
            }
            return;
        }
        // No path to the target: tell the author so it can back off instead
        // of waiting for the pairing timeout.
        if let Some(session_id) = message.session_id().map(str::to_owned) {
            let reject = self.next_message(
                message.from,
                ControlBody::PairReject {
                    session_id,
                    reason: "introducer has no path to the target".to_string(),
                },
            );
            let _ = self.send_control(channel_from, &reject).await;
        }
        self.intro_stats.failed = self.intro_stats.failed.saturating_add(1);
    }

    async fn handle_roster(
        &mut self,
        from: VirtualIp,
        members: Vec<VirtualIp>,
        names: BTreeMap<VirtualIp, String>,
        directory: Vec<PublicMember>,
        policy: MembershipPolicy,
    ) {
        if let Err(error) = self.merge_peers_and_persist(&members) {
            warn!(
                peer = %from,
                event = "roster_merge_failed",
                category = "introduction",
                error = %error,
                "could not merge the received roster"
            );
            return;
        }
        // Names are display-only: a bad or unwritable name never fails the
        // roster merge or the connection (ticket 039).
        self.learn_peer_names(&names);
        self.rosters.insert(from, members);
        // A fresh roster may name different common members: reset the failed
        // coordinator set so the fallback can reconsider them (ticket 24).
        self.intro_tried_introducers.remove(&from);
        // Merge the member-identity directory and the membership policy by
        // stable member id (tickets 18/22). A malformed snapshot fails closed
        // and is logged; a refused entry is a conflict or a removed/left id
        // that never overwrites the existing member.
        let sender = self.directory_member_id(from);
        let directory_changed = match &self.member_directory {
            Some(store) => match store.merge_remote_policy(sender, &directory, &policy) {
                Ok(outcome) => {
                    if !outcome.conflicts.is_empty() {
                        warn!(
                            peer = %from,
                            event = "directory_conflict",
                            category = "introduction",
                            conflicts = outcome.conflicts.len(),
                            "refused directory entries that claimed another member's address"
                        );
                    }
                    if outcome.refused > 0 {
                        warn!(
                            peer = %from,
                            event = "directory_refused",
                            category = "introduction",
                            refused = outcome.refused,
                            "refused directory entries for a removed or left member"
                        );
                    }
                    outcome.changed
                }
                Err(error) => {
                    warn!(
                        peer = %from,
                        event = "directory_merge_failed",
                        category = "introduction",
                        error = %error,
                        "could not merge the received member directory"
                    );
                    false
                }
            },
            None => false,
        };
        // Exchange reservation snapshots alongside the roster sync; absence
        // from the snapshot never deletes existing entries (ticket 033).
        self.send_reservation_snapshot(from).await;
        // A directory/policy change propagates to the other connected peers
        // exactly once; an unchanged snapshot is never rebroadcast, so a change
        // cannot loop (ticket 18/22). Only currently connected peers receive it
        // here — the store never claims a removal is network-wide.
        if directory_changed {
            self.broadcast_roster().await;
        }
        self.evaluate_introductions().await;
    }

    /// Learn display names advertised in a roster (ticket 039).
    ///
    /// Only a configured peer with an empty label is updated, so a
    /// user-written label is never overwritten. Values are sanitized first:
    /// empty or control-character names are rejected and over-long names are
    /// truncated to 64 characters. Unknown addresses are ignored (the map can
    /// only name configured peers).
    ///
    /// Fail-soft by design: memory is updated even if the configuration write
    /// fails, because a display name must never fail a connection or roster
    /// merge. A later successful peer-table write persists it.
    fn learn_peer_names(&mut self, names: &BTreeMap<VirtualIp, String>) {
        let mut next = self.config.clone();
        let mut changed = false;
        for (address, raw) in names {
            if *address == next.virtual_ip {
                continue;
            }
            let Some(name) = crate::sys::sanitize_display_name(raw) else {
                continue;
            };
            let Some(peer) = next
                .peers
                .iter_mut()
                .find(|peer| peer.virtual_ip == *address)
            else {
                continue;
            };
            let empty = peer
                .label
                .as_deref()
                .is_none_or(|label| label.trim().is_empty());
            if empty && peer.label.as_deref() != Some(name.as_str()) {
                peer.label = Some(name);
                changed = true;
            }
        }
        if !changed {
            return;
        }
        if let Some(path) = self.config_path.clone() {
            if let Err(error) = self.persist_peers(&next.peers) {
                warn!(
                    event = "peer_name_persist_failed",
                    category = "config",
                    path = %path.display(),
                    error = %error,
                    "learned display name kept in memory but not written"
                );
            }
        }
        // Keep the learned name in memory regardless of the write outcome.
        self.config = next;
    }

    /// Receive, validate, persist and merge one remote reservation.
    ///
    /// A reservation never creates a member or changes the roster: it only
    /// makes the allocator skip the address. Memory is updated before the file
    /// so a write failure still prevents an immediate collision, but the entry
    /// is marked "not persisted" and surfaced as an error.
    async fn handle_address_reservation(
        &mut self,
        channel_from: VirtualIp,
        message: ControlMessage,
    ) {
        let (ttl, origin) = match &message.body {
            ControlBody::AddressReservation { ttl, origin, .. } => (*ttl, *origin),
            _ => return,
        };
        let validated = match validate_address_reservation(&message, self.config.virtual_ip) {
            Ok(reservation) => reservation,
            Err(error) => {
                self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
                warn!(
                    peer = %message.from,
                    channel_from = %channel_from,
                    event = "reservation_rejected",
                    category = "config",
                    error = %error,
                    "rejected an address reservation"
                );
                return;
            }
        };
        // An address already committed to the peer table needs no reservation;
        // an old broadcast must not appear as a pending entry.
        if self
            .config
            .peers
            .iter()
            .any(|peer| peer.virtual_ip == validated.assigned)
        {
            return;
        }
        let mut entry = validated;
        entry.updated_at = now_secs();
        let key = entry.key();
        let mut next = self.reservations.clone();
        let outcome = next.merge(entry.clone());
        if !outcome.changed {
            return;
        }
        // Expose to memory first so the allocator skips the address even when
        // the file write fails; then persist before any forwarding.
        self.reservations = next;
        let persisted = match self.persist_current_book() {
            Ok(()) => {
                self.unpersisted_reservations.remove(&key);
                self.reservation_error = None;
                true
            }
            Err(error) => {
                self.unpersisted_reservations.insert(key);
                warn!(
                    peer = %message.from,
                    event = "reservation_persist_failed",
                    category = "config",
                    assigned = %entry.assigned,
                    error = %error,
                    "remote reservation kept in memory but not persisted"
                );
                let _ = self.events.send(Event::Error(error));
                false
            }
        };

        let mut forward_entry = entry.clone();
        if let Some(conflict) = outcome.conflict {
            let local_loser = conflict.losers.iter().find(|loser| loser.owner).cloned();
            let _ = self.events.send(Event::ReservationConflict {
                assigned: conflict.assigned,
                inviter: local_loser
                    .as_ref()
                    .map(|loser| loser.inviter)
                    .unwrap_or(self.config.virtual_ip),
                winner: conflict.winner.inviter,
                local_lost: local_loser.is_some(),
            });
            if let Some(local_loser) = local_loser {
                // Re-read the tombstone the book just wrote so the broadcast
                // carries `Released`, not the losing active state.
                let released = self
                    .reservations
                    .find(&local_loser.key())
                    .cloned()
                    .unwrap_or(local_loser);
                self.unpersisted_reservations.insert(released.key());
                if persisted {
                    self.unpersisted_reservations.remove(&released.key());
                    self.broadcast_reservation(&released).await;
                }
                let error = ConfigError::Reservation(format!(
                    "检测到地址 {} 冲突：本机预留已释放，胜方为 {}；请让加入方重新配置",
                    conflict.assigned, conflict.winner.inviter
                ));
                warn!(
                    assigned = %conflict.assigned,
                    winner = %conflict.winner.inviter,
                    event = "reservation_conflict",
                    category = "config",
                    error = %error,
                    "local reservation lost the deterministic conflict tie-break"
                );
                let _ = self.events.send(Event::Error(error.into()));
            }
            forward_entry = conflict.winner;
        }

        // Full-mesh owner broadcasts already reach every direct peer; a
        // received reservation is forwarded one more hop when `ttl` allows it,
        // so partially connected meshes converge. `origin` is preserved.
        if persisted && ttl > 0 {
            self.forward_reservation(&forward_entry, channel_from, origin, ttl)
                .await;
        }
    }

    async fn handle_pair_offer(&mut self, introducer: VirtualIp, message: ControlMessage) {
        let validated = match validate_pair_offer(&message, introducer, self.config.virtual_ip) {
            Ok(validated) => validated,
            Err(error) => {
                self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
                warn!(
                    peer = %message.from,
                    introducer = %introducer,
                    event = "introduction_rejected",
                    category = "introduction",
                    reason = %error,
                    "rejected an introduced pair offer"
                );
                let session_id = message.session_id().unwrap_or_default().to_owned();
                let reason = error.to_string();
                self.send_reject(message.from, introducer, session_id, reason)
                    .await;
                return;
            }
        };

        if let Err(reason) = self.validate_pair_offer_identity(&validated) {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            warn!(
                peer = %validated.creator,
                introducer = %introducer,
                event = "introduction_rejected",
                category = "introduction",
                reason = %reason,
                "rejected an introduced pair offer with a mismatched identity"
            );
            self.send_reject(
                validated.creator,
                introducer,
                validated.session_id.clone(),
                reason,
            )
            .await;
            return;
        }

        // Ticket 23/24: an introduction may never bypass a local intent. A
        // banned, paused or detached member is refused before any pairing
        // state is created, so automatic recovery cannot re-open it.
        if !self.intent_automatic_connect_allowed(validated.creator) {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            warn!(
                peer = %validated.creator,
                introducer = %introducer,
                event = "introduction_rejected",
                category = "introduction",
                reason = "local connection intent blocks this member",
                "rejected an introduced pair offer blocked by the local intent"
            );
            self.send_reject(
                validated.creator,
                introducer,
                validated.session_id.clone(),
                "local connection intent blocks this member".to_string(),
            )
            .await;
            return;
        }

        let mut state = self.sessions.state(validated.creator);
        let outgoing_creator = matches!(
            self.introductions.get(&validated.creator),
            Some(IntroSession::Creator { .. })
        );
        if state == SessionState::Pairing
            && outgoing_creator
            && !self.controls.contains_key(&validated.creator)
            && self.incoming_offer_wins(&validated)
        {
            // Both sides clicked connect at once: the identity-ordered pair
            // role picks this incoming creator, so abandon our own outgoing
            // offer and join this one (ticket 24).
            self.abandon_outgoing_introduction(validated.creator);
            state = SessionState::Idle;
        }
        let retryable = matches!(state, SessionState::Idle | SessionState::Failed);
        if !retryable || self.controls.contains_key(&validated.creator) {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            let reason = format!("peer {} is already active ({state:?})", validated.creator);
            self.send_reject(
                validated.creator,
                introducer,
                validated.session_id.clone(),
                reason,
            )
            .await;
            return;
        }

        // Ticket 027: validate the offered roster without writing it. The
        // merge/persist happens only after the introduced pairing connects, so
        // a failed or timed-out introduction leaves no orphan peers.
        let mut probe = self.config.clone();
        if let Err(error) = roster::merge_peers(&mut probe, &validated.roster) {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            warn!(
                peer = %validated.creator,
                introducer = %introducer,
                event = "introduction_rejected",
                category = "introduction",
                error = %error,
                "could not merge the offered roster"
            );
            self.send_reject(
                validated.creator,
                introducer,
                validated.session_id.clone(),
                error.to_string(),
            )
            .await;
            return;
        }

        self.intro_stats.started = self.intro_stats.started.saturating_add(1);
        self.introduced_by
            .insert(validated.creator, validated.introducer);
        self.introductions.insert(
            validated.creator,
            IntroSession::Target {
                creator: validated.creator,
                introducer,
                session_id: validated.session_id.clone(),
            },
        );
        info!(
            peer = %validated.creator,
            introducer = %introducer,
            session = %validated.session_id,
            event = "introduction_started",
            category = "introduction",
            "joining an introduced pairing (comparison code will be auto-accepted)"
        );
        let _ = self.events.send(Event::IntroductionStarted {
            peer: validated.creator,
            introducer,
            session_id: validated.session_id.clone(),
        });
        let started = self.start_pairing(PairingStart {
            peer: validated.creator,
            kind: PromptKind::Reply,
            invite: Some(validated.invite),
            roster: Vec::new(),
            // Merge and persist the offered roster only after the introduced
            // pairing succeeds (ticket 027); a failure leaves no orphan peer.
            commit: Some(validated.roster),
            origin: PairingOrigin::Introduced,
            introduced_by: Some(introducer),
            reply: None,
            success_prefix: Vec::new(),
        });
        if !started {
            self.introductions.remove(&validated.creator);
        }
    }

    /// Handle the target's `PairAnswer` relayed by the introducer (ticket 24).
    ///
    /// Channel and correlation are authenticated: the channel must belong to
    /// the recorded introducer, the session id must match, and the original
    /// author must be the expected target. The target's SDK certificate
    /// identity is verified by the SDK itself while consuming this REPLY
    /// (`PendingCreator::receive_reply_now` pins the remote leaf certificate
    /// and validates it during the QUIC handshake); the SDK exposes no
    /// standalone API that returns the certificate SHA-256 of a REPLY before
    /// that state machine consumes it, so `verify_peer_identity` cannot be
    /// applied to the answer text at this layer. The creator-side INVITE
    /// certificate is already bound via `validate_pair_offer_identity`.
    async fn handle_pair_answer(&mut self, channel_from: VirtualIp, message: ControlMessage) {
        let ControlBody::PairAnswer { session_id, reply } = &message.body else {
            return;
        };
        let Some(IntroSession::Creator {
            target,
            introducer,
            session_id: expected,
        }) = self.introductions.get(&message.from).cloned()
        else {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        };
        if channel_from != introducer || session_id != &expected || message.from != target {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        }
        match self.submit_reply_inner(target, reply) {
            Ok(_) => {
                let commit = self.next_message(
                    target,
                    ControlBody::PairCommit {
                        session_id: expected.clone(),
                    },
                );
                if self.send_control(introducer, &commit).await.is_err() {
                    let error = NetError::Internal(
                        "could not send the pair commit to the introducer".to_string(),
                    );
                    self.fail_introduction(target, introducer, error);
                    return;
                }
                if let Err(error) = self.confirm_pairing_inner(target, true, &mut None) {
                    self.fail_introduction(target, introducer, error);
                }
            }
            Err(error) => {
                self.send_reject(target, introducer, expected.clone(), error.to_string())
                    .await;
                self.fail_introduction(target, introducer, error);
            }
        }
    }

    async fn handle_pair_commit(&mut self, channel_from: VirtualIp, message: ControlMessage) {
        let ControlBody::PairCommit { session_id } = &message.body else {
            return;
        };
        let Some(IntroSession::Target {
            creator,
            introducer,
            session_id: expected,
        }) = self.introductions.get(&message.from).cloned()
        else {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        };
        if channel_from != introducer || session_id != &expected || message.from != creator {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        }
        if let Err(error) = self.confirm_pairing_inner(creator, true, &mut None) {
            self.fail_introduction(creator, introducer, error);
        }
    }

    fn handle_pair_reject(
        &mut self,
        channel_from: VirtualIp,
        message: ControlMessage,
        reason: String,
    ) {
        let session_id = match &message.body {
            ControlBody::PairReject { session_id, .. } => session_id.clone(),
            _ => {
                self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
                return;
            }
        };
        // A no-path reject is authored by the introducer (not the target), so
        // correlate on the authenticated channel and the session id instead of
        // `message.from` (SPEC §9.6.2).
        let Some((peer, introducer)) = self.introductions.iter().find_map(|(peer, session)| {
            (session.introducer() == channel_from && session.session_id() == session_id)
                .then_some((*peer, channel_from))
        }) else {
            self.intro_stats.rejected = self.intro_stats.rejected.saturating_add(1);
            return;
        };
        let error = NetError::Pairing(PairingError::Rejected);
        warn!(
            peer = %peer,
            introducer = %introducer,
            session = %session_id,
            event = "introduction_rejected",
            category = "introduction",
            reason,
            "introduced pairing was rejected"
        );
        self.fail_introduction(peer, introducer, error);
    }

    async fn send_reject(
        &mut self,
        to: VirtualIp,
        introducer: VirtualIp,
        session_id: String,
        reason: String,
    ) {
        let message = self.next_message(to, ControlBody::PairReject { session_id, reason });
        let _ = self.send_control(introducer, &message).await;
    }

    /// Mark an introduction failed, clean its pairing state and emit the event.
    fn fail_introduction(&mut self, peer: VirtualIp, introducer: VirtualIp, error: NetError) {
        let session_id = self
            .introductions
            .remove(&peer)
            .map(|session| session.session_id().to_string())
            .unwrap_or_default();
        // Remember the failed coordinator so the next evaluation tries a
        // different common member (B -> D, ticket 24).
        self.intro_tried_introducers
            .entry(peer)
            .or_default()
            .insert(introducer);
        let mut failed_state = None;
        if let Some(record) = self.sessions.get_mut(peer) {
            if record.origin == PairingOrigin::Introduced {
                record.abort_job();
                record.pairing = None;
                record.job = None;
                record.commit = None;
                if record.state == SessionState::Pairing {
                    record.state = SessionState::Failed;
                    failed_state = Some(SessionState::Failed);
                }
                record.resolve(CommandOutcome::failure(error.clone()));
            }
        }
        if let Some(state) = failed_state {
            let _ = self.events.send(Event::PeerState { peer, state });
        }
        self.intro_stats.failed = self.intro_stats.failed.saturating_add(1);
        // `start_introduction` is the only place attempts are counted. Reading
        // the start count here derives the backoff without double counting, so
        // MAX_INTRODUCTIONS keeps meaning "automatic attempts started".
        let attempts = self.intro_attempts.get(&peer).copied().unwrap_or(1);
        let delay = INTRODUCTION_BACKOFF.saturating_mul(attempts.min(4));
        self.intro_next_at.insert(peer, Instant::now() + delay);
        warn!(
            peer = %peer,
            introducer = %introducer,
            session = %session_id,
            event = "introduction_failed",
            category = error.category(),
            error = %error,
            "introduced pairing failed; waiting for the next roster/connection event"
        );
        let _ = self.events.send(Event::IntroductionFailed {
            peer,
            introducer,
            session_id,
            error,
        });
    }

    /// Send a Roster to every connected peer after a direct connection.
    async fn broadcast_roster(&mut self) {
        let members = roster::address_book(&self.config);
        let names = self.roster_names();
        // The membership policy (creator, invite permission, removals) is
        // network-wide and travels to every peer unchanged. The member
        // directory is NOT: each peer only receives the members whose
        // visibility its inviter (or the creator) explicitly granted
        // (ticket 42), so sharing is never an automatic global broadcast.
        let policy = match &self.member_directory {
            Some(directory) => directory.policy().unwrap_or_default(),
            None => MembershipPolicy::default(),
        };
        let epoch = self.message_counter;
        let peers: Vec<VirtualIp> = self.controls.keys().copied().collect();
        for peer in peers {
            let directory = match &self.member_directory {
                Some(directory) => directory
                    .visible_to_address(self.config.virtual_ip, peer)
                    .ok()
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let message = self.next_message(
                peer,
                ControlBody::Roster {
                    members: members.clone(),
                    epoch,
                    names: names.clone(),
                    directory,
                    creator: policy.creator.clone(),
                    invite_open: policy.invite_open,
                    removals: policy.removals.clone(),
                },
            );
            let _ = self.send_control(peer, &message).await;
        }
    }

    /// Display names to advertise on the control plane: this host's own
    /// hostname only (ticket 039).
    ///
    /// Ticket 041: local peer aliases (including names set with
    /// `peers rename`) are **not** re-advertised. A rename changes only this
    /// machine's display; it must not alter another member's view. Receivers
    /// still learn each directly connected peer's own hostname, and only fill
    /// an empty label.
    fn roster_names(&self) -> BTreeMap<VirtualIp, String> {
        let mut names = BTreeMap::new();
        if let Some(name) = self
            .hostname
            .as_deref()
            .and_then(crate::sys::sanitize_display_name)
        {
            names.insert(self.config.virtual_ip, name);
        }
        names
    }

    /// Deterministically start introductions for address-book peers that are
    /// not connected yet (smaller virtual IP initiates).
    async fn evaluate_introductions(&mut self) {
        if self.engine != EngineState::Running {
            return;
        }
        let targets: Vec<VirtualIp> = self
            .config
            .peers
            .iter()
            .map(|peer| peer.virtual_ip)
            .collect();
        for target in targets {
            // A local connection intent (断开/彻底断开/禁止) must stop
            // automatic introduction (Q49/Q71, ticket 23).
            if !self.intent_automatic_connect_allowed(target) {
                continue;
            }
            if !self.introduction_initiator_for(target) {
                continue;
            }
            if self.controls.contains_key(&target) {
                continue;
            }
            if self.introductions.contains_key(&target) {
                continue;
            }
            let state = self.sessions.state(target);
            let origin = self
                .sessions
                .records
                .get(&target)
                .map(|record| record.origin)
                .unwrap_or_default();
            let retryable = matches!(state, SessionState::Idle)
                || (state == SessionState::Failed && origin == PairingOrigin::Introduced);
            if !retryable {
                continue;
            }
            let attempts = self.intro_attempts.get(&target).copied().unwrap_or(0);
            if attempts >= MAX_INTRODUCTIONS {
                continue;
            }
            if self
                .intro_next_at
                .get(&target)
                .is_some_and(|next| Instant::now() < *next)
            {
                continue;
            }
            let tried = self.intro_tried_introducers.get(&target);
            // Ordered candidates: identity-aware common members from the
            // directory when known, then address-level connections. Skip
            // introducers that already failed this round so B dropping out
            // falls back to D (ticket 24).
            let introducer = self
                .coordinator_candidates_for(target)
                .into_iter()
                .find(|candidate| tried.is_none_or(|set| !set.contains(candidate)));
            let Some(introducer) = introducer else {
                if matches!(
                    self.assisted_reachability(target),
                    Some(Reachability::NoDirectPath)
                ) {
                    warn!(
                        peer = %target,
                        event = "assisted_reachability",
                        category = "introduction",
                        reachability = "no_direct_path",
                        "all common online members were tried without a direct path"
                    );
                }
                continue;
            };
            self.start_introduction(target, introducer);
        }
    }

    /// Start an explicit user-requested coordinated connection (ticket 43).
    ///
    /// Used by `invite`/row "connect"/"retry" for a known member with a common
    /// online coordinator: it goes straight through the coordinator and never
    /// falls back to generating another manual INVITE code.
    fn start_assisted_connect(
        &mut self,
        target: VirtualIp,
        introducer: VirtualIp,
        reply: oneshot::Sender<CommandOutcome>,
    ) -> bool {
        // Ticket 23: a local ban refuses every connection attempt until the
        // user explicitly lifts it. A local pause/detach is consent to resume
        // only because the user is clicking connect right now, so the local
        // intent is cleared below instead of blocking.
        if self.is_banned(target) {
            fail_command(
                &self.events,
                ConfigError::Membership(
                    "本机已禁止连接该成员，请先显式解除禁止后再连接".to_string(),
                )
                .into(),
                reply,
            );
            return false;
        }
        if let Err(error) = ensure_pairing_allowed(self.sessions.state(target)) {
            fail_command(&self.events, error, reply);
            return false;
        }
        if self.controls.contains_key(&target) {
            fail_command(&self.events, PairingError::AlreadyConnected.into(), reply);
            return false;
        }
        if self.introductions.contains_key(&target)
            || (self.embedded && self.sessions.state(target) == SessionState::Pairing)
        {
            fail_command(
                &self.events,
                PairingError::NotReady("该成员正在连接，请先取消再重试".into()).into(),
                reply,
            );
            return false;
        }
        // A user-initiated connect is local consent to resume: lift only the
        // per-run pause/detach (never a ban, which is cleared explicitly).
        if let Some(state) = self.intents.get_mut(&target) {
            state.paused = false;
            state.detached = false;
        }
        // A user retry gets a fresh coordination budget: retries must still
        // use the coordinator path, never fall back to a manual invite code.
        self.intro_attempts.remove(&target);
        self.intro_next_at.remove(&target);
        self.intro_tried_introducers.remove(&target);
        self.start_introduction(target, introducer);
        if !self.introductions.contains_key(&target) {
            let _ = reply.send(CommandOutcome::failure(
                PairingError::NotReady("无法启动协调连接".to_string()).into(),
            ));
            return false;
        }
        let _ = reply.send(CommandOutcome::default());
        true
    }

    fn start_introduction(&mut self, target: VirtualIp, introducer: VirtualIp) {
        let attempts = self.intro_attempts.entry(target).or_insert(0);
        *attempts = attempts.saturating_add(1);
        let delay = INTRODUCTION_BACKOFF.saturating_mul((*attempts).min(4));
        self.intro_next_at.insert(target, Instant::now() + delay);
        let session_id = format!(
            "{}-{}-{}",
            self.config.virtual_ip, target, self.message_counter
        );
        self.message_counter = self.message_counter.saturating_add(1);
        self.introductions.insert(
            target,
            IntroSession::Creator {
                target,
                introducer,
                session_id: session_id.clone(),
            },
        );
        self.introduced_by.insert(target, introducer);
        self.intro_stats.started = self.intro_stats.started.saturating_add(1);
        info!(
            peer = %target,
            introducer = %introducer,
            session = %session_id,
            event = "introduction_started",
            category = "introduction",
            "starting introduced pairing (comparison code will be auto-accepted)"
        );
        let _ = self.events.send(Event::IntroductionStarted {
            peer: target,
            introducer,
            session_id: session_id.clone(),
        });
        let book = roster::address_book(&self.config);
        let started = self.start_pairing(PairingStart {
            peer: target,
            kind: PromptKind::Invite,
            invite: None,
            // The target keeps its already configured address.
            roster: book,
            commit: None,
            origin: PairingOrigin::Introduced,
            introduced_by: Some(introducer),
            reply: None,
            success_prefix: Vec::new(),
        });
        if !started {
            self.introductions.remove(&target);
        }
    }

    fn next_message(&mut self, to: VirtualIp, body: ControlBody) -> ControlMessage {
        // Unique per engine instance: the counter may restart at 1 after a
        // process restart, but the random instance component does not repeat
        // (ticket 044). `msg_id` stays an opaque string; protocol version 1 is
        // unchanged and old peers only compare ids for replay detection.
        let id = format!(
            "{}/{}-{}",
            self.config.virtual_ip, self.instance_id, self.message_counter
        );
        self.message_counter = self.message_counter.saturating_add(1);
        ControlMessage::new(id, self.config.virtual_ip, to, body)
    }

    async fn send_control(&self, via: VirtualIp, message: &ControlMessage) -> Result<(), NetError> {
        let Some(control) = self.controls.get(&via).cloned() else {
            return Err(NetError::Internal(format!(
                "no authenticated control channel to {via}"
            )));
        };
        control
            .send_control(message)
            .await
            .map_err(|error| NetError::Internal(format!("control send to {via} failed: {error}")))
    }

    /// Best-effort `GoingAway` to every peer in `peers` that has an
    /// authenticated control channel (ticket 040).
    ///
    /// The total wait is capped at [`GOING_AWAY_TOTAL_TIMEOUT`] and each send at
    /// [`GOING_AWAY_PER_PEER_TIMEOUT`], so a slow or dead peer can never block
    /// shutdown/disconnect. The remaining budget is shared across the peers so
    /// every active peer still gets one attempt inside the cap. Failures are
    /// logged and ignored; this is a best-effort flush, not a connection
    /// timeout.
    async fn announce_going_away(&mut self, peers: &[VirtualIp], reason: GoingAwayReason) {
        let deadline = tokio::time::Instant::now() + GOING_AWAY_TOTAL_TIMEOUT;
        let total = peers.len();
        let mut sent_any = false;
        for (index, &peer) in peers.iter().enumerate() {
            let Some(control) = self.controls.get(&peer).cloned() else {
                continue;
            };
            let message = self.next_message(peer, ControlBody::GoingAway { reason });
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                warn!(
                    peer = %peer,
                    reason = reason.as_str(),
                    event = "going_away_budget_exhausted",
                    category = "session",
                    "graceful leave notice budget exhausted; continuing to close"
                );
                break;
            }
            let left = total.saturating_sub(index).max(1) as u32;
            let limit = (remaining / left).min(GOING_AWAY_PER_PEER_TIMEOUT);
            match tokio::time::timeout(limit, control.send_control(&message)).await {
                Ok(Ok(())) => {
                    sent_any = true;
                    info!(
                        peer = %peer,
                        reason = reason.as_str(),
                        event = "going_away_sent",
                        category = "session",
                        "sent graceful leave notice"
                    );
                }
                Ok(Err(error)) => warn!(
                    peer = %peer,
                    reason = reason.as_str(),
                    event = "going_away_send_failed",
                    category = "session",
                    error = %error,
                    "could not send graceful leave notice; continuing to close"
                ),
                Err(_) => warn!(
                    peer = %peer,
                    reason = reason.as_str(),
                    event = "going_away_send_timeout",
                    category = "session",
                    "graceful leave notice timed out; continuing to close"
                ),
            }
        }
        // `send_control` only queued the stream data; give quinn one short
        // bounded window to transmit it before the caller tears the link down.
        // The window stays inside the existing overall budget, so a hung peer
        // can never extend shutdown (ticket 045).
        if sent_any {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let flush = remaining.min(GOING_AWAY_FLUSH_WINDOW);
            if !flush.is_zero() {
                tokio::time::sleep(flush).await;
                info!(
                    reason = reason.as_str(),
                    event = "going_away_flushed",
                    category = "session",
                    flush_ms = flush.as_millis() as u64,
                    "graceful leave notices queued; bounded flush window elapsed"
                );
            }
        }
    }

    /// Keep the peer's control receiver pumping into the actor feedback queue.
    fn attach_control(&mut self, peer: VirtualIp, control: Arc<dyn ControlTransport>) {
        // A new authenticated channel starts a fresh replay history for this
        // peer (ticket 044). The instance-unique `msg_id` is the primary fix;
        // dropping the previous channel's records is defense in depth.
        self.dedup.clear_peer(peer);
        if let Some(mut incoming) = control.take_incoming() {
            let feedback = self.feedback_tx.clone();
            tokio::spawn(async move {
                while let Some(message) = incoming.recv().await {
                    if feedback
                        .send(Feedback::Control {
                            channel_from: peer,
                            message,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
        self.controls.insert(peer, control);
    }

    fn observe_engine_event(&mut self, event: Event) {
        // The engine can detect a graceful leave from the SDK close code when
        // the `GoingAway` stream message was lost (ticket 045). It broadcasts
        // the same `PeerLeft` event the actor uses; record the reason so
        // `status`/`peers` explain why the session closed.
        if let Event::PeerLeft { peer, reason } = event {
            if let Some(record) = self.sessions.get_mut(peer) {
                // Ignore a stale broadcast once the peer has been reset to
                // `Idle`/`Pairing`; only a live or just-closed session can be
                // explained by a graceful leave.
                if !matches!(record.state, SessionState::Idle | SessionState::Pairing) {
                    record.remote_left = Some(reason);
                }
            }
            return;
        }
        // Ticket 050: the engine reports a specific terminal reason (for
        // example `ReconnectExhausted`) together with `PeerState::Failed`.
        // Record it for `status`; it is never a graceful leave.
        if let Event::PeerFailure { peer, error } = event {
            if let Some(record) = self.sessions.get_mut(peer) {
                if !matches!(record.state, SessionState::Idle | SessionState::Pairing) {
                    self.peer_failures.insert(peer, error);
                }
            }
            return;
        }
        let Event::PeerState { peer, state } = event else {
            return;
        };
        let Some(record) = self.sessions.get_mut(peer) else {
            return;
        };
        let accepted = match state {
            SessionState::Connecting => record.state == SessionState::Connecting,
            SessionState::Connected => matches!(
                record.state,
                SessionState::Connecting | SessionState::Connected | SessionState::Reconnecting
            ),
            SessionState::Reconnecting => matches!(
                record.state,
                SessionState::Connected | SessionState::Reconnecting
            ),
            // The data plane fails a connected peer whose effective MTU fell
            // below 576 or whose link lost DATAGRAM support (ticket 007).
            SessionState::Failed => matches!(
                record.state,
                SessionState::Connecting | SessionState::Connected | SessionState::Reconnecting
            ),
            SessionState::Closed => matches!(
                record.state,
                SessionState::Connecting
                    | SessionState::Connected
                    | SessionState::Reconnecting
                    | SessionState::Closed
            ),
            _ => false,
        };
        if !accepted {
            return;
        }
        match state {
            SessionState::Reconnecting => info!(
                peer = %peer,
                event = "reconnecting",
                category = "peer",
                "peer link lost its path; SDK is reconnecting"
            ),
            SessionState::Failed => warn!(
                peer = %peer,
                event = "peer_failed",
                category = "peer",
                "peer session failed"
            ),
            SessionState::Closed => info!(
                peer = %peer,
                event = "peer_closed",
                category = "peer",
                "peer session closed"
            ),
            _ => {}
        }
        record.state = state;
        if state == SessionState::Connected {
            // A successful reconnect on the same engine session clears any
            // earlier terminal-failure explanation (ticket 050).
            self.peer_failures.remove(&peer);
        }
        if state == SessionState::Closed {
            // 断开 (ticket 23) keeps the control channel for public-change
            // sync; only a detach, a ban or a normal close drops it.
            if !self.intent_keeps_control(peer) {
                self.controls.remove(&peer);
            }
            self.peer_failures.remove(&peer);
            if let Some(plane) = self.data_plane.as_ref() {
                plane.remove_peer(peer);
            }
        }
    }

    /// Keep the data plane's drop-classification address book current
    /// (ticket 046).
    ///
    /// Configured peers, active reservations and addresses advertised in
    /// validated rosters count as known. The data plane never resolves a
    /// destination against this set for forwarding; it only separates
    /// "unknown address" from "known peer with no active session".
    fn sync_known_addresses(&self) {
        let Some(plane) = self.data_plane.as_ref() else {
            return;
        };
        for peer in &self.config.peers {
            plane.remember_address(peer.virtual_ip);
        }
        for peer in self.reservations.active_assigned() {
            plane.remember_address(peer);
        }
        for roster in self.rosters.values() {
            for peer in roster {
                plane.remember_address(*peer);
            }
        }
    }

    fn status(&self) -> StatusSnapshot {
        let peers = self
            .config
            .peers
            .iter()
            .map(|configured| {
                let peer = configured.virtual_ip;
                let state = self.sessions.state(peer);
                let stats = self.data_plane.as_ref().and_then(|plane| plane.stats(peer));
                let generation = stats.map(|stats| stats.generation);
                // RTT comes from the data plane's link snapshot, so the actor
                // never needs to hold an SDK transport type (SPEC §4.2).
                let rtt_ms = stats.and_then(|stats| stats.rtt_ms).map(f64::from);
                let origin = self
                    .sessions
                    .records
                    .get(&peer)
                    .map(|record| record.origin)
                    .unwrap_or_default();
                PeerStatus {
                    peer,
                    state,
                    generation,
                    rtt_ms,
                    stats: stats.unwrap_or_default(),
                    origin,
                    introduced_by: self.introduced_by.get(&peer).copied(),
                    control_available: self.controls.contains_key(&peer),
                    display_name: configured
                        .label
                        .as_deref()
                        .and_then(crate::sys::sanitize_display_name),
                    remote_left: self
                        .sessions
                        .records
                        .get(&peer)
                        .and_then(|record| record.remote_left),
                    last_failure: self.peer_failures.get(&peer).cloned(),
                    intent: self.effective_intent(peer),
                }
            })
            .collect();
        let mut reservations: Vec<ReservationStatus> = self
            .reservations
            .active()
            .map(|entry| ReservationStatus {
                epoch: entry.epoch,
                peer: entry.assigned,
                inviter: entry.inviter,
                state: entry.state,
                session: self.sessions.state(entry.assigned),
                owner: entry.owner,
                persisted: self.reservation_persisted(entry),
                pending_broadcast: entry.pending_broadcast,
            })
            .collect();
        reservations.sort_by(|left, right| {
            (left.peer, left.inviter, left.owner).cmp(&(right.peer, right.inviter, right.owner))
        });
        let mut introduction = self.intro_stats;
        let malformed = self
            .controls
            .values()
            .map(|control| control.stats().malformed)
            .sum();
        introduction.malformed = malformed;
        StatusSnapshot {
            engine: self.engine,
            peers,
            unpersisted_peers: self.unpersisted.iter().copied().collect(),
            config_path: self.config_path.clone(),
            reservations,
            reservation_error: self.reservation_error.clone(),
            drop_unknown_address: self
                .data_plane
                .as_ref()
                .map(DataPlaneHandle::drop_unknown_address)
                .unwrap_or(0),
            drop_peer_offline: self
                .data_plane
                .as_ref()
                .map(DataPlaneHandle::drop_peer_offline)
                .unwrap_or(0),
            drop_invalid: self
                .data_plane
                .as_ref()
                .map(DataPlaneHandle::drop_invalid)
                .unwrap_or(0),
            introduction,
        }
    }

    async fn shutdown_engine(&mut self) {
        if self.engine == EngineState::Stopped {
            return;
        }
        self.engine = EngineState::Stopping;
        info!(
            event = "engine_stopping",
            category = "engine",
            "engine stopping; closing all sessions"
        );
        let _ = self.events.send(Event::EngineState(EngineState::Stopping));

        // Notify every peer with an authenticated control channel before any
        // link is torn down. The bounded flush cannot extend shutdown beyond a
        // couple of seconds and never fails the stop (ticket 040).
        let connected: Vec<VirtualIp> = self.controls.keys().copied().collect();
        self.announce_going_away(&connected, GoingAwayReason::Shutdown)
            .await;

        let peers: Vec<VirtualIp> = self.sessions.records.keys().copied().collect();
        for peer in peers {
            self.close_peer(peer);
            let _ = self.events.send(Event::PeerState {
                peer,
                state: SessionState::Closed,
            });
        }
        if let Some(plane) = self.data_plane.take() {
            plane.shutdown().await;
        }
        self.engine = EngineState::Stopped;
        info!(
            event = "engine_stopped",
            category = "engine",
            "engine stopped"
        );
        let _ = self.events.send(Event::EngineState(EngineState::Stopped));
    }
}

#[cfg(any(test, feature = "test-util"))]
mod loopback {
    use super::*;

    pub(super) struct LoopbackBackend;

    #[async_trait]
    impl PairingBackend for LoopbackBackend {
        async fn create(
            &self,
            peer: VirtualIp,
            self_ip: VirtualIp,
            roster: Vec<VirtualIp>,
            _origin: PairingOrigin,
        ) -> Result<(Box<dyn PairingFlow>, String), NetError> {
            let bind = "127.0.0.1:0".parse().unwrap();
            let (flow, text) =
                Pairing::create_with_roster_with(peer, self_ip, roster, &[bind], &[]).await?;
            Ok((Box::new(flow), text))
        }

        async fn join(
            &self,
            invite: &str,
            peer: VirtualIp,
            self_ip: VirtualIp,
        ) -> Result<(Box<dyn PairingFlow>, String), NetError> {
            let bind = "127.0.0.1:0".parse().unwrap();
            let (flow, text) = Pairing::join_with(invite, peer, self_ip, &[bind], &[]).await?;
            Ok((Box::new(flow), text))
        }
    }

    #[cfg(feature = "test-util")]
    impl ActorHandle {
        pub fn spawn_embedded_loopback(config: NetworkConfig) -> Self {
            let io = crate::io_mock::MockIo::new();
            let (events, _) = broadcast::channel(256);
            let plane = crate::engine::spawn_data_plane(
                &config,
                Box::new(io.clone()),
                Arc::new(io),
                events.clone(),
            );
            Self::spawn_inner_with_emitter(
                config,
                plane,
                EventEmitter::sequenced(events, 256).0,
                None,
                None,
                Arc::new(LoopbackBackend),
                None,
                None,
                true,
                None,
                None,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::loopback::LoopbackBackend;
    use super::*;
    use crate::config::PeerConfig;
    use crate::credential::JoinCredential;
    use crate::engine::spawn_data_plane;
    use crate::error::TransportError;
    use crate::io_mock::MockIo;
    use crate::member_identity::{MemberId, MemberStore, RemovalKind, RemovalRecord};
    use std::sync::Arc;

    fn ip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid test virtual ip")
    }

    fn config() -> NetworkConfig {
        NetworkConfig {
            name: "actor-test".to_string(),
            virtual_ip: ip("10.77.0.1"),
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2ptest0".to_string(),
            peers: vec![PeerConfig {
                virtual_ip: ip("10.77.0.2"),
                label: None,
            }],
        }
    }

    fn fixture() -> (ActorHandle, VirtualIp) {
        let config = config();
        let peer = config.peers[0].virtual_ip;
        let io = MockIo::new();
        let (events, _events_rx) = broadcast::channel(64);
        let plane = spawn_data_plane(&config, Box::new(io.clone()), Arc::new(io), events.clone());
        let handle = ActorHandle::spawn(config, plane, events);
        (handle, peer)
    }

    fn creator_config() -> NetworkConfig {
        NetworkConfig {
            name: "actor-roster-test".to_string(),
            virtual_ip: ip("10.77.0.1"),
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2ptest0".to_string(),
            peers: Vec::new(),
        }
    }

    fn unique_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-actor-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn seed_config_file(path: &std::path::Path, config: &NetworkConfig) {
        crate::config_store::write_config_atomic(path, config, None).expect("seed config file");
    }

    fn persistent_fixture(config: NetworkConfig, path: &std::path::Path) -> ActorHandle {
        let io = MockIo::new();
        let (events, _events_rx) = broadcast::channel(64);
        let plane = spawn_data_plane(&config, Box::new(io.clone()), Arc::new(io), events.clone());
        ActorHandle::spawn_persistent(config, plane, events, path.to_path_buf(), None)
    }

    async fn wait_for_persisted_peers(path: &std::path::Path, expected: usize) -> NetworkConfig {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(config) = crate::config::load_config(path) {
                if config.peers.len() == expected {
                    return config;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "config at {} never contained {expected} peers",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn invite_text(outcome: &CommandOutcome) -> String {
        outcome
            .events
            .iter()
            .find_map(|event| match event {
                Event::PairingPrompt(PairingPrompt::Invite { text, .. }) => Some(text.clone()),
                _ => None,
            })
            .expect("an INVITE prompt")
    }

    /// The address named by the INVITE prompt (ticket 027).
    fn invite_peer(outcome: &CommandOutcome) -> VirtualIp {
        outcome
            .events
            .iter()
            .find_map(|event| match event {
                Event::PairingPrompt(PairingPrompt::Invite { peer, .. }) => Some(*peer),
                _ => None,
            })
            .expect("an INVITE prompt")
    }

    /// Config-stage `reserve` + `reserve ack`: the acknowledged address the
    /// connection stage must reuse (ticket 034).
    async fn reserve_and_acknowledge(node: &TestNode) -> VirtualIp {
        let reserved = node.handle.execute(Command::Reserve).await;
        assert!(reserved.error.is_none(), "{:?}", reserved.error);
        let (assigned, text) = credential_event(&reserved);
        let credential = JoinCredential::decode(&text).expect("short credential decodes");
        let receipt = credential.receipt(JoinNonce::from_bytes([9; 8]));
        let acked = node
            .handle
            .execute(Command::ReserveAck {
                receipt: receipt.encode(),
            })
            .await;
        assert!(acked.error.is_none(), "{:?}", acked.error);
        assigned
    }

    #[tokio::test]
    async fn create_invite_defers_persistence_until_the_connection_succeeds() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("create-defer");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        let assigned = reserve_and_acknowledge(&node).await;
        assert_eq!(assigned, ip("10.77.0.2"));

        let invite = node.handle.execute(Command::CreateNewInvite).await;
        assert!(invite.error.is_none(), "{:?}", invite.error);
        let _invite_text = invite_text(&invite);
        let peer = invite_peer(&invite);
        assert_eq!(peer, assigned, "the invite reuses the reservation address");
        assert!(
            crate::config::load_config(&path)
                .expect("load after invite")
                .peers
                .is_empty(),
            "creating an INVITE must not write the peer table"
        );

        let reply = encode_pairing_text("reply", peer);
        assert!(node
            .handle
            .execute(Command::Pair {
                peer,
                action: PairAction::SubmitReply { reply },
            })
            .await
            .error
            .is_none());
        let confirmed = node
            .handle
            .execute(Command::Pair {
                peer,
                action: PairAction::Confirm { accept: true },
            })
            .await;
        assert!(confirmed.error.is_none(), "{:?}", confirmed.error);

        let saved = wait_for_persisted_peers(&path, 1).await;
        assert_eq!(saved.virtual_ip, ip("10.77.0.1"));
        assert_eq!(saved.peers[0].virtual_ip, peer);
        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn runtime_overrides_are_not_written_back_and_the_log_section_is_kept() {
        let dir = unique_dir("create-preserve");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            r#"
[network]
name = "handwritten"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1000

[tun]
name = "handtun0"

[log]
level = "debug"
"#,
        )
        .expect("seed config");

        // `run --tun-name/--mtu` overrides only the runtime config; committing
        // a peer must not persist them (SPEC §8.2).
        let runtime = NetworkConfig {
            tun_name: "overridetun".to_string(),
            mtu: 1000,
            peers: Vec::new(),
            ..creator_config()
        };
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, runtime, &path);
        let peer = reserve_and_acknowledge(&node).await;
        assert_eq!(peer, ip("10.77.0.2"));

        let invite = node.handle.execute(Command::CreateNewInvite).await;
        assert!(invite.error.is_none(), "{:?}", invite.error);
        assert_eq!(invite_peer(&invite), peer);
        let reply = encode_pairing_text("reply", peer);
        node.handle
            .execute(Command::Pair {
                peer,
                action: PairAction::SubmitReply { reply },
            })
            .await;
        node.handle
            .execute(Command::Pair {
                peer,
                action: PairAction::Confirm { accept: true },
            })
            .await;
        wait_for_persisted_peers(&path, 1).await;

        let file = crate::config::read_config_file(&path).expect("raw config");
        assert_eq!(file.tun.name, "handtun0");
        assert_eq!(file.network.mtu, 1000);
        assert_eq!(
            file.log.as_ref().map(|log| log.level.as_str()),
            Some("debug"),
            "the handwritten [log] section must be preserved"
        );
        assert_eq!(file.peers.len(), 1);
        assert_eq!(file.peers[0].ip, peer);

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn commit_write_failure_fails_the_command_but_keeps_the_connected_peer_visible() {
        let dir = unique_dir("create-fail");
        // A directory where the config file should be makes the atomic write
        // fail without touching any other node's data. The reservation file
        // lives beside it in the same (writable) directory.
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).expect("blocker directory");
        let mut events = node.handle.subscribe();
        let peer = reserve_and_acknowledge(&node).await;
        assert_eq!(peer, ip("10.77.0.2"));

        let invite = node.handle.execute(Command::CreateNewInvite).await;
        assert!(invite.error.is_none(), "{:?}", invite.error);
        assert_eq!(invite_peer(&invite), peer);
        let reply = encode_pairing_text("reply", peer);
        node.handle
            .execute(Command::Pair {
                peer,
                action: PairAction::SubmitReply { reply },
            })
            .await;
        // The connection succeeds; only the deferred write fails. Success must
        // not be reported before the write completes.
        let confirmed = node
            .handle
            .execute(Command::Pair {
                peer,
                action: PairAction::Confirm { accept: true },
            })
            .await;
        let error = confirmed
            .error
            .expect("a failed write must fail the command");
        assert!(
            matches!(error, NetError::Config(ConfigError::Persist(_))),
            "{error:?}"
        );
        assert!(error.to_string().contains("已连接"), "{error}");
        assert!(error.to_string().contains("地址簿未保存"), "{error}");
        assert_eq!(error.exit_code(), 2);

        let mut saw_write_error = false;
        while let Ok(event) = events.try_recv() {
            if matches!(
                event,
                Event::Error(NetError::Config(ConfigError::Persist(_)))
            ) {
                saw_write_error = true;
            }
        }
        assert!(saw_write_error, "the failed write must surface as an error");
        let status = node.handle.execute(Command::QueryStatus).await;
        let status = status.status.expect("status");
        assert!(
            status.peers.is_empty(),
            "a failed commit must not become a persisted peer"
        );
        assert_eq!(
            status.unpersisted_peers,
            vec![peer],
            "a connected peer whose write failed must still be listed, not hidden"
        );
        assert!(
            path.is_dir(),
            "the invalid config target must not have been replaced"
        );

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_later_merge_persists_a_connected_but_unpersisted_peer() {
        let dir = unique_dir("unpersisted-merge");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let (mut actor, _events) = bare_actor_with_path(creator_config(), &path);
        actor.unpersisted.insert(ip("10.77.0.2"));

        // A roster merge built from the old config (which lacks .2) must not
        // drop the connected peer; the union is written instead.
        actor
            .merge_peers_and_persist(&[ip("10.77.0.3")])
            .expect("merge");

        let saved = crate::config::load_config(&path).expect("disk config");
        let mut saved_peers: Vec<String> = saved
            .peers
            .iter()
            .map(|peer| peer.virtual_ip.to_string())
            .collect();
        saved_peers.sort();
        assert_eq!(saved_peers, vec!["10.77.0.2", "10.77.0.3"]);
        assert!(
            actor.unpersisted.is_empty(),
            "the merge persisted the peer, so it is no longer unpersisted"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn readback_failure_reconciles_memory_from_disk_instead_of_diverging() {
        let dir = unique_dir("readback-reconcile");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let (mut actor, _events) = bare_actor_with_path(creator_config(), &path);

        crate::config_store::inject_readback_failure();
        let error = actor
            .merge_peers_and_persist(&[ip("10.77.0.2")])
            .expect_err("injected read-back failure");
        assert!(
            matches!(error, NetError::Config(ConfigError::Io(_))),
            "{error:?}"
        );

        // The rename already replaced the file, so memory must match disk.
        let on_disk = crate::config::load_config(&path).expect("disk config");
        assert_eq!(on_disk.peers.len(), 1);
        assert_eq!(actor.config, on_disk, "memory must be reconciled from disk");

        // A later successful merge must build on the disk state, not the stale
        // empty peer table.
        actor
            .merge_peers_and_persist(&[ip("10.77.0.3")])
            .expect("later merge");
        let saved = crate::config::load_config(&path).expect("disk config");
        assert_eq!(saved.peers.len(), 2, "{saved:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn status_reports_the_engine_config_path_and_unpersisted_peers() {
        let dir = unique_dir("status-fields");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let (mut actor, _events) = bare_actor_with_path(creator_config(), &path);
        actor.unpersisted.insert(ip("10.77.0.2"));

        let status = actor.status();

        assert_eq!(status.config_path.as_deref(), Some(path.as_path()));
        assert_eq!(status.unpersisted_peers, vec![ip("10.77.0.2")]);
        assert!(status.peers.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn manual_rejection_is_a_pairing_error_with_exit_code_five() {
        let peer = ip("10.77.0.2");
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &[]));
        {
            let record = actor
                .sessions
                .records
                .entry(peer)
                .or_insert_with(PeerRecord::idle);
            record.state = SessionState::Pairing;
        }
        let (reply, response) = oneshot::channel();

        actor.confirm_pairing(peer, false, reply);

        let outcome = response.blocking_recv().expect("confirm reply");
        let error = outcome.error.expect("rejection must be a failure");
        assert!(
            matches!(error, NetError::Pairing(PairingError::Rejected)),
            "{error:?}"
        );
        assert_eq!(error.exit_code(), 5);
    }

    #[tokio::test]
    async fn join_invite_defers_roster_import_until_the_connection_succeeds() {
        use crate::pairing::encode_invite_v2;

        let net = Arc::new(MockNet::default());
        let dir = unique_dir("join-merge");
        let path = dir.join("config.toml");
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.4"),
            // A credential-derived config already names the inviter, which
            // binds the INVITE to it (ticket 035/036).
            peers: vec![PeerConfig {
                virtual_ip: ip("10.77.0.1"),
                label: None,
            }],
            ..creator_config()
        };
        seed_config_file(&path, &config);
        let node = spawn_node_persistent(&net, config, &path);
        let invite = encode_invite_v2(
            "sdk-invite",
            ip("10.77.0.1"),
            ip("10.77.0.4"),
            &[ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.4")],
        );
        let creator = ip("10.77.0.1");

        let joined = node
            .handle
            .execute(Command::Pair {
                peer: creator,
                action: PairAction::JoinInvite { invite },
            })
            .await;
        assert!(joined.error.is_none());
        assert_eq!(
            crate::config::load_config(&path)
                .expect("load after join")
                .peers
                .iter()
                .map(|peer| peer.virtual_ip)
                .collect::<Vec<_>>(),
            vec![creator],
            "validating the INVITE must not write the roster yet"
        );

        let confirmed = node
            .handle
            .execute(Command::Pair {
                peer: creator,
                action: PairAction::Confirm { accept: true },
            })
            .await;
        assert!(confirmed.error.is_none(), "{:?}", confirmed.error);

        let saved = wait_for_persisted_peers(&path, 2).await;
        let peers: Vec<VirtualIp> = saved.peers.iter().map(|peer| peer.virtual_ip).collect();
        assert_eq!(peers, vec![ip("10.77.0.1"), ip("10.77.0.2")]);

        let status = node.handle.execute(Command::QueryStatus).await;
        let snapshot = status.status.expect("status");
        assert_eq!(snapshot.peers.len(), 2);

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn cancelling_an_invite_does_not_write_and_keeps_the_address_reserved() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("cancel-invite");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        let peer = reserve_and_acknowledge(&node).await;
        assert_eq!(peer, ip("10.77.0.2"));

        let first = node.handle.execute(Command::CreateNewInvite).await;
        assert!(first.error.is_none(), "{:?}", first.error);
        assert_eq!(invite_peer(&first), peer);
        assert!(crate::config::load_config(&path)
            .expect("load after invite")
            .peers
            .is_empty());

        let cancel = node.handle.execute(Command::CancelPairing { peer }).await;
        assert!(cancel.error.is_none());
        let repeated = node.handle.execute(Command::CancelPairing { peer }).await;
        assert!(repeated.error.is_none(), "{:?}", repeated.error);
        assert!(repeated.events.is_empty());
        assert!(
            crate::config::load_config(&path)
                .expect("load after cancel")
                .peers
                .is_empty(),
            "a cancelled invitation must not persist a peer"
        );
        let status = status_of(&node).await;
        assert_eq!(
            status.reservations.len(),
            1,
            "cancelling the pairing session must not release the reserved address (ticket 031/033)"
        );
        assert_eq!(status.reservations[0].peer, peer);

        // Ticket 034: the connection stage never allocates, so another bare
        // invite reuses the same acknowledged address (never `.3`).
        let again = node.handle.execute(Command::CreateNewInvite).await;
        assert!(again.error.is_none(), "{:?}", again.error);
        assert_eq!(invite_peer(&again), peer);

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn cancelling_a_stalled_connection_keeps_the_reservation_for_retry() {
        let net = Arc::new(MockNet::default());
        let node = spawn_node(&net, creator_config());
        let peer = reserve_and_acknowledge(&node).await;
        let blocked_link = net.connect_pair(node.ip, peer).await;
        let invite = node.handle.execute(Command::CreateNewInvite).await;
        assert_eq!(invite_peer(&invite), peer);
        let submitted = node
            .handle
            .execute(Command::Pair {
                peer,
                action: PairAction::SubmitReply {
                    reply: encode_pairing_text("reply", peer),
                },
            })
            .await;
        assert!(submitted.error.is_none(), "{:?}", submitted.error);
        let mut events = node.handle.subscribe();
        let confirm = node.handle.execute(Command::Pair {
            peer,
            action: PairAction::Confirm { accept: true },
        });
        let cancel = async {
            while !matches!(
                events.recv().await.unwrap(),
                Event::PeerState { peer: target, state: SessionState::Connecting } if target == peer
            ) {}
            node.handle.execute(Command::CancelPairing { peer }).await
        };
        let (confirmed, cancelled) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(confirm, cancel)
        })
        .await
        .expect("cancel must release the pending confirmation");
        assert!(cancelled.error.is_none(), "{:?}", cancelled.error);
        assert!(confirmed.error.is_some());
        let status = status_of(&node).await;
        assert_eq!(status.reservations.len(), 1);
        assert_eq!(status.reservations[0].peer, peer);
        drop(blocked_link);
        drop(net.connect_pair(peer, node.ip).await);
        let remote = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1"]));
        assert_eq!(remote.ip, peer);
        tokio::time::timeout(Duration::from_secs(10), manual_pair(&node, &remote))
            .await
            .expect("retry connects both peers at the original address");
        node.handle.shutdown().await;
        remote.handle.shutdown().await;
    }

    fn embedded_node(net: &Arc<MockNet>, config: NetworkConfig) -> TestNode {
        embedded_with_backend(
            config,
            Arc::new(MockPairingBackend {
                net: Arc::clone(net),
            }),
        )
    }

    fn embedded_with_backend(config: NetworkConfig, backend: Arc<dyn PairingBackend>) -> TestNode {
        let ip = config.virtual_ip;
        let io = MockIo::new();
        let (events, _) = broadcast::channel(256);
        let plane = spawn_data_plane(
            &config,
            Box::new(io.clone()),
            Arc::new(io.clone()),
            events.clone(),
        );
        let handle = ActorHandle::spawn_inner_with_emitter(
            config,
            plane,
            EventEmitter::sequenced(events, 256).0,
            None,
            None,
            backend,
            None,
            None,
            true,
            None,
            None,
        );
        TestNode { handle, io, ip }
    }

    #[tokio::test(start_paused = true)]
    async fn embedded_confirmation_releases_commands_while_another_peer_is_connecting() {
        let net = Arc::new(MockNet::default());
        let node = embedded_node(&net, test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        let waiting = ip("10.77.0.2");
        let remote = spawn_node(&net, test_config("10.77.0.3", &["10.77.0.1"]));
        let _blocked = net.connect_pair(node.ip, waiting).await;
        for action in [
            PairAction::CreateInvite,
            PairAction::SubmitReply {
                reply: encode_pairing_text("reply", waiting),
            },
            PairAction::Confirm { accept: true },
        ] {
            let result = tokio::time::timeout(
                Duration::from_secs(1),
                node.handle.execute(Command::Pair {
                    peer: waiting,
                    action,
                }),
            )
            .await
            .expect("connecting must not hold the IPC command");
            assert!(result.error.is_none(), "{:?}", result.error);
        }
        let invite = node
            .handle
            .execute(Command::Pair {
                peer: remote.ip,
                action: PairAction::CreateInvite,
            })
            .await;
        assert_eq!(invite_peer(&invite), remote.ip);
        assert!(node
            .handle
            .execute(Command::CancelPairing { peer: remote.ip })
            .await
            .error
            .is_none());
        manual_pair(&node, &remote).await;
        assert!(node
            .handle
            .execute(Command::CancelPairing { peer: waiting })
            .await
            .error
            .is_none());
        wait_connected(&node, remote.ip).await;
        node.handle.shutdown().await;
        remote.handle.shutdown().await;
    }

    fn loopback_node(local: &str, remote: &str) -> TestNode {
        embedded_with_backend(test_config(local, &[remote]), Arc::new(LoopbackBackend))
    }

    #[tokio::test]
    async fn embedded_crossed_invites_reject_bad_input_without_losing_creator() {
        let node = loopback_node("10.77.0.1", "10.77.0.2");
        let peer = ip("10.77.0.2");
        let pair = |action| node.handle.execute(Command::Pair { peer, action });
        let invite = extract_prompt(&pair(PairAction::CreateInvite).await, "invite");
        let wrong = ip("10.77.0.3");
        for invalid in [
            invite.clone(),
            encode_invite_roster("wrong peer", wrong, &[wrong, node.ip]),
            encode_invite_roster("invalid SDK invite", peer, &[node.ip, peer]),
        ] {
            let rejected = pair(PairAction::JoinInvite { invite: invalid }).await;
            assert!(rejected.error.is_some());
        }
        let (remote, reply) = LoopbackBackend.join(&invite, node.ip, peer).await.unwrap();
        let submitted = pair(PairAction::SubmitReply { reply }).await;
        assert!(submitted.error.is_none(), "{:?}", submitted.error);
        assert!(extract_prompt(&submitted, "code") == remote.comparison_code().unwrap());
        node.handle.shutdown().await;
    }

    #[tokio::test]
    async fn embedded_crossed_invites_simultaneous_switch_converges_without_cancel() {
        let left = loopback_node("10.77.0.1", "10.77.0.2");
        let right = loopback_node("10.77.0.2", "10.77.0.1");
        let from_left = |action| {
            left.handle.execute(Command::Pair {
                peer: right.ip,
                action,
            })
        };
        let from_right = |action| {
            right.handle.execute(Command::Pair {
                peer: left.ip,
                action,
            })
        };
        let (first, second) = tokio::join!(
            from_left(PairAction::CreateInvite),
            from_right(PairAction::CreateInvite)
        );
        let (left_answer, right_answer) = tokio::join!(
            from_left(PairAction::JoinInvite {
                invite: extract_prompt(&second, "invite")
            }),
            from_right(PairAction::JoinInvite {
                invite: extract_prompt(&first, "invite")
            })
        );
        for reply in [
            extract_prompt(&left_answer, "reply"),
            extract_prompt(&second, "invite"),
        ] {
            assert!(from_left(PairAction::SubmitReply { reply })
                .await
                .error
                .is_some());
        }
        let selected = PairAction::SubmitReply {
            reply: extract_prompt(&right_answer, "reply"),
        };
        let (accepted, rejected) = tokio::join!(
            from_left(selected.clone()),
            from_right(PairAction::SubmitReply {
                reply: extract_prompt(&left_answer, "reply")
            })
        );
        assert!(accepted.error.is_none(), "{:?}", accepted.error);
        assert!(extract_prompt(&accepted, "code") == extract_prompt(&right_answer, "code"));
        assert!(rejected
            .error
            .unwrap()
            .ui()
            .detail
            .unwrap()
            .contains("将本机应答发给"));
        assert!(from_left(selected).await.error.is_some());
        for node in [&left, &right] {
            assert_eq!(status_of(node).await.peers[0].state, SessionState::Pairing);
        }
        let (first, second) = tokio::join!(
            from_left(PairAction::Confirm { accept: true }),
            from_right(PairAction::Confirm { accept: true })
        );
        assert!(first.error.is_none() && second.error.is_none());
        wait_connected(&left, right.ip).await;
        wait_connected(&right, left.ip).await;
        left.handle.shutdown().await;
        right.handle.shutdown().await;
    }

    #[tokio::test]
    async fn embedded_crossed_invites_lower_address_can_answer_even_after_a_stale_reply() {
        let lower = loopback_node("10.77.0.1", "10.77.0.2");
        let higher = loopback_node("10.77.0.2", "10.77.0.1");
        let answer = |action| {
            lower.handle.execute(Command::Pair {
                peer: higher.ip,
                action,
            })
        };
        let invite = |action| {
            higher.handle.execute(Command::Pair {
                peer: lower.ip,
                action,
            })
        };
        let old = extract_prompt(&answer(PairAction::CreateInvite).await, "invite");
        let (_, stale) = LoopbackBackend
            .join(&old, lower.ip, higher.ip)
            .await
            .unwrap();
        assert!(lower
            .handle
            .execute(Command::CancelPairing { peer: higher.ip })
            .await
            .error
            .is_none());
        assert!(answer(PairAction::CreateInvite).await.error.is_none());
        let created = invite(PairAction::CreateInvite).await;
        let joined = answer(PairAction::JoinInvite {
            invite: extract_prompt(&created, "invite"),
        })
        .await;
        assert!(answer(PairAction::SubmitReply { reply: stale })
            .await
            .error
            .is_some());
        let accepted = invite(PairAction::SubmitReply {
            reply: extract_prompt(&joined, "reply"),
        })
        .await;
        assert!(extract_prompt(&accepted, "code") == extract_prompt(&joined, "code"));
        let (first, second) = tokio::join!(
            answer(PairAction::Confirm { accept: true }),
            invite(PairAction::Confirm { accept: true })
        );
        assert!(first.error.is_none() && second.error.is_none());
        wait_connected(&lower, higher.ip).await;
        wait_connected(&higher, lower.ip).await;
        lower.handle.shutdown().await;
        higher.handle.shutdown().await;
    }

    #[tokio::test]
    async fn embedded_crossed_invites_switch_without_cancelling() {
        let creator = loopback_node("10.77.0.1", "10.77.0.2");
        let joiner = loopback_node("10.77.0.2", "10.77.0.1");
        let create = Command::Pair {
            peer: joiner.ip,
            action: PairAction::CreateInvite,
        };
        let (first, other) = tokio::join!(
            creator.handle.execute(create.clone()),
            joiner.handle.execute(Command::Pair {
                peer: creator.ip,
                action: PairAction::CreateInvite
            })
        );
        let invite = extract_prompt(&first, "invite");
        assert!(creator.handle.execute(create).await.error.is_some());
        let superseded = extract_prompt(&other, "invite");
        let (_, late_reply) = LoopbackBackend
            .join(&superseded, joiner.ip, creator.ip)
            .await
            .unwrap();
        let join = Command::Pair {
            peer: creator.ip,
            action: PairAction::JoinInvite { invite },
        };
        let joined = joiner.handle.execute(join.clone()).await;
        assert!(joined.error.is_none(), "{:?}", joined.error);
        assert!(joiner.handle.execute(join).await.error.is_some());
        assert!(joiner
            .handle
            .execute(Command::Pair {
                peer: creator.ip,
                action: PairAction::SubmitReply { reply: late_reply },
            })
            .await
            .error
            .is_some());
        let submit = Command::Pair {
            peer: joiner.ip,
            action: PairAction::SubmitReply {
                reply: extract_prompt(&joined, "reply"),
            },
        };
        let submitted = creator.handle.execute(submit.clone()).await;
        assert!(submitted.error.is_none());
        assert!(extract_prompt(&submitted, "code") == extract_prompt(&joined, "code"));
        assert!(creator
            .handle
            .execute(Command::Pair {
                peer: joiner.ip,
                action: PairAction::JoinInvite { invite: superseded },
            })
            .await
            .error
            .is_some());
        assert!(creator.handle.execute(submit.clone()).await.error.is_some());
        let confirm = |peer| Command::Pair {
            peer,
            action: PairAction::Confirm { accept: true },
        };
        let (left, right) = tokio::join!(
            creator.handle.execute(confirm(joiner.ip)),
            joiner.handle.execute(confirm(creator.ip))
        );
        assert!(left.error.is_none() && right.error.is_none());
        assert!(creator.handle.execute(submit).await.error.is_some());
        for (node, peer) in [(&creator, joiner.ip), (&joiner, creator.ip)] {
            wait_connected(node, peer).await;
            assert_eq!(status_of(node).await.peers.len(), 1);
        }
        creator.handle.shutdown().await;
        joiner.handle.shutdown().await;
    }

    async fn hold_connection_success(
        actor: &mut Actor,
        peer: VirtualIp,
    ) -> (oneshot::Receiver<CommandOutcome>, Feedback) {
        actor.backend = Arc::new(MockPairingBackend {
            net: Arc::new(MockNet::default()),
        });
        let (reply, invite) = oneshot::channel();
        actor
            .handle_command(
                Command::Pair {
                    peer,
                    action: PairAction::CreateInvite,
                },
                reply,
            )
            .await;
        let created = tokio::time::timeout(Duration::from_secs(5), actor.feedback_rx.recv())
            .await
            .expect("invite creation timed out")
            .unwrap();
        actor.handle_feedback(created).await;
        assert_eq!(invite_peer(&invite.await.unwrap()), peer);
        let submitted = run_bare(
            actor,
            Command::Pair {
                peer,
                action: PairAction::SubmitReply {
                    reply: encode_pairing_text("reply", peer),
                },
            },
        )
        .await;
        assert!(submitted.error.is_none(), "{:?}", submitted.error);
        let (reply, confirmed) = oneshot::channel();
        actor
            .handle_command(
                Command::Pair {
                    peer,
                    action: PairAction::Confirm { accept: true },
                },
                reply,
            )
            .await;
        let success = tokio::time::timeout(Duration::from_secs(5), actor.feedback_rx.recv())
            .await
            .expect("connection timed out")
            .unwrap();
        assert!(matches!(success, Feedback::Connected { result: Ok(_), .. }));
        (confirmed, success)
    }

    #[tokio::test]
    async fn late_failure_cannot_fail_a_retry_or_another_peer() {
        let waiting = ip("10.77.0.2");
        let peer = ip("10.77.0.3");
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        actor.embedded = true;
        let fail = |mut feedback: Feedback| {
            let Feedback::Connected { result, .. } = &mut feedback else {
                unreachable!()
            };
            *result = Err(TransportError::NoDirectPath.into());
            feedback
        };
        let (_, blocked) = hold_connection_success(&mut actor, waiting).await;
        let (_, late) = hold_connection_success(&mut actor, peer).await;
        assert!(run_bare(&mut actor, Command::CancelPairing { peer })
            .await
            .error
            .is_none());
        let (_, retry) = hold_connection_success(&mut actor, peer).await;
        actor.handle_feedback(fail(blocked)).await;
        actor.handle_feedback(retry).await;
        actor.handle_feedback(fail(late)).await;
        let status = actor.status();
        assert_eq!(status.peers.len(), 2);
        assert_eq!(status.peers[0].state, SessionState::Failed);
        assert_eq!(
            status.peers[0].last_failure,
            Some(TransportError::NoDirectPath.into())
        );
        assert_eq!(status.peers[1].state, SessionState::Connected);
        assert!(status.peers[1].last_failure.is_none());
        assert!(run_bare(&mut actor, Command::Disconnect { peer })
            .await
            .error
            .is_none());
    }

    #[tokio::test]
    async fn cancelling_while_connecting_ignores_late_success_during_retry() {
        let peer = ip("10.77.0.2");
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let (mut first, late) = hold_connection_success(&mut actor, peer).await;
        let cancel = run_bare(&mut actor, Command::CancelPairing { peer }).await;
        assert!(cancel.error.is_none(), "{:?}", cancel.error);
        assert!(first.try_recv().unwrap().error.is_some());
        let repeated = run_bare(&mut actor, Command::CancelPairing { peer }).await;
        assert!(repeated.error.is_none() && repeated.events.is_empty());
        let (mut retry, success) = hold_connection_success(&mut actor, peer).await;
        actor.handle_feedback(late).await;
        assert_eq!(actor.status().peers[0].state, SessionState::Connecting);
        assert!(matches!(
            retry.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        actor.handle_feedback(success).await;
        assert!(retry.try_recv().unwrap().error.is_none());
        let too_late = run_bare(&mut actor, Command::CancelPairing { peer }).await;
        assert!(too_late.error.is_some());
        assert_eq!(actor.status().peers[0].state, SessionState::Connected);
        let disconnect = run_bare(&mut actor, Command::Disconnect { peer }).await;
        assert!(disconnect.error.is_none(), "{:?}", disconnect.error);
    }

    #[tokio::test]
    async fn bare_invites_reuse_the_acknowledged_address_without_allocating() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("reuse-bare-invite");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        let assigned = reserve_and_acknowledge(&node).await;
        assert_eq!(assigned, ip("10.77.0.2"));

        for _ in 0..2 {
            let outcome = node.handle.execute(Command::CreateNewInvite).await;
            assert!(outcome.error.is_none(), "{:?}", outcome.error);
            assert_eq!(
                invite_peer(&outcome),
                assigned,
                "the connection stage must never allocate `.3` or `.4`"
            );
        }
        assert!(
            crate::config::load_config(&path)
                .expect("load after invites")
                .peers
                .is_empty(),
            "invitations alone must not persist peers"
        );

        let status = status_of(&node).await;
        assert!(status.peers.is_empty(), "no peer is confirmed yet");
        let reserved: Vec<(VirtualIp, ReservationState)> = status
            .reservations
            .iter()
            .map(|reservation| (reservation.peer, reservation.state))
            .collect();
        assert_eq!(
            reserved,
            vec![(assigned, ReservationState::Acknowledged)],
            "reusing the reservation must not change its state"
        );

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn cancelling_a_reserved_invite_keeps_the_address_reserved() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("cancel-reservation");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        let peer = reserve_and_acknowledge(&node).await;
        assert_eq!(peer, ip("10.77.0.2"));

        let first = node.handle.execute(Command::CreateNewInvite).await;
        assert!(first.error.is_none(), "{:?}", first.error);
        assert_eq!(invite_peer(&first), peer);
        assert_eq!(status_of(&node).await.reservations.len(), 1);

        let cancel = node.handle.execute(Command::CancelPairing { peer }).await;
        assert!(cancel.error.is_none());
        assert_eq!(
            status_of(&node).await.reservations.len(),
            1,
            "only an explicit reservation cancel/delete releases the address, not ending the pairing session"
        );

        let again = node.handle.execute(Command::CreateNewInvite).await;
        assert!(again.error.is_none(), "{:?}", again.error);
        assert_eq!(invite_peer(&again), peer);

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn confirming_persists_the_address_and_the_next_reserve_skips_it() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("confirm-reservation");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        let peer = reserve_and_acknowledge(&node).await;
        assert_eq!(peer, ip("10.77.0.2"));

        let first = node.handle.execute(Command::CreateNewInvite).await;
        assert!(first.error.is_none(), "{:?}", first.error);
        assert_eq!(invite_peer(&first), peer);
        let reply = encode_pairing_text("reply", peer);
        let submitted = node
            .handle
            .execute(Command::Pair {
                peer,
                action: PairAction::SubmitReply { reply },
            })
            .await;
        assert!(submitted.error.is_none(), "{:?}", submitted.error);
        let confirmed = node
            .handle
            .execute(Command::Pair {
                peer,
                action: PairAction::Confirm { accept: true },
            })
            .await;
        assert!(confirmed.error.is_none(), "{:?}", confirmed.error);

        let saved = wait_for_persisted_peers(&path, 1).await;
        assert_eq!(saved.peers[0].virtual_ip, peer);
        assert!(
            status_of(&node).await.reservations.is_empty(),
            "a confirmed address becomes a persisted peer, not a reservation"
        );

        // A fresh address now requires a merged roster from a connected peer.
        // The mock peer half sends its roster; without it the allocator must
        // refuse (see the dedicated roster test).
        let roster = ControlMessage::new(
            "roster-confirm-1",
            ip("10.77.0.2"),
            ip("10.77.0.1"),
            ControlBody::Roster {
                members: vec![ip("10.77.0.1"), ip("10.77.0.2")],
                epoch: 1,
                names: BTreeMap::new(),
                directory: Vec::new(),
                creator: None,
                invite_open: true,
                removals: Vec::new(),
            },
        );
        let sender = net
            .mailboxes
            .lock()
            .expect("mock mailbox lock")
            .get(&(ip("10.77.0.1"), ip("10.77.0.2")))
            .cloned()
            .expect("the node has a control mailbox for .2");
        sender.send(roster).await.expect("deliver roster");

        let deadline = Instant::now() + Duration::from_secs(2);
        let second = loop {
            let outcome = node.handle.execute(Command::Reserve).await;
            if outcome.error.is_none() {
                break outcome;
            }
            assert!(
                Instant::now() < deadline,
                "the roster was never merged: {:?}",
                outcome.error
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(
            credential_event(&second).0,
            ip("10.77.0.3"),
            "the committed address must remain allocated (config-stage reserve)"
        );

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn repeated_invites_for_the_same_peer_reuse_one_reservation() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("repeat-reservation");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        let peer = reserve_and_acknowledge(&node).await;
        assert_eq!(peer, ip("10.77.0.2"));

        for _ in 0..2 {
            let outcome = node
                .handle
                .execute(Command::Pair {
                    peer,
                    action: PairAction::CreateInvite,
                })
                .await;
            assert!(outcome.error.is_none(), "{:?}", outcome.error);
            assert_eq!(invite_peer(&outcome), peer);
        }

        let status = status_of(&node).await;
        assert_eq!(status.reservations.len(), 1);
        assert_eq!(status.reservations[0].peer, peer);

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Ticket 031: manual pairing has no application-level timeout. A REPLY
    /// arriving ten "minutes" later must still complete the same session, and
    /// the reserved address must not be released in the meantime.
    #[tokio::test(start_paused = true)]
    async fn manual_pairing_has_no_application_timeout() {
        let net = Arc::new(MockNet::default());
        let node = spawn_node(&net, creator_config());
        let peer = reserve_and_acknowledge(&node).await;
        assert_eq!(peer, ip("10.77.0.2"));

        let first = node.handle.execute(Command::CreateNewInvite).await;
        assert!(first.error.is_none(), "{:?}", first.error);
        assert_eq!(invite_peer(&first), peer);

        // Advancing well past the old 120 s step limit must not expire the
        // session or return the address to the pool.
        tokio::time::advance(Duration::from_secs(600)).await;
        tokio::task::yield_now().await;
        let status = status_of(&node).await;
        assert_eq!(
            status.reservations.len(),
            1,
            "no timeout may release the invitation reservation"
        );
        assert_eq!(status.reservations[0].peer, peer);

        // The late REPLY is accepted by the same pairing session.
        let reply = encode_pairing_text("reply", peer);
        let submitted = node
            .handle
            .execute(Command::Pair {
                peer,
                action: PairAction::SubmitReply { reply },
            })
            .await;
        assert!(submitted.error.is_none(), "{:?}", submitted.error);

        node.handle.shutdown().await;
    }

    #[tokio::test]
    async fn inviting_a_configured_peer_reuses_its_address_without_writing() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("reinvite-existing");
        let path = dir.join("config.toml");
        let config = NetworkConfig {
            peers: vec![crate::config::PeerConfig {
                virtual_ip: ip("10.77.0.2"),
                label: None,
            }],
            ..creator_config()
        };
        seed_config_file(&path, &config);
        let node = spawn_node_persistent(&net, config, &path);

        let outcome = node
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.2"),
                action: PairAction::CreateInvite,
            })
            .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        let envelope = decode_envelope(&invite_text(&outcome)).expect("valid invite");
        assert_eq!(
            envelope.assigned_ip, None,
            "the connection stage must not carry a configuration address"
        );
        assert_eq!(
            envelope.roster,
            Some(vec![ip("10.77.0.1"), ip("10.77.0.2")])
        );
        assert_eq!(
            crate::config::load_config(&path)
                .expect("load after re-invite")
                .peers
                .len(),
            1,
            "re-pairing an existing peer must not add or allocate a peer"
        );
        assert!(
            status_of(&node).await.reservations.is_empty(),
            "an existing peer is persisted, not a temporary reservation"
        );

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn bare_invite_without_a_reservation_never_allocates() {
        let net = Arc::new(MockNet::default());
        let node = spawn_node(&net, creator_config());

        let outcome = node.handle.execute(Command::CreateNewInvite).await;
        let Some(NetError::Config(ConfigError::Reservation(ref message))) = outcome.error else {
            panic!("bare invite must fail with an actionable reservation error");
        };
        assert!(message.contains("reserve"), "{message}");
        assert!(message.contains("连接阶段不分配地址"), "{message}");
        assert!(invite_text_or_none(&outcome).is_none(), "{message}");
        assert!(
            status_of(&node).await.reservations.is_empty(),
            "nothing may be reserved by the connection stage"
        );

        node.handle.shutdown().await;
    }

    #[test]
    fn acknowledged_reservation_outranks_configured_peers_without_mixing() {
        let config = test_config("10.77.0.1", &["10.77.0.3"]);
        let (mut actor, _events) = bare_actor(config);
        actor.reservations.merge(Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            JoinNonce::from_bytes([1; 8]),
            ReservationState::Acknowledged,
            true,
            1,
            0,
        ));
        // A second, still-Offered reservation is not a candidate at all.
        actor.reservations.merge(Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.4"),
            JoinNonce::from_bytes([4; 8]),
            ReservationState::Offered,
            true,
            1,
            0,
        ));

        let candidates = actor
            .invite_candidates()
            .expect("candidates resolve despite the configured peer");
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].peer, ip("10.77.0.2"));
        assert_eq!(candidates[0].kind, InviteCandidateKind::Reservation);
        assert_eq!(
            candidates[0].reservation,
            Some(ReservationState::Acknowledged)
        );
        assert_eq!(candidates[0].session, SessionState::Idle);
        assert_eq!(
            candidates[0].label, None,
            "the reserved address has no configured label"
        );
        assert_eq!(
            actor.reuse_invite_address(None).unwrap(),
            ip("10.77.0.2"),
            "the configured `.3` peer must never be mixed into this tier"
        );
    }

    #[test]
    fn offered_only_reservation_is_not_a_bare_invite_candidate() {
        let (mut actor, _events) = bare_actor(creator_config());
        actor.reservations.merge(Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            JoinNonce::from_bytes([2; 8]),
            ReservationState::Offered,
            true,
            1,
            0,
        ));

        assert!(
            actor.invite_candidates().unwrap().is_empty(),
            "an Offered reservation is not a candidate until reserve ack"
        );
        let error = actor
            .reuse_invite_address(None)
            .expect_err("an Offered-only reservation cannot be reused by bare invite");
        let message = error.to_string();
        assert!(message.contains("尚未确认"), "{message}");
        assert!(message.contains("reserve ack"), "{message}");
        assert!(message.contains("没有已配置成员"), "{message}");
    }

    #[test]
    fn candidate_query_excludes_active_sessions_and_keeps_non_active_peers() {
        let addresses = [
            "10.77.0.2",
            "10.77.0.3",
            "10.77.0.4",
            "10.77.0.5",
            "10.77.0.6",
            "10.77.0.7",
            "10.77.0.8",
        ];
        let config = test_config("10.77.0.1", &addresses);
        let (mut actor, _events) = bare_actor(config);
        let states = [
            SessionState::Pairing,
            SessionState::Connecting,
            SessionState::Connected,
            SessionState::Reconnecting,
            SessionState::Idle,
            SessionState::Closed,
            SessionState::Failed,
        ];
        for (address, state) in addresses.iter().zip(states) {
            actor.sessions.records.insert(
                ip(address),
                PeerRecord {
                    state,
                    ..PeerRecord::idle()
                },
            );
        }

        let candidates = actor.invite_candidates().unwrap();
        assert_eq!(candidates.len(), 3, "{candidates:?}");
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.peer)
                .collect::<Vec<_>>(),
            vec![ip("10.77.0.6"), ip("10.77.0.7"), ip("10.77.0.8")],
            "Pairing/Connecting/Connected/Reconnecting must never be candidates"
        );
        assert_eq!(candidates[0].session, SessionState::Idle);
        assert_eq!(candidates[1].session, SessionState::Closed);
        assert_eq!(candidates[2].session, SessionState::Failed);
    }

    #[test]
    fn active_acknowledged_reservations_are_not_candidates_and_configured_peers_fill_in() {
        let config = test_config("10.77.0.1", &["10.77.0.3"]);
        let (mut actor, _events) = bare_actor(config);
        actor.reservations.merge(Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            JoinNonce::from_bytes([5; 8]),
            ReservationState::Acknowledged,
            true,
            1,
            0,
        ));
        actor.sessions.records.insert(
            ip("10.77.0.2"),
            PeerRecord {
                state: SessionState::Connected,
                ..PeerRecord::idle()
            },
        );

        let candidates = actor.invite_candidates().unwrap();
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].peer, ip("10.77.0.3"));
        assert_eq!(candidates[0].kind, InviteCandidateKind::ConfiguredPeer);
    }

    #[test]
    fn acknowledged_reservation_still_outranks_non_active_configured_peers() {
        let config = test_config("10.77.0.1", &["10.77.0.3"]);
        let (mut actor, _events) = bare_actor(config);
        actor.reservations.merge(Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            JoinNonce::from_bytes([6; 8]),
            ReservationState::Acknowledged,
            true,
            1,
            0,
        ));

        let candidates = actor.invite_candidates().unwrap();
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].peer, ip("10.77.0.2"));
        assert_eq!(candidates[0].kind, InviteCandidateKind::Reservation);
    }

    #[test]
    fn all_configured_peers_active_is_an_actionable_disconnect_error() {
        let config = test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]);
        let (mut actor, _events) = bare_actor(config);
        for (address, state) in [
            ("10.77.0.2", SessionState::Connected),
            ("10.77.0.3", SessionState::Reconnecting),
        ] {
            actor.sessions.records.insert(
                ip(address),
                PeerRecord {
                    state,
                    ..PeerRecord::idle()
                },
            );
        }

        assert!(actor.invite_candidates().unwrap().is_empty());
        let error = actor
            .reuse_invite_address(None)
            .expect_err("all active targets need an explicit disconnect first");
        let message = error.to_string();
        assert!(message.contains("disconnect"), "{message}");
        assert!(message.contains("活动会话"), "{message}");
        assert!(message.contains("invite"), "{message}");
        assert!(!message.contains("reserve ack"), "{message}");
        assert_eq!(error.exit_code(), 2);

        let query_error = actor
            .queryable_invite_candidates()
            .expect_err("the read-only query uses the same actionable error");
        assert_eq!(query_error.to_string(), message);
    }

    #[test]
    fn pairing_only_invite_targets_are_not_a_bare_disconnect_dead_end() {
        let config = test_config("10.77.0.1", &["10.77.0.2"]);
        let (mut actor, _events) = bare_actor(config);
        actor.sessions.records.insert(
            ip("10.77.0.2"),
            PeerRecord {
                state: SessionState::Pairing,
                ..PeerRecord::idle()
            },
        );

        assert!(actor.invite_candidates().unwrap().is_empty());
        let error = actor
            .queryable_invite_candidates()
            .expect_err("a Pairing-only target still has no invite candidate");
        let message = error.to_string();
        assert!(message.contains("配对中"), "{message}");
        assert!(message.contains("invite <IP>"), "{message}");
        assert!(message.contains("替换进行中的配对"), "{message}");
        assert!(
            !message.contains("请先执行裸 `disconnect`"),
            "bare disconnect cannot list a Pairing peer, so the hint must not point at it: {message}"
        );
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn mixed_pairing_and_disconnectable_targets_keep_both_hints() {
        let config = test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]);
        let (mut actor, _events) = bare_actor(config);
        for (address, state) in [
            ("10.77.0.2", SessionState::Connected),
            ("10.77.0.3", SessionState::Pairing),
        ] {
            actor.sessions.records.insert(
                ip(address),
                PeerRecord {
                    state,
                    ..PeerRecord::idle()
                },
            );
        }

        let error = actor
            .queryable_invite_candidates()
            .expect_err("an active target still has no invite candidate");
        let message = error.to_string();
        assert!(message.contains("请先执行裸 `disconnect`"), "{message}");
        assert!(
            message.contains("其中仍在配对中的目标不会被裸 `disconnect` 列出"),
            "{message}"
        );
        assert!(message.contains("invite <IP>"), "{message}");
    }

    #[test]
    fn invite_candidates_do_not_echo_a_control_character_label() {
        let mut config = test_config("10.77.0.1", &["10.77.0.2"]);
        config.peers[0].label = Some("bad\nname".to_string());
        let (actor, _events) = bare_actor(config);

        let candidates = actor.invite_candidates().unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0].label, None,
            "a label with a control character must never reach the invite list"
        );

        // A safe label is still trimmed and shown.
        let mut config = test_config("10.77.0.1", &["10.77.0.3"]);
        config.peers[0].label = Some("  fedora-vm  ".to_string());
        let (actor, _events) = bare_actor(config);
        let candidates = actor.invite_candidates().unwrap();
        assert_eq!(candidates[0].label.as_deref(), Some("fedora-vm"));
    }

    #[test]
    fn bare_invite_uses_configured_peers_when_no_acknowledged_reservation_exists() {
        let config = test_config("10.77.0.1", &["10.77.0.2"]);
        let (actor, _events) = bare_actor(config);

        let candidates = actor.invite_candidates().unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].peer, ip("10.77.0.2"));
        assert_eq!(candidates[0].kind, InviteCandidateKind::ConfiguredPeer);
        assert_eq!(candidates[0].reservation, None);
        assert_eq!(candidates[0].session, SessionState::Idle);
        assert_eq!(actor.reuse_invite_address(None).unwrap(), ip("10.77.0.2"));
    }

    #[test]
    fn bare_invite_refuses_to_choose_between_multiple_configured_peers() {
        let config = test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]);
        let (actor, _events) = bare_actor(config);

        assert_eq!(actor.invite_candidates().unwrap().len(), 2);
        let error = actor
            .reuse_invite_address(None)
            .expect_err("several configured peers require an explicit choice");
        let message = error.to_string();
        assert!(message.contains("10.77.0.2"), "{message}");
        assert!(message.contains("10.77.0.3"), "{message}");
        assert!(message.contains("invite <IP>"), "{message}");
        assert!(message.contains("多个已配置成员"), "{message}");
    }

    #[test]
    fn zero_candidates_error_names_both_new_and_existing_member_paths() {
        let (actor, _events) = bare_actor(creator_config());
        assert!(actor.invite_candidates().unwrap().is_empty());

        let error = actor
            .reuse_invite_address(None)
            .expect_err("there is nothing to invite");
        let message = error.to_string();
        assert!(message.contains("reserve ack"), "{message}");
        assert!(message.contains("没有已配置成员"), "{message}");
        assert!(message.contains("连接阶段不分配地址"), "{message}");
        assert_eq!(error.exit_code(), 2);

        let query_error = actor
            .queryable_invite_candidates()
            .expect_err("the read-only query surfaces the same actionable error");
        assert_eq!(query_error.to_string(), message);
    }

    #[tokio::test]
    async fn query_invite_candidates_reports_zero_candidates_as_an_actionable_error() {
        let net = Arc::new(MockNet::default());
        let node = spawn_node(&net, creator_config());

        let outcome = node.handle.execute(Command::QueryInviteCandidates).await;
        let Some(NetError::Config(ConfigError::Reservation(ref message))) = outcome.error else {
            panic!("zero candidates must be an actionable reservation error");
        };
        assert!(message.contains("reserve"), "{message}");
        assert!(message.contains("reserve ack"), "{message}");
        assert!(message.contains("没有已配置成员"), "{message}");
        assert!(outcome.invite_candidates.is_none());

        node.handle.shutdown().await;
    }

    #[tokio::test]
    async fn query_invite_candidates_is_read_only_and_carries_the_configured_label() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("query-candidates");
        let path = dir.join("config.toml");
        let config = NetworkConfig {
            peers: vec![PeerConfig {
                virtual_ip: ip("10.77.0.2"),
                label: Some("fedora-vm".to_string()),
            }],
            ..creator_config()
        };
        seed_config_file(&path, &config);
        let before = std::fs::read(&path).expect("config before query");
        let node = spawn_node_persistent(&net, config, &path);

        let outcome = node.handle.execute(Command::QueryInviteCandidates).await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        let candidates = outcome
            .invite_candidates
            .expect("the query returns candidates");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].peer, ip("10.77.0.2"));
        assert_eq!(candidates[0].kind, InviteCandidateKind::ConfiguredPeer);
        assert_eq!(candidates[0].label.as_deref(), Some("fedora-vm"));
        assert_eq!(candidates[0].session, SessionState::Idle);

        assert_eq!(
            std::fs::read(&path).expect("config after query"),
            before,
            "a read-only candidate query must not rewrite the config"
        );
        let status = status_of(&node).await;
        assert!(status.reservations.is_empty());
        assert!(status
            .peers
            .iter()
            .all(|peer| peer.state == SessionState::Idle));
        assert!(outcome.events.is_empty());

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn multiple_acknowledged_reservations_require_an_explicit_invite() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("multi-ack-invite");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let node = spawn_node_persistent(&net, creator_config(), &path);

        let first = reserve_and_acknowledge(&node).await;
        assert_eq!(first, ip("10.77.0.2"));
        // Ticket 036: a second joiner requires the explicit `reserve new`.
        let reserved = node.handle.execute(Command::ReserveNew).await;
        let (second, text) = credential_event(&reserved);
        assert_eq!(second, ip("10.77.0.3"));
        let credential = JoinCredential::decode(&text).expect("credential");
        let acked = node
            .handle
            .execute(Command::ReserveAck {
                receipt: credential.receipt(JoinNonce::from_bytes([3; 8])).encode(),
            })
            .await;
        assert!(acked.error.is_none(), "{:?}", acked.error);

        let ambiguous = node.handle.execute(Command::CreateNewInvite).await;
        let Some(NetError::Config(ConfigError::Reservation(ref message))) = ambiguous.error else {
            panic!("multiple reservations must refuse to choose silently");
        };
        assert!(message.contains("10.77.0.2"), "{message}");
        assert!(message.contains("10.77.0.3"), "{message}");
        assert!(message.contains("invite <IP>"), "{message}");
        assert!(invite_text_or_none(&ambiguous).is_none(), "{message}");

        // An explicit choice reuses exactly that reservation.
        let chosen = node
            .handle
            .execute(Command::Pair {
                peer: second,
                action: PairAction::CreateInvite,
            })
            .await;
        assert!(chosen.error.is_none(), "{:?}", chosen.error);
        assert_eq!(invite_peer(&chosen), second);
        let envelope = decode_envelope(&invite_text(&chosen)).expect("valid invite");
        assert_eq!(envelope.assigned_ip, None);
        assert!(envelope
            .roster
            .as_ref()
            .is_some_and(|roster| roster.contains(&second)));

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn acknowledged_reservation_joins_with_the_locally_configured_address() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("ack-join-local");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let creator = spawn_node_persistent(&net, creator_config(), &path);

        // A reserves .2, C configures .2 from the credential, A acknowledges.
        let assigned = reserve_and_acknowledge(&creator).await;
        assert_eq!(assigned, ip("10.77.0.2"));
        let invite = creator.handle.execute(Command::CreateNewInvite).await;
        assert!(invite.error.is_none(), "{:?}", invite.error);
        assert_eq!(invite_peer(&invite), assigned);
        let invite_text = invite_text(&invite);
        let envelope = decode_envelope(&invite_text).expect("valid invite");
        assert_eq!(envelope.assigned_ip, None);
        assert_eq!(
            envelope.roster,
            Some(vec![ip("10.77.0.1"), ip("10.77.0.2")])
        );
        assert!(
            !crate::config::load_config(&path)
                .expect("load after invite")
                .peers
                .iter()
                .any(|peer| peer.virtual_ip == ip("10.77.0.4")),
            "the connection stage must never reallocate `.4`"
        );

        let joiner_config = NetworkConfig {
            virtual_ip: assigned,
            peers: vec![crate::config::PeerConfig {
                virtual_ip: ip("10.77.0.1"),
                label: None,
            }],
            ..creator_config()
        };
        let joiner = spawn_node(&net, joiner_config);
        let joined = joiner
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite {
                    invite: invite_text,
                },
            })
            .await;
        assert!(joined.error.is_none(), "{:?}", joined.error);
        let confirmed = joiner
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::Confirm { accept: true },
            })
            .await;
        assert!(confirmed.error.is_none(), "{:?}", confirmed.error);

        creator.handle.shutdown().await;
        joiner.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn explicit_invite_reuses_an_offered_reservation() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("offered-invite");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let node = spawn_node_persistent(&net, creator_config(), &path);

        let reserved = node.handle.execute(Command::Reserve).await;
        let (assigned, _) = credential_event(&reserved);
        assert_eq!(assigned, ip("10.77.0.2"));

        let outcome = node
            .handle
            .execute(Command::Pair {
                peer: assigned,
                action: PairAction::CreateInvite,
            })
            .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(invite_peer(&outcome), assigned);
        let envelope = decode_envelope(&invite_text(&outcome)).expect("valid invite");
        assert_eq!(envelope.assigned_ip, None);
        assert_eq!(
            status_of(&node).await.reservations[0].state,
            ReservationState::Offered,
            "the connection stage must not promote the reservation"
        );

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    fn invite_text_or_none(outcome: &CommandOutcome) -> Option<String> {
        outcome.events.iter().find_map(|event| match event {
            Event::PairingPrompt(PairingPrompt::Invite { text, .. }) => Some(text.clone()),
            _ => None,
        })
    }

    #[test]
    fn merging_a_roster_clears_reservations_for_persisted_peers() {
        let (mut actor, _events) = bare_actor(creator_config());
        actor.reservations.merge(Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            [1; crate::reservation::NONCE_LEN].into(),
            ReservationState::Offered,
            true,
            1,
            0,
        ));

        actor
            .merge_peers_and_persist(&[ip("10.77.0.2")])
            .expect("merge");

        assert_eq!(actor.config.peers.len(), 1);
        assert!(
            actor.reservations.is_empty(),
            "a persisted peer must not also be listed as a pending reservation"
        );
    }

    #[tokio::test]
    async fn online_reserve_fills_holes_but_skips_roster_only_members_and_high_hosts() {
        let config = test_config("10.77.0.1", &["10.77.0.254"]);
        let (mut actor, _events) = bare_actor(config);
        // A connected control stream satisfies the fresh-address-book rule,
        // so the allocator proceeds to the address check.
        actor.controls.insert(
            ip("10.77.0.9"),
            MockControlTransport::new(
                Arc::new(MockNet::default()),
                ip("10.77.0.1"),
                ip("10.77.0.9"),
            ),
        );
        actor.rosters.insert(
            ip("10.77.0.9"),
            vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.9")],
        );
        for occupied in ["10.77.0.1", "10.77.0.2", "10.77.0.254"] {
            assert!(actor
                .reserve_inner(ReserveMode::At(ip(occupied)))
                .await
                .is_err());
        }
        let (entry, text) = actor.reserve_inner(ReserveMode::Bare).await.unwrap();
        assert_eq!(entry.assigned, ip("10.77.0.3"));
        assert_eq!(
            JoinCredential::decode(&text).unwrap().assigned(),
            entry.assigned
        );
    }

    #[test]
    fn the_actor_refuses_a_new_reservation_above_the_peer_limit() {
        let full: Vec<String> = (2..=9).map(|last| format!("10.77.0.{last}")).collect();
        let peers: Vec<&str> = full.iter().map(String::as_str).collect();
        let config = test_config("10.77.0.1", &peers);
        let (mut actor, _events) = bare_actor(config);
        actor.controls.insert(
            ip("10.77.0.9"),
            MockControlTransport::new(
                Arc::new(MockNet::default()),
                ip("10.77.0.1"),
                ip("10.77.0.9"),
            ),
        );
        let roster: Vec<VirtualIp> = actor
            .config
            .peers
            .iter()
            .map(|peer| peer.virtual_ip)
            .collect();
        actor.rosters.insert(ip("10.77.0.9"), roster);

        let error = actor
            .allocate_reservation_address()
            .expect_err("the peer limit is reached");
        assert!(
            matches!(error, NetError::Config(ConfigError::TooManyPeers(8))),
            "unexpected error: {error:?}"
        );
        assert_eq!(
            error.exit_code(),
            2,
            "peer-limit exhaustion is a stable config-category error"
        );
    }

    #[test]
    fn an_explicit_invite_only_accepts_configured_or_reserved_addresses() {
        let config = test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]);
        let (actor, _events) = bare_actor(config);

        // `invite .2` re-pairs an existing configured peer without allocating.
        assert_eq!(
            actor.reuse_invite_address(Some(ip("10.77.0.2"))).unwrap(),
            ip("10.77.0.2")
        );

        // An arbitrary same-subnet address is not a new-member invitation.
        let error = actor
            .reuse_invite_address(Some(ip("10.77.0.9")))
            .expect_err("unconfigured addresses must be rejected");
        assert!(
            matches!(
                error,
                NetError::Config(ConfigError::PeerNotConfigured(address))
                    if address == ip("10.77.0.9").get()
            ),
            "unexpected error: {error:?}"
        );
        assert_eq!(error.exit_code(), 2);
    }

    #[tokio::test]
    async fn a_new_address_requires_a_merged_roster_not_just_a_control_stream() {
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        actor.controls.insert(
            ip("10.77.0.2"),
            MockControlTransport::new(
                Arc::new(MockNet::default()),
                ip("10.77.0.1"),
                ip("10.77.0.2"),
            ),
        );

        let error = actor
            .allocate_reservation_address()
            .expect_err("a control stream without a roster is not a fresh book");
        assert!(
            matches!(
                &error,
                NetError::Pairing(PairingError::NotReady(message))
                    if message.contains("地址簿尚未合并")
            ),
            "unexpected error: {error:?}"
        );
        assert_eq!(
            error.exit_code(),
            5,
            "an unmerged roster is a user-correctable pairing condition"
        );

        actor
            .handle_roster(
                ip("10.77.0.2"),
                vec![ip("10.77.0.1"), ip("10.77.0.2")],
                BTreeMap::new(),
                Vec::new(),
                MembershipPolicy::default(),
            )
            .await;
        let assigned = actor
            .allocate_reservation_address()
            .expect("after a roster merge, allocation is allowed");
        assert_eq!(assigned, ip("10.77.0.3"));
    }

    #[tokio::test]
    async fn legacy_invite_join_requires_the_configured_address_to_match_the_old_rule() {
        let net = Arc::new(MockNet::default());
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.5"),
            peers: Vec::new(),
            ..creator_config()
        };
        let node = spawn_node(&net, config);
        let invite = encode_pairing_text("sdk-invite", ip("10.77.0.1"));

        let outcome = node
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite { invite },
            })
            .await;
        match outcome.error {
            Some(NetError::Pairing(PairingError::InvalidText(message))) => {
                assert!(message.contains("旧版 INVITE"), "{message}");
                assert!(message.contains("本机地址应为 10.77.0.2"), "{message}");
                assert!(message.contains("当前配置为 10.77.0.5"), "{message}");
                assert!(message.contains("重新 invite"), "{message}");
                assert!(!message.contains("config set-address"), "{message}");
            }
            other => panic!("expected a legacy mismatch rejection, got {other:?}"),
        }
        node.handle.shutdown().await;
    }

    #[tokio::test]
    async fn legacy_invite_join_proceeds_when_the_configured_address_matches() {
        let net = Arc::new(MockNet::default());
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.2"),
            peers: Vec::new(),
            ..creator_config()
        };
        let node = spawn_node(&net, config);
        let invite = encode_pairing_text("sdk-invite", ip("10.77.0.1"));

        let outcome = node
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite { invite },
            })
            .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);

        node.handle.shutdown().await;
    }

    #[tokio::test]
    async fn join_with_empty_peers_rejects_an_unbound_roster_invite() {
        use crate::pairing::encode_invite_v2;

        let net = Arc::new(MockNet::default());
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.4"),
            peers: Vec::new(),
            ..creator_config()
        };
        let node = spawn_node(&net, config);
        // The envelope's roster mirrors the node, but an empty address book
        // has no trusted inviter; only the legacy derivation binds it.
        let invite = encode_invite_v2(
            "sdk-invite",
            ip("10.77.0.1"),
            ip("10.77.0.4"),
            &[ip("10.77.0.1"), ip("10.77.0.4")],
        );

        let outcome = node
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite { invite },
            })
            .await;
        match outcome.error {
            Some(NetError::Pairing(PairingError::InvalidText(message))) => {
                assert!(message.contains("config init"), "{message}");
                assert!(message.contains("p2pjoin1"), "{message}");
                assert!(!message.contains("config set-address"), "{message}");
            }
            other => panic!("expected an unbound inviter rejection, got {other:?}"),
        }
        node.handle.shutdown().await;
    }

    #[tokio::test]
    async fn join_with_empty_peers_accepts_a_roster_invite_for_the_legacy_derived_address() {
        use crate::pairing::encode_invite_v2;

        let net = Arc::new(MockNet::default());
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.2"),
            peers: Vec::new(),
            ..creator_config()
        };
        let node = spawn_node(&net, config);
        // derive_self_ip(10.77.0.1) = 10.77.0.2, so the empty book still binds
        // this inviter and the legitimate first join continues to work.
        let invite = encode_invite_v2(
            "sdk-invite",
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            &[ip("10.77.0.1"), ip("10.77.0.2")],
        );

        let outcome = node
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite { invite },
            })
            .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        node.handle.shutdown().await;
    }

    #[tokio::test]
    async fn join_with_a_peer_table_rejects_an_inviter_outside_it() {
        use crate::pairing::encode_invite_v2;

        let net = Arc::new(MockNet::default());
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.4"),
            peers: vec![PeerConfig {
                virtual_ip: ip("10.77.0.3"),
                label: None,
            }],
            ..creator_config()
        };
        let node = spawn_node(&net, config);
        let invite = encode_invite_v2(
            "sdk-invite",
            ip("10.77.0.1"),
            ip("10.77.0.4"),
            &[ip("10.77.0.1"), ip("10.77.0.4")],
        );

        let outcome = node
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite { invite },
            })
            .await;
        match outcome.error {
            Some(NetError::Pairing(PairingError::InvalidText(message))) => {
                assert!(message.contains("不在本机地址簿"), "{message}");
            }
            other => panic!("expected an unknown-inviter rejection, got {other:?}"),
        }
        node.handle.shutdown().await;
    }

    #[tokio::test]
    async fn join_invite_over_the_peer_limit_is_rejected() {
        use crate::pairing::encode_invite_v2;

        let dir = unique_dir("join-limit");
        let path = dir.join("config.toml");
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.20"),
            // Bind the inviter so the peer-limit check is what rejects this
            // INVITE (ticket 035/036).
            peers: vec![PeerConfig {
                virtual_ip: ip("10.77.0.1"),
                label: None,
            }],
            ..creator_config()
        };
        seed_config_file(&path, &config);
        let before = std::fs::read(&path).expect("read seed");
        let handle = persistent_fixture(config, &path);
        let mut roster: Vec<VirtualIp> = (1..=10)
            .map(|last| ip(&format!("10.77.0.{last}")))
            .collect();
        // The address book must name the assigned address (ticket 026).
        roster.push(ip("10.77.0.20"));
        let invite = encode_invite_v2("sdk-invite", ip("10.77.0.1"), ip("10.77.0.20"), &roster);

        let outcome = handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite { invite },
            })
            .await;

        assert!(
            matches!(
                outcome.error,
                Some(NetError::Config(crate::error::ConfigError::TooManyPeers(
                    10
                )))
            ),
            "unexpected outcome: {:?}",
            outcome.error
        );
        assert_eq!(
            std::fs::read(&path).expect("read after rejection"),
            before,
            "a rejected merge must not write"
        );
        let status = handle.execute(Command::QueryStatus).await;
        let peers = status.status.expect("status").peers;
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].peer, ip("10.77.0.1"));

        handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn query_status_lists_configured_peers() {
        let (handle, peer) = fixture();
        let outcome = handle.execute(Command::QueryStatus).await;
        assert!(outcome.error.is_none());
        let status = outcome.status.expect("QueryStatus returns a snapshot");
        assert_eq!(status.engine, EngineState::Running);
        assert_eq!(status.peers.len(), 1);
        assert_eq!(status.peers[0].peer, peer);
        assert_eq!(status.peers[0].state, SessionState::Idle);
        assert_eq!(status.peers[0].generation, None);
        assert_eq!(status.peers[0].rtt_ms, None);
        assert_eq!(status.drop_unknown_address, 0);
        assert_eq!(status.drop_peer_offline, 0);
        assert_eq!(status.drop_invalid, 0);

        let json = serde_json::to_string(&status).expect("snapshot is serializable");
        let decoded: StatusSnapshot = serde_json::from_str(&json).expect("snapshot roundtrips");
        assert_eq!(decoded, status);
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn pairing_steps_without_a_session_are_rejected() {
        // Ticket 026 defers persistence, so a peer need not be configured
        // before it is invited; but a later step still requires a live
        // pairing session.
        let (handle, _peer) = fixture();
        let outcome = handle
            .execute(Command::Pair {
                peer: ip("10.77.0.9"),
                action: PairAction::SubmitReply {
                    reply: "p2pnet1:unknown".to_string(),
                },
            })
            .await;
        match outcome.error {
            Some(error @ NetError::Pairing(PairingError::NoActiveSession)) => {
                assert_eq!(
                    error.exit_code(),
                    5,
                    "no session must not be internal (exit 7)"
                );
                assert!(error.to_string().contains("重新执行 invite"), "{error}");
            }
            other => panic!("expected a no-session rejection, got {other:?}"),
        }
        // The actor still answers commands afterwards.
        let status = handle.execute(Command::QueryStatus).await;
        assert!(status.error.is_none());
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn disconnect_of_an_idle_peer_is_rejected() {
        let (handle, peer) = fixture();
        let outcome = handle.execute(Command::Disconnect { peer }).await;
        match outcome.error {
            Some(error @ NetError::Pairing(PairingError::NotConnected)) => {
                assert_eq!(
                    error.exit_code(),
                    5,
                    "an idle peer must not be reported as an internal error"
                );
                assert!(error.to_string().contains("peer 未连接"), "{error}");
            }
            other => panic!("expected a not-connected rejection, got {other:?}"),
        }
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn start_and_stop_produce_engine_states() {
        let (handle, _peer) = fixture();
        let mut events = handle.subscribe();
        assert!(handle.execute(Command::Start).await.error.is_none());
        let outcome = handle.execute(Command::Stop).await;
        assert!(outcome.error.is_none());

        let mut saw_stopping = false;
        let mut saw_stopped = false;
        tokio::time::timeout(Duration::from_secs(2), async {
            while !(saw_stopping && saw_stopped) {
                if let Ok(Event::EngineState(state)) = events.recv().await {
                    saw_stopping |= state == EngineState::Stopping;
                    saw_stopped |= state == EngineState::Stopped;
                }
            }
        })
        .await
        .expect("engine stop events were not broadcast");
        handle.shutdown().await;
    }

    #[test]
    fn duplicate_pairing_replaces_the_previous_session() {
        let mut table = SessionTable::new();
        let peer = ip("10.77.0.2");
        let (first, previous) = table.start_pairing(peer).unwrap();
        assert!(previous.is_none());
        let (second, previous) = table.start_pairing(peer).unwrap();
        assert!(previous.is_some());
        assert_ne!(first, second);
        assert_eq!(table.records.len(), 1);
        assert_eq!(table.state(peer), SessionState::Pairing);
    }

    #[test]
    fn pairing_an_active_session_is_rejected() {
        for state in [
            SessionState::Connecting,
            SessionState::Connected,
            SessionState::Reconnecting,
        ] {
            assert!(ensure_pairing_allowed(state).is_err(), "state {state:?}");
        }
        for state in [
            SessionState::Idle,
            SessionState::Pairing,
            SessionState::Failed,
            SessionState::Closed,
        ] {
            assert!(ensure_pairing_allowed(state).is_ok(), "state {state:?}");
        }
    }

    /// Ticket 042: explicit `invite <IP>` toward an active session still
    /// returns `AlreadyConnected` and must not auto-disconnect it.
    #[tokio::test]
    async fn explicit_invite_to_an_active_session_returns_already_connected() {
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let peer = ip("10.77.0.2");
        actor.sessions.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Connected,
                ..PeerRecord::idle()
            },
        );

        let (reply, response) = oneshot::channel();
        actor
            .handle_pair(peer, PairAction::CreateInvite, reply)
            .await;
        let outcome = response.await.expect("command reply");
        assert!(
            matches!(
                outcome.error,
                Some(NetError::Pairing(PairingError::AlreadyConnected))
            ),
            "{:?}",
            outcome.error
        );
        assert_eq!(
            actor.sessions.state(peer),
            SessionState::Connected,
            "the actor must never disconnect automatically"
        );
    }

    #[test]
    fn disconnect_clears_active_and_failed_sessions_but_not_idle() {
        for state in [
            SessionState::Idle,
            SessionState::Pairing,
            SessionState::Closed,
        ] {
            assert!(ensure_disconnectable(state).is_err(), "state {state:?}");
        }
        for state in [
            SessionState::Connecting,
            SessionState::Connected,
            SessionState::Reconnecting,
            SessionState::Failed,
        ] {
            assert!(ensure_disconnectable(state).is_ok(), "state {state:?}");
        }
    }

    #[tokio::test]
    async fn status_reports_rtt_from_the_data_plane() {
        use crate::mock_link::{MockLink, MOCK_RTT_MS};

        let config = config();
        let peer = config.peers[0].virtual_ip;
        let io = MockIo::new();
        let (events, _events_rx) = broadcast::channel(64);
        let plane = spawn_data_plane(&config, Box::new(io.clone()), Arc::new(io), events.clone());
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));
        let handle = ActorHandle::spawn(config, plane, events);

        let outcome = handle.execute(Command::QueryStatus).await;
        let status = outcome.status.expect("QueryStatus returns a snapshot");
        assert_eq!(status.peers[0].stats.rtt_ms, Some(MOCK_RTT_MS));
        assert_eq!(status.peers[0].rtt_ms, Some(f64::from(MOCK_RTT_MS)));
        handle.shutdown().await;
    }

    // ---- Three-node introduction simulation (ticket 021) -------------------
    //
    // These tests replace the SDK pairing backend with in-memory links and
    // control channels. They prove the actor-level control flow and automatic
    // B-C pairing; they are NOT evidence of a real three-machine deployment
    // (ticket 015 owns that).

    use crate::introduction::{ControlSendError, ControlStats};
    use crate::mock_link::MockLink;
    use crate::pairing::{
        decode_envelope, encode_invite_roster, encode_invite_v2, encode_pairing_text,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Default)]
    struct MockNet {
        mailboxes: std::sync::Mutex<HashMap<(VirtualIp, VirtualIp), mpsc::Sender<ControlMessage>>>,
        halves: std::sync::Mutex<HashMap<(VirtualIp, VirtualIp), MockControlLink>>,
    }

    struct MockControlTransport {
        net: Arc<MockNet>,
        owner: VirtualIp,
        remote: VirtualIp,
        incoming: std::sync::Mutex<Option<mpsc::Receiver<ControlMessage>>>,
        sent: AtomicU64,
        received: AtomicU64,
    }

    impl MockControlTransport {
        fn new(net: Arc<MockNet>, owner: VirtualIp, remote: VirtualIp) -> Arc<Self> {
            let (tx, rx) = mpsc::channel(64);
            net.mailboxes
                .lock()
                .expect("mock mailbox lock")
                .insert((owner, remote), tx);
            Arc::new(Self {
                net,
                owner,
                remote,
                incoming: std::sync::Mutex::new(Some(rx)),
                sent: AtomicU64::new(0),
                received: AtomicU64::new(0),
            })
        }
    }

    #[async_trait]
    impl ControlTransport for MockControlTransport {
        async fn send_control(&self, message: &ControlMessage) -> Result<(), ControlSendError> {
            // Route over this authenticated channel (owner -> remote); the
            // body's `to`/`from` describe the signalling endpoints and may be
            // a forwarded pair, not this channel's owner.
            let target = self
                .net
                .mailboxes
                .lock()
                .expect("mock mailbox lock")
                .get(&(self.remote, self.owner))
                .cloned();
            let Some(target) = target else {
                return Err(ControlSendError::Closed);
            };
            target
                .send(message.clone())
                .await
                .map_err(|_| ControlSendError::Closed)?;
            self.sent.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn take_incoming(&self) -> Option<mpsc::Receiver<ControlMessage>> {
            self.incoming.lock().expect("mock incoming lock").take()
        }

        fn stats(&self) -> ControlStats {
            ControlStats {
                sent: self.sent.load(Ordering::Relaxed),
                received: self.received.load(Ordering::Relaxed),
                ..ControlStats::default()
            }
        }
    }

    impl MockNet {
        async fn connect_pair(
            self: &Arc<Self>,
            self_ip: VirtualIp,
            peer: VirtualIp,
        ) -> MockControlLink {
            loop {
                {
                    let mut halves = self.halves.lock().expect("mock halves lock");
                    if let Some(half) = halves.remove(&(self_ip, peer)) {
                        return half;
                    }
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        halves.entry((peer, self_ip))
                    {
                        let (mine, theirs, my_state, their_state) = MockLink::pair(1160);
                        let their_control =
                            MockControlTransport::new(Arc::clone(self), peer, self_ip);
                        entry.insert(MockControlLink {
                            inner: theirs,
                            control: their_control,
                            _state: their_state,
                        });
                        let my_control = MockControlTransport::new(Arc::clone(self), self_ip, peer);
                        return MockControlLink {
                            inner: mine,
                            control: my_control,
                            _state: my_state,
                        };
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    struct MockControlLink {
        inner: MockLink,
        control: Arc<MockControlTransport>,
        /// Keeps the link-state watch sender alive for the link's lifetime.
        _state: crate::mock_link::MockControls,
    }

    #[async_trait]
    impl PacketLink for MockControlLink {
        fn max_packet_size(&self) -> usize {
            self.inner.max_packet_size()
        }
        fn try_send(&self, packet: bytes::Bytes) -> Result<(), crate::link::SendError> {
            self.inner.try_send(packet)
        }
        async fn recv(&mut self) -> Result<bytes::Bytes, crate::link::LinkError> {
            self.inner.recv().await
        }
        fn subscribe_state(&self) -> tokio::sync::watch::Receiver<crate::link::LinkState> {
            self.inner.subscribe_state()
        }
        fn stats(&self) -> LinkStats {
            self.inner.stats()
        }
        fn control(&self) -> Option<Arc<dyn ControlTransport>> {
            Some(Arc::clone(&self.control) as Arc<dyn ControlTransport>)
        }
        async fn shutdown(&self) {
            self.inner.shutdown().await;
        }
    }

    struct MockPairingBackend {
        net: Arc<MockNet>,
    }

    struct MockPairingFlow {
        net: Arc<MockNet>,
        self_ip: VirtualIp,
        peer: VirtualIp,
        confirmed: bool,
    }

    #[async_trait]
    impl PairingFlow for MockPairingFlow {
        fn submit_reply(&mut self, reply: &str) -> Result<Option<String>, NetError> {
            let envelope = decode_envelope(reply)
                .map_err(|error| NetError::Pairing(PairingError::InvalidText(error.to_string())))?;
            if envelope.ip != self.peer {
                return Err(PairingError::PeerMismatch {
                    expected: self.peer,
                    actual: envelope.ip,
                }
                .into());
            }
            Ok(Some("000000".to_string()))
        }

        fn comparison_code(&self) -> Option<&str> {
            Some("000000")
        }

        fn confirm(&mut self) -> Result<(), NetError> {
            self.confirmed = true;
            Ok(())
        }

        async fn connect(self: Box<Self>) -> Result<Box<dyn PacketLink>, NetError> {
            if !self.confirmed {
                return Err(NetError::Internal(
                    "mock flow was not confirmed".to_string(),
                ));
            }
            let link = self.net.connect_pair(self.self_ip, self.peer).await;
            Ok(Box::new(link))
        }
    }

    #[async_trait]
    impl PairingBackend for MockPairingBackend {
        async fn create(
            &self,
            peer: VirtualIp,
            self_ip: VirtualIp,
            roster: Vec<VirtualIp>,
            _origin: PairingOrigin,
        ) -> Result<(Box<dyn PairingFlow>, String), NetError> {
            let token = format!("mock-invite:{self_ip}:{peer}");
            let text = encode_invite_roster(&token, self_ip, &roster);
            Ok((
                Box::new(MockPairingFlow {
                    net: Arc::clone(&self.net),
                    self_ip,
                    peer,
                    confirmed: false,
                }),
                text,
            ))
        }

        async fn join(
            &self,
            invite: &str,
            peer: VirtualIp,
            self_ip: VirtualIp,
        ) -> Result<(Box<dyn PairingFlow>, String), NetError> {
            let envelope = decode_envelope(invite)
                .map_err(|error| NetError::Pairing(PairingError::InvalidText(error.to_string())))?;
            if envelope.ip != peer {
                return Err(PairingError::PeerMismatch {
                    expected: peer,
                    actual: envelope.ip,
                }
                .into());
            }
            if envelope
                .assigned_ip
                .is_some_and(|assigned| assigned != self_ip)
            {
                return Err(PairingError::InvalidText(
                    "mock invite assigns another address".to_string(),
                )
                .into());
            }
            let text = encode_pairing_text(&format!("mock-reply:{self_ip}:{peer}"), self_ip);
            Ok((
                Box::new(MockPairingFlow {
                    net: Arc::clone(&self.net),
                    self_ip,
                    peer,
                    confirmed: false,
                }),
                text,
            ))
        }
    }

    struct TestNode {
        handle: ActorHandle,
        io: MockIo,
        ip: VirtualIp,
    }

    fn test_config(self_ip: &str, peers: &[&str]) -> NetworkConfig {
        NetworkConfig {
            name: "introduction-sim".to_string(),
            virtual_ip: ip(self_ip),
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2ptest0".to_string(),
            peers: peers
                .iter()
                .map(|peer| PeerConfig {
                    virtual_ip: ip(peer),
                    label: None,
                })
                .collect(),
        }
    }

    fn spawn_node(net: &Arc<MockNet>, config: NetworkConfig) -> TestNode {
        spawn_node_with_hostname(net, config, None)
    }

    /// Simulated node with an explicit display hostname (ticket 039); two nodes
    /// in one test process share the real OS hostname, so tests inject names.
    fn spawn_node_with_hostname(
        net: &Arc<MockNet>,
        config: NetworkConfig,
        hostname: Option<&str>,
    ) -> TestNode {
        let self_ip = config.virtual_ip;
        let io = MockIo::new();
        let (events, _events_rx) = broadcast::channel(256);
        let plane = spawn_data_plane(
            &config,
            Box::new(io.clone()),
            Arc::new(io.clone()),
            events.clone(),
        );
        let backend = Arc::new(MockPairingBackend {
            net: Arc::clone(net),
        });
        let handle = ActorHandle::spawn_inner(
            config,
            plane,
            events,
            None,
            None,
            backend,
            hostname.map(str::to_string),
        );
        TestNode {
            handle,
            io,
            ip: self_ip,
        }
    }

    /// Spawn a simulated node with a member directory and own identity
    /// (tickets 15/18/43).
    fn spawn_identified_node(
        net: &Arc<MockNet>,
        config: NetworkConfig,
        directory: MemberDirectory,
        self_id: MemberId,
    ) -> TestNode {
        let self_ip = config.virtual_ip;
        let io = MockIo::new();
        let (events, _events_rx) = broadcast::channel(256);
        let plane = spawn_data_plane(
            &config,
            Box::new(io.clone()),
            Arc::new(io.clone()),
            events.clone(),
        );
        let backend = Arc::new(MockPairingBackend {
            net: Arc::clone(net),
        });
        let handle = ActorHandle::spawn_inner_with_emitter(
            config,
            plane,
            EventEmitter::sequenced(events, 256).0,
            None,
            None,
            backend,
            None,
            None,
            true,
            Some(directory),
            Some(self_id),
        );
        TestNode {
            handle,
            io,
            ip: self_ip,
        }
    }

    /// Spawn a simulated node whose actor persists peers to `path`.
    fn spawn_node_persistent(
        net: &Arc<MockNet>,
        config: NetworkConfig,
        path: &std::path::Path,
    ) -> TestNode {
        spawn_node_persistent_with_hostname(net, config, path, None)
    }

    /// Persistent simulated node with an explicit display hostname (ticket 039).
    fn spawn_node_persistent_with_hostname(
        net: &Arc<MockNet>,
        config: NetworkConfig,
        path: &std::path::Path,
        hostname: Option<&str>,
    ) -> TestNode {
        let self_ip = config.virtual_ip;
        let io = MockIo::new();
        let (events, _events_rx) = broadcast::channel(256);
        let plane = spawn_data_plane(
            &config,
            Box::new(io.clone()),
            Arc::new(io.clone()),
            events.clone(),
        );
        let backend = Arc::new(MockPairingBackend {
            net: Arc::clone(net),
        });
        let handle = ActorHandle::spawn_inner(
            config,
            plane,
            events,
            Some(path.to_path_buf()),
            None,
            backend,
            hostname.map(str::to_string),
        );
        TestNode {
            handle,
            io,
            ip: self_ip,
        }
    }

    fn extract_prompt(outcome: &CommandOutcome, want: &str) -> String {
        for event in &outcome.events {
            if let Event::PairingPrompt(prompt) = event {
                match (want, prompt) {
                    ("invite", PairingPrompt::Invite { text, .. }) => return text.clone(),
                    ("reply", PairingPrompt::Reply { text, .. }) => return text.clone(),
                    ("code", PairingPrompt::ComparisonCode { code, .. }) => return code.clone(),
                    _ => {}
                }
            }
        }
        panic!("no {want} prompt in {outcome:?}");
    }

    async fn wait_until<F>(what: &str, mut condition: F)
    where
        F: FnMut() -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>,
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if condition().await {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn status_of_handle(handle: &ActorHandle) -> StatusSnapshot {
        handle
            .execute(Command::QueryStatus)
            .await
            .status
            .expect("status snapshot")
    }

    async fn status_of(node: &TestNode) -> StatusSnapshot {
        status_of_handle(&node.handle).await
    }

    async fn wait_connected(node: &TestNode, peer: VirtualIp) {
        let what = format!("{} -> {peer} connected", node.ip);
        let handle = node.handle.clone();
        wait_until(&what, move || {
            let handle = handle.clone();
            Box::pin(async move {
                status_of_handle(&handle)
                    .await
                    .peers
                    .iter()
                    .any(|entry| entry.peer == peer && entry.state == SessionState::Connected)
            })
        })
        .await;
    }

    async fn manual_pair(a: &TestNode, b: &TestNode) -> (String, String) {
        let invite = extract_prompt(
            &a.handle
                .execute(Command::Pair {
                    peer: b.ip,
                    action: PairAction::CreateInvite,
                })
                .await,
            "invite",
        );
        let reply = extract_prompt(
            &b.handle
                .execute(Command::Pair {
                    peer: a.ip,
                    action: PairAction::JoinInvite {
                        invite: invite.clone(),
                    },
                })
                .await,
            "reply",
        );
        a.handle
            .execute(Command::Pair {
                peer: b.ip,
                action: PairAction::SubmitReply {
                    reply: reply.clone(),
                },
            })
            .await;
        let (first, second) = tokio::join!(
            a.handle.execute(Command::Pair {
                peer: b.ip,
                action: PairAction::Confirm { accept: true },
            }),
            b.handle.execute(Command::Pair {
                peer: a.ip,
                action: PairAction::Confirm { accept: true },
            }),
        );
        assert!(first.error.is_none(), "creator confirm: {:?}", first.error);
        assert!(second.error.is_none(), "joiner confirm: {:?}", second.error);
        wait_connected(a, b.ip).await;
        wait_connected(b, a.ip).await;
        (invite, reply)
    }

    // ---- Explicit local peer names (ticket 041) ---------------------------

    async fn run_bare(actor: &mut Actor, command: Command) -> CommandOutcome {
        let (reply, outcome) = oneshot::channel();
        actor.handle_command(command, reply).await;
        outcome.await.expect("actor replies to a bare command")
    }

    fn stored_label(path: &std::path::Path, peer: VirtualIp) -> Option<String> {
        crate::config::load_config(path)
            .expect("config loads")
            .peers
            .iter()
            .find(|configured| configured.virtual_ip == peer)
            .and_then(|configured| configured.label.clone())
    }

    #[tokio::test]
    async fn rename_persists_and_appears_in_status_without_touching_the_address() {
        let dir = unique_dir("rename-persist");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &["10.77.0.2"]);
        seed_config_file(&path, &config);
        let (mut actor, _events) = bare_actor_with_path(config, &path);

        let outcome = run_bare(
            &mut actor,
            Command::RenamePeer {
                peer: ip("10.77.0.2"),
                label: Some("  老王  ".to_string()),
            },
        )
        .await;

        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(
            stored_label(&path, ip("10.77.0.2")).as_deref(),
            Some("老王"),
            "the trimmed name is written to config.toml"
        );
        let status = actor.status();
        assert_eq!(
            peer_name(&status, ip("10.77.0.2")).as_deref(),
            Some("老王"),
            "the live snapshot reflects the rename immediately"
        );
        assert_eq!(status.peers[0].peer, ip("10.77.0.2"));
        assert_eq!(actor.config.peers.len(), 1);
        assert!(
            !actor.roster_names().contains_key(&ip("10.77.0.2")),
            "a local rename must never be advertised to the peer"
        );
    }

    #[tokio::test]
    async fn invalid_and_ip_shaped_names_are_rejected_without_persisting() {
        let dir = unique_dir("rename-invalid");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &["10.77.0.2"]);
        seed_config_file(&path, &config);
        let (mut actor, _events) = bare_actor_with_path(config, &path);

        for raw in ["", "   ", "bad\nname", "bad\0name"] {
            let outcome = run_bare(
                &mut actor,
                Command::RenamePeer {
                    peer: ip("10.77.0.2"),
                    label: Some(raw.to_string()),
                },
            )
            .await;
            assert!(
                matches!(
                    outcome.error,
                    Some(NetError::Config(ConfigError::InvalidPeerName(_)))
                ),
                "invalid name {raw:?} must be rejected: {:?}",
                outcome.error
            );
        }
        for raw in ["10.77.0.9", "192.168.0.1", "10.77.0.999"] {
            let outcome = run_bare(
                &mut actor,
                Command::RenamePeer {
                    peer: ip("10.77.0.2"),
                    label: Some(raw.to_string()),
                },
            )
            .await;
            assert!(
                matches!(
                    outcome.error,
                    Some(NetError::Config(ConfigError::InvalidPeerName(_)))
                ),
                "IP-shaped name {raw:?} must be rejected: {:?}",
                outcome.error
            );
        }
        assert_eq!(actor.config.peers[0].label, None);
        assert_eq!(stored_label(&path, ip("10.77.0.2")), None);
    }

    #[tokio::test]
    async fn an_overlong_name_is_truncated_like_a_learned_hostname() {
        let dir = unique_dir("rename-long");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &["10.77.0.2"]);
        seed_config_file(&path, &config);
        let (mut actor, _events) = bare_actor_with_path(config, &path);
        let long = "x".repeat(crate::sys::MAX_DISPLAY_NAME_CHARS + 20);

        let outcome = run_bare(
            &mut actor,
            Command::RenamePeer {
                peer: ip("10.77.0.2"),
                label: Some(long),
            },
        )
        .await;

        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        let expected = "x".repeat(crate::sys::MAX_DISPLAY_NAME_CHARS);
        assert_eq!(
            actor.config.peers[0].label.as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(stored_label(&path, ip("10.77.0.2")), Some(expected));
    }

    #[tokio::test]
    async fn rename_rejects_unconfigured_peers() {
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let outcome = run_bare(
            &mut actor,
            Command::RenamePeer {
                peer: ip("10.77.0.9"),
                label: Some("nobody".to_string()),
            },
        )
        .await;
        assert!(
            matches!(
                outcome.error,
                Some(NetError::Config(ConfigError::NotConfiguredPeer(_)))
            ),
            "{:?}",
            outcome.error
        );
        assert_eq!(actor.config.peers[0].label, None);
    }

    #[tokio::test]
    async fn a_failed_write_reports_an_error_and_keeps_the_old_name() {
        let dir = unique_dir("rename-write-fail");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &["10.77.0.2"]);
        seed_config_file(&path, &config);
        let (mut actor, _events) = bare_actor_with_path(config, &path);

        crate::config_store::inject_readback_failure();
        let outcome = run_bare(
            &mut actor,
            Command::RenamePeer {
                peer: ip("10.77.0.2"),
                label: Some("老王".to_string()),
            },
        )
        .await;

        assert!(outcome.error.is_some(), "a failed write must be visible");
        assert_eq!(
            actor.config.peers[0].label, None,
            "memory must not change when persistence fails"
        );
        assert_eq!(
            peer_name(&actor.status(), ip("10.77.0.2")),
            None,
            "the snapshot keeps the old (empty) name"
        );
    }

    #[tokio::test]
    async fn clear_removes_the_label_and_lets_a_later_roster_refill_it() {
        let dir = unique_dir("rename-clear");
        let path = dir.join("config.toml");
        let mut config = test_config("10.77.0.1", &["10.77.0.2"]);
        config.peers[0].label = Some("老王".to_string());
        seed_config_file(&path, &config);
        let (mut actor, _events) = bare_actor_with_path(config, &path);

        let outcome = run_bare(
            &mut actor,
            Command::RenamePeer {
                peer: ip("10.77.0.2"),
                label: None,
            },
        )
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(actor.config.peers[0].label, None);
        assert_eq!(stored_label(&path, ip("10.77.0.2")), None);

        let mut names = BTreeMap::new();
        names.insert(ip("10.77.0.2"), "beta-host".to_string());
        actor
            .handle_roster(
                ip("10.77.0.2"),
                vec![ip("10.77.0.1"), ip("10.77.0.2")],
                names,
                Vec::new(),
                MembershipPolicy::default(),
            )
            .await;
        assert_eq!(
            actor.config.peers[0].label.as_deref(),
            Some("beta-host"),
            "after --clear, a learned hostname may fill the empty label again"
        );
    }

    // ---- Peer display hostnames (ticket 039) ------------------------------

    fn peer_name(snapshot: &StatusSnapshot, peer: VirtualIp) -> Option<String> {
        snapshot
            .peers
            .iter()
            .find(|entry| entry.peer == peer)
            .and_then(|entry| entry.display_name.clone())
    }

    async fn wait_for_peer_label(path: &std::path::Path, peer: VirtualIp, label: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(config) = crate::config::load_config(path) {
                if config
                    .peers
                    .iter()
                    .any(|entry| entry.virtual_ip == peer && entry.label.as_deref() == Some(label))
                {
                    return;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "config at {} never labeled {peer} as {label}",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn hostnames_are_exchanged_persisted_and_displayed() {
        let net = Arc::new(MockNet::default());
        let dir = unique_dir("hostname-exchange");
        let a_path = dir.join("a.toml");
        let b_path = dir.join("b.toml");
        let a_config = test_config("10.77.0.1", &["10.77.0.2"]);
        let b_config = test_config("10.77.0.2", &["10.77.0.1"]);
        seed_config_file(&a_path, &a_config);
        seed_config_file(&b_path, &b_config);
        let a = spawn_node_persistent_with_hostname(&net, a_config, &a_path, Some("alpha-host"));
        let b = spawn_node_persistent_with_hostname(&net, b_config, &b_path, Some("beta-host"));

        manual_pair(&a, &b).await;

        wait_for_peer_label(&a_path, b.ip, "beta-host").await;
        wait_for_peer_label(&b_path, a.ip, "alpha-host").await;
        wait_until("A displays B's hostname", || {
            let handle = a.handle.clone();
            let peer = b.ip;
            Box::pin(async move {
                peer_name(&status_of_handle(&handle).await, peer).as_deref() == Some("beta-host")
            })
        })
        .await;
        wait_until("B displays A's hostname", || {
            let handle = b.handle.clone();
            let peer = a.ip;
            Box::pin(async move {
                peer_name(&status_of_handle(&handle).await, peer).as_deref() == Some("alpha-host")
            })
        })
        .await;

        a.handle.shutdown().await;
        b.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_user_label_is_never_overwritten_by_a_learned_hostname() {
        let mut config = test_config("10.77.0.1", &["10.77.0.2"]);
        config.peers[0].label = Some("user-picked".to_string());
        let (mut actor, _events) = bare_actor(config);

        let mut names = BTreeMap::new();
        names.insert(ip("10.77.0.2"), "beta-host".to_string());
        actor
            .handle_roster(
                ip("10.77.0.2"),
                vec![ip("10.77.0.1"), ip("10.77.0.2")],
                names,
                Vec::new(),
                MembershipPolicy::default(),
            )
            .await;
        assert_eq!(
            actor.config.peers[0].label.as_deref(),
            Some("user-picked"),
            "the user-written label wins over the exchanged hostname"
        );
        assert_eq!(
            peer_name(&actor.status(), ip("10.77.0.2")).as_deref(),
            Some("user-picked")
        );
    }

    #[tokio::test]
    async fn invalid_learned_names_are_ignored_and_oversized_ones_are_capped() {
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        let roster = vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.3")];

        for raw in ["bad\nname", "   ", "\0evil"] {
            let mut names = BTreeMap::new();
            names.insert(ip("10.77.0.2"), raw.to_string());
            actor
                .handle_roster(
                    ip("10.77.0.2"),
                    roster.clone(),
                    names,
                    Vec::new(),
                    MembershipPolicy::default(),
                )
                .await;
            assert!(
                actor
                    .config
                    .peers
                    .iter()
                    .find(|peer| peer.virtual_ip == ip("10.77.0.2"))
                    .expect("peer .2")
                    .label
                    .is_none(),
                "invalid name {raw:?} must be ignored"
            );
        }

        let long = "x".repeat(crate::sys::MAX_DISPLAY_NAME_CHARS + 30);
        let mut names = BTreeMap::new();
        names.insert(ip("10.77.0.3"), long);
        actor
            .handle_roster(
                ip("10.77.0.2"),
                roster,
                names,
                Vec::new(),
                MembershipPolicy::default(),
            )
            .await;
        assert_eq!(
            actor
                .config
                .peers
                .iter()
                .find(|peer| peer.virtual_ip == ip("10.77.0.3"))
                .expect("peer .3")
                .label,
            Some("x".repeat(crate::sys::MAX_DISPLAY_NAME_CHARS)),
            "an oversized name is truncated, not echoed raw"
        );
    }

    #[tokio::test]
    async fn duplicate_display_names_are_allowed_and_never_re_advertised() {
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        let mut names = BTreeMap::new();
        names.insert(ip("10.77.0.2"), "same-host".to_string());
        names.insert(ip("10.77.0.3"), "same-host".to_string());
        actor
            .handle_roster(
                ip("10.77.0.2"),
                vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.3")],
                names,
                Vec::new(),
                MembershipPolicy::default(),
            )
            .await;

        let status = actor.status();
        assert_eq!(
            peer_name(&status, ip("10.77.0.2")).as_deref(),
            Some("same-host")
        );
        assert_eq!(
            peer_name(&status, ip("10.77.0.3")).as_deref(),
            Some("same-host"),
            "duplicate display names are fine; they are not identities"
        );
        assert_eq!(
            actor.roster_names(),
            BTreeMap::new(),
            "ticket 041: local aliases are never re-advertised to other members"
        );
    }

    // ---- Member directory sync (ticket 18) ---------------------------------

    fn directory_entry(byte: u8, address: &str) -> PublicMember {
        PublicMember {
            id: MemberId::from_remote_certificate_sha256([byte; 32])
                .expect("non-zero fingerprint")
                .hex(),
            address: ip(address),
            inviter: None,
        }
    }

    fn network_id() -> String {
        "ab".repeat(16)
    }

    fn member_directory(dir: &std::path::Path) -> MemberDirectory {
        MemberDirectory::new(dir, &network_id()).expect("build member directory")
    }

    #[tokio::test]
    async fn a_received_directory_merges_members_by_stable_identity() {
        let dir = unique_dir("dir-sync-merge");
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        actor.member_directory = Some(member_directory(&dir));

        actor
            .handle_roster(
                ip("10.77.0.2"),
                vec![ip("10.77.0.1"), ip("10.77.0.2")],
                BTreeMap::new(),
                vec![
                    directory_entry(0x01, "10.77.0.2"),
                    directory_entry(0x02, "10.77.0.3"),
                ],
                MembershipPolicy::default(),
            )
            .await;

        let members = MemberStore::new(&dir).list(&network_id()).expect("list");
        assert_eq!(members.len(), 2);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_directory_change_is_rebroadcast_but_an_unchanged_one_is_not() {
        let dir = unique_dir("dir-sync-propagation");
        let self_ip = ip("10.77.0.1");
        let peer = ip("10.77.0.2");
        let other = ip("10.77.0.3");
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        actor.member_directory = Some(member_directory(&dir));

        let net = Arc::new(MockNet::default());
        // The other peer's receive side for frames this node sends to it.
        let other_side = MockControlTransport::new(Arc::clone(&net), other, self_ip);
        let mut other_incoming = other_side.take_incoming().expect("other receiver");
        actor.controls.insert(
            other,
            MockControlTransport::new(Arc::clone(&net), self_ip, other),
        );

        let members = vec![ip("10.77.0.1"), peer];
        let first = vec![directory_entry(0x01, "10.77.0.2")];
        actor
            .handle_roster(
                peer,
                members.clone(),
                BTreeMap::new(),
                first.clone(),
                MembershipPolicy::default(),
            )
            .await;
        let propagated = other_incoming
            .try_recv()
            .expect("changed directory rebroadcast");
        assert_eq!(propagated.kind(), "roster");

        // The same snapshot arriving again changes nothing: no rebroadcast, so
        // the change cannot loop between peers.
        actor
            .handle_roster(
                peer,
                members,
                BTreeMap::new(),
                first,
                MembershipPolicy::default(),
            )
            .await;
        assert!(
            other_incoming.try_recv().is_err(),
            "an unchanged directory must not be rebroadcast"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_received_removal_drops_the_member_and_is_rebroadcast() {
        let dir = unique_dir("dir-sync-removal");
        let self_ip = ip("10.77.0.1");
        let peer = ip("10.77.0.2");
        let other = ip("10.77.0.3");
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        actor.member_directory = Some(member_directory(&dir));

        // Seed the directory with two members; the peer at .2 is the creator
        // (a removal may only be applied from the known creator).
        let creator_id = directory_entry(0x01, "10.77.0.2").id;
        actor
            .handle_roster(
                peer,
                vec![self_ip, peer],
                BTreeMap::new(),
                vec![
                    directory_entry(0x01, "10.77.0.2"),
                    directory_entry(0x02, "10.77.0.3"),
                ],
                MembershipPolicy {
                    creator: Some(creator_id.clone()),
                    invite_open: true,
                    removals: vec![],
                },
            )
            .await;
        assert_eq!(MemberStore::new(&dir).list(&network_id()).unwrap().len(), 2);

        // A connected peer's snapshot carries a removal record: the member is
        // dropped and the change is rebroadcast to the other online peer.
        let net = Arc::new(MockNet::default());
        let other_side = MockControlTransport::new(Arc::clone(&net), other, self_ip);
        let mut other_incoming = other_side.take_incoming().expect("other receiver");
        actor.controls.insert(
            other,
            MockControlTransport::new(Arc::clone(&net), self_ip, other),
        );

        let removed = MemberId::from_remote_certificate_sha256([0x02; 32])
            .expect("non-zero fingerprint")
            .hex();
        actor
            .handle_roster(
                peer,
                vec![self_ip, peer, other],
                BTreeMap::new(),
                vec![directory_entry(0x01, "10.77.0.2")],
                MembershipPolicy {
                    creator: Some(creator_id.clone()),
                    invite_open: true,
                    removals: vec![RemovalRecord {
                        id: removed.clone(),
                        kind: RemovalKind::Removed,
                    }],
                },
            )
            .await;

        let members = MemberStore::new(&dir).list(&network_id()).unwrap();
        assert!(
            members.iter().all(|member| member.id() != removed),
            "the removed member must be dropped from the directory"
        );
        let propagated = other_incoming
            .try_recv()
            .expect("a removal change is rebroadcast to online peers");
        assert_eq!(propagated.kind(), "roster");

        // A stale snapshot carrying the removed identity later is refused.
        actor
            .handle_roster(
                peer,
                vec![self_ip, peer, other],
                BTreeMap::new(),
                vec![directory_entry(0x02, "10.77.0.3")],
                MembershipPolicy::default(),
            )
            .await;
        assert!(
            MemberStore::new(&dir)
                .list(&network_id())
                .unwrap()
                .iter()
                .all(|member| member.id() != removed),
            "the removed identity must not be restored by a stale snapshot"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_conflicting_directory_entry_does_not_overwrite_the_existing_member() {
        let dir = unique_dir("dir-sync-conflict");
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        actor.member_directory = Some(member_directory(&dir));

        // Seed the store: device A already holds .2.
        actor
            .handle_roster(
                ip("10.77.0.2"),
                vec![ip("10.77.0.1"), ip("10.77.0.2")],
                BTreeMap::new(),
                vec![directory_entry(0x01, "10.77.0.2")],
                MembershipPolicy::default(),
            )
            .await;

        // Device B (a different fingerprint) now claims .2 in a fresh snapshot:
        // it must be refused, not replace device A.
        actor
            .handle_roster(
                ip("10.77.0.2"),
                vec![ip("10.77.0.1"), ip("10.77.0.2")],
                BTreeMap::new(),
                vec![directory_entry(0x02, "10.77.0.2")],
                MembershipPolicy::default(),
            )
            .await;

        let members = MemberStore::new(&dir).list(&network_id()).expect("list");
        assert_eq!(members.len(), 1, "the conflicting claim is refused");
        assert_eq!(
            members[0].id(),
            MemberId::from_remote_certificate_sha256([0x01; 32])
                .expect("fingerprint")
                .hex()
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn the_roster_broadcast_is_filtered_per_peer_so_members_are_not_auto_visible() {
        let dir = unique_dir("dir-sync-sharing");
        let network = network_id();
        let self_ip = ip("10.77.0.1");
        let c_ip = ip("10.77.0.2");
        let d_ip = ip("10.77.0.3");
        let self_id = MemberId::from_remote_certificate_sha256([0x01; 32]).expect("fingerprint");
        let c_id = MemberId::from_remote_certificate_sha256([0x02; 32]).expect("fingerprint");
        let d_id = MemberId::from_remote_certificate_sha256([0x03; 32]).expect("fingerprint");

        // A invites C and D: the directory records the invite chain.
        let store = MemberStore::new(&dir);
        store
            .register(&network, self_id, self_ip, None, None)
            .unwrap();
        store
            .register(&network, c_id, c_ip, None, Some(self_id))
            .unwrap();
        store
            .register(&network, d_id, d_ip, None, Some(self_id))
            .unwrap();

        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        actor.member_directory = Some(member_directory(&dir));

        let net = Arc::new(MockNet::default());
        let c_side = MockControlTransport::new(Arc::clone(&net), c_ip, self_ip);
        let mut c_incoming = c_side.take_incoming().expect("C receiver");
        actor.controls.insert(
            c_ip,
            MockControlTransport::new(Arc::clone(&net), self_ip, c_ip),
        );
        let d_side = MockControlTransport::new(Arc::clone(&net), d_ip, self_ip);
        let mut d_incoming = d_side.take_incoming().expect("D receiver");
        actor.controls.insert(
            d_ip,
            MockControlTransport::new(Arc::clone(&net), self_ip, d_ip),
        );

        actor.broadcast_roster().await;

        let to_c = c_incoming.try_recv().expect("roster to C");
        let to_d = d_incoming.try_recv().expect("roster to D");
        let directory = |message: ControlMessage| match message.body {
            ControlBody::Roster { directory, .. } => directory,
            other => panic!("expected a roster, got {other:?}"),
        };

        // Before any share, neither C nor D sees the other: A invited both, but
        // the broadcast is per-recipient, so each only gets its own entry plus
        // A's own entry.
        let to_c_ids: Vec<String> = directory(to_c).into_iter().map(|m| m.id).collect();
        let to_d_ids: Vec<String> = directory(to_d).into_iter().map(|m| m.id).collect();
        assert!(to_c_ids.contains(&self_id.hex()));
        assert!(to_c_ids.contains(&c_id.hex()));
        assert!(
            !to_c_ids.contains(&d_id.hex()),
            "D must not be broadcast to C before A shares it"
        );
        assert!(to_d_ids.contains(&self_id.hex()));
        assert!(to_d_ids.contains(&d_id.hex()));
        assert!(
            !to_d_ids.contains(&c_id.hex()),
            "C must not be broadcast to D before A shares it"
        );

        // A shares D with C: only C's next roster gains D; D's does not change.
        actor
            .member_directory
            .as_ref()
            .expect("directory")
            .share(self_id, d_id, c_id)
            .expect("A may share D with C");
        actor.broadcast_roster().await;

        let to_c_again = c_incoming.try_recv().expect("second roster to C");
        let to_d_again = d_incoming.try_recv().expect("second roster to D");
        let to_c_again_ids: Vec<String> = directory(to_c_again).into_iter().map(|m| m.id).collect();
        let to_d_again_ids: Vec<String> = directory(to_d_again).into_iter().map(|m| m.id).collect();
        assert!(
            to_c_again_ids.contains(&d_id.hex()),
            "D is broadcast to C only after the explicit share"
        );
        assert!(
            !to_d_again_ids.contains(&c_id.hex()),
            "the share does not leak C to D"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn old_status_json_without_display_name_or_remote_left_still_deserializes() {
        let (actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let value = serde_json::to_value(actor.status()).expect("serialize status");
        assert!(
            value["peers"][0].get("display_name").is_none(),
            "an unknown name is omitted from JSON"
        );
        assert!(
            value["peers"][0].get("remote_left").is_none(),
            "an absent leave marker is omitted from JSON"
        );
        // Simulate a snapshot written before ticket 040 added `remote_left`.
        let mut legacy = value;
        legacy["peers"][0]
            .as_object_mut()
            .expect("peer object")
            .remove("remote_left");
        let decoded: StatusSnapshot =
            serde_json::from_value(legacy).expect("old snapshot without the fields decodes");
        assert_eq!(decoded.peers[0].display_name, None);
        assert_eq!(decoded.peers[0].remote_left, None);
    }

    #[test]
    fn status_last_failure_is_optional_and_old_json_still_decodes() {
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let peer = ip("10.77.0.2");

        // Absent by default, so snapshots stay byte-for-byte stable.
        let value = serde_json::to_value(actor.status()).expect("serialize status");
        assert!(
            value["peers"][0].get("last_failure").is_none(),
            "no failure means no field"
        );
        let decoded: StatusSnapshot =
            serde_json::from_value(value).expect("a snapshot without the field decodes");
        assert_eq!(decoded.peers[0].last_failure, None);

        actor.peer_failures.insert(
            peer,
            NetError::Transport(TransportError::ReconnectExhausted),
        );
        let value = serde_json::to_value(actor.status()).expect("serialize status");
        assert_eq!(
            value["peers"][0]["last_failure"],
            serde_json::json!({"transport": "reconnect_exhausted"}),
            "the terminal reason is serialized for the CLI"
        );
        let decoded: StatusSnapshot =
            serde_json::from_value(value).expect("the new field round-trips");
        assert_eq!(
            decoded.peers[0].last_failure,
            Some(NetError::Transport(TransportError::ReconnectExhausted))
        );
    }

    #[tokio::test]
    async fn observe_engine_event_records_and_clears_terminal_failure() {
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let peer = ip("10.77.0.2");
        let error = NetError::Transport(TransportError::ReconnectExhausted);
        actor.sessions.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Reconnecting,
                ..PeerRecord::idle()
            },
        );

        actor.observe_engine_event(Event::PeerState {
            peer,
            state: SessionState::Failed,
        });
        actor.observe_engine_event(Event::PeerFailure {
            peer,
            error: error.clone(),
        });
        assert_eq!(actor.peer_failures.get(&peer), Some(&error));

        // A new connected generation on the same engine session clears it.
        // (The engine only produces this while recovering from `Reconnecting`,
        // not after the terminal `Failed`.)
        if let Some(record) = actor.sessions.get_mut(peer) {
            record.state = SessionState::Reconnecting;
        }
        actor.observe_engine_event(Event::PeerState {
            peer,
            state: SessionState::Connected,
        });
        assert_eq!(actor.peer_failures.get(&peer), None);

        // A new pairing clears it.
        actor.peer_failures.insert(peer, error.clone());
        actor.sessions.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Failed,
                ..PeerRecord::idle()
            },
        );
        let started = actor.start_pairing(PairingStart {
            peer,
            kind: PromptKind::Invite,
            invite: None,
            roster: Vec::new(),
            commit: None,
            origin: PairingOrigin::Manual,
            introduced_by: None,
            reply: None,
            success_prefix: Vec::new(),
        });
        assert!(started, "a failed peer is re-invitable");
        assert_eq!(actor.peer_failures.get(&peer), None);

        // A local disconnect clears it.
        actor.peer_failures.insert(peer, error);
        actor.sessions.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Failed,
                ..PeerRecord::idle()
            },
        );
        actor.close_peer(peer);
        assert_eq!(actor.peer_failures.get(&peer), None);
    }

    #[test]
    fn reconnect_exhausted_peer_is_still_a_bare_invite_candidate() {
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let peer = ip("10.77.0.2");
        actor.sessions.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Failed,
                ..PeerRecord::idle()
            },
        );
        actor.peer_failures.insert(
            peer,
            NetError::Transport(TransportError::ReconnectExhausted),
        );

        let candidates = actor.invite_candidates().expect("candidates");
        assert!(
            candidates.iter().any(|candidate| candidate.peer == peer),
            "a failed peer must be offered for manual re-pairing: {candidates:?}"
        );
    }

    #[test]
    fn old_status_json_with_the_lumped_drop_counter_still_deserializes() {
        let (actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let mut legacy = serde_json::to_value(actor.status()).expect("serialize status");
        let object = legacy.as_object_mut().expect("snapshot object");
        object.remove("drop_unknown_address");
        object.remove("drop_peer_offline");
        object.insert(
            "drop_unknown_destination".to_string(),
            serde_json::json!(17),
        );
        legacy["peers"][0]["stats"]
            .as_object_mut()
            .expect("stats object")
            .insert("drop_unknown_destination".to_string(), serde_json::json!(3));

        let decoded: StatusSnapshot =
            serde_json::from_value(legacy).expect("pre-ticket-046 snapshot decodes");
        assert_eq!(
            decoded.drop_unknown_address, 0,
            "a missing split counter defaults to zero"
        );
        assert_eq!(
            decoded.drop_peer_offline, 0,
            "a missing split counter defaults to zero"
        );
    }

    fn ipv4_packet(source: VirtualIp, destination: VirtualIp, payload_len: usize) -> bytes::Bytes {
        let total = 20 + payload_len;
        let mut packet = vec![0u8; total];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        packet[8] = 64;
        packet[9] = 17;
        packet[12..16].copy_from_slice(&source.get().octets());
        packet[16..20].copy_from_slice(&destination.get().octets());
        packet.into()
    }

    #[tokio::test]
    async fn three_nodes_introduce_the_missing_edge_without_relaying_data() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        let b = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1", "10.77.0.3"]));
        let c = spawn_node(&net, test_config("10.77.0.3", &["10.77.0.1", "10.77.0.2"]));

        // Start A-B manually but delay its confirmation while A-C completes,
        // so C is already reachable through A when B evaluates introductions.
        let invite_ab = extract_prompt(
            &a.handle
                .execute(Command::Pair {
                    peer: b.ip,
                    action: PairAction::CreateInvite,
                })
                .await,
            "invite",
        );
        let reply_ab = extract_prompt(
            &b.handle
                .execute(Command::Pair {
                    peer: a.ip,
                    action: PairAction::JoinInvite {
                        invite: invite_ab.clone(),
                    },
                })
                .await,
            "reply",
        );
        a.handle
            .execute(Command::Pair {
                peer: b.ip,
                action: PairAction::SubmitReply { reply: reply_ab },
            })
            .await;

        manual_pair(&a, &c).await;

        let (first, second) = tokio::join!(
            a.handle.execute(Command::Pair {
                peer: b.ip,
                action: PairAction::Confirm { accept: true },
            }),
            b.handle.execute(Command::Pair {
                peer: a.ip,
                action: PairAction::Confirm { accept: true },
            }),
        );
        assert!(first.error.is_none(), "A confirm B: {:?}", first.error);
        assert!(second.error.is_none(), "B confirm A: {:?}", second.error);
        wait_connected(&a, b.ip).await;
        wait_connected(&b, a.ip).await;

        // B (smaller address) introduces C through A automatically.
        wait_connected(&b, c.ip).await;
        wait_connected(&c, b.ip).await;

        let b_status = status_of(&b).await;
        let c_peer = b_status
            .peers
            .iter()
            .find(|peer| peer.peer == c.ip)
            .expect("B lists C");
        assert_eq!(c_peer.origin, PairingOrigin::Introduced);
        assert_eq!(c_peer.introduced_by, Some(a.ip));
        assert!(c_peer.control_available);
        assert_eq!(b_status.introduction.succeeded, 1);
        assert_eq!(
            b_status.introduction.forwarded, 0,
            "B is an endpoint, not an introducer"
        );

        let c_status = status_of(&c).await;
        let b_peer = c_status
            .peers
            .iter()
            .find(|peer| peer.peer == b.ip)
            .expect("C lists B");
        assert_eq!(b_peer.origin, PairingOrigin::Introduced);
        assert_eq!(b_peer.introduced_by, Some(a.ip));
        assert_eq!(
            c_status.introduction.forwarded, 0,
            "C must not re-spread forwarded signalling"
        );

        let a_status = status_of(&a).await;
        assert!(a_status.introduction.forwarded >= 3, "{a_status:?}");
        // Control frames are not data-plane packets: the introducer's data
        // plane counters stay at zero while it forwards signalling.
        for peer in &a_status.peers {
            assert_eq!(peer.stats.sent_packets, 0, "A must not relay data");
            assert_eq!(peer.stats.received_packets, 0, "A must not relay data");
        }

        // B -> C traffic goes over the new direct link; C's mock TUN receives
        // it and A never sees a packet.
        let packet = ipv4_packet(b.ip, c.ip, 16);
        b.io.inject(packet.clone());
        wait_until("C receives B's packet", || {
            let c_io = c.io.clone();
            let expected = packet.clone();
            Box::pin(async move { c_io.written().iter().any(|written| written == &expected) })
        })
        .await;
        let a_after = status_of(&a).await;
        for peer in &a_after.peers {
            assert_eq!(peer.stats.received_packets, 0, "A saw relayed data");
        }

        // Disconnecting A must not break the B-C direct link.
        a.handle.execute(Command::DisconnectAll).await;
        let packet = ipv4_packet(b.ip, c.ip, 20);
        b.io.inject(packet.clone());
        wait_until("C receives B's packet after A left", || {
            let c_io = c.io.clone();
            let expected = packet.clone();
            Box::pin(async move { c_io.written().iter().any(|written| written == &expected) })
        })
        .await;
        assert_eq!(
            status_of(&b)
                .await
                .peers
                .iter()
                .find(|peer| peer.peer == c.ip)
                .map(|peer| peer.state),
            Some(SessionState::Connected)
        );

        for node in [&a, &b, &c] {
            node.handle.shutdown().await;
        }
    }

    // ---- Connection intent (ticket 23) -----------------------------------

    #[tokio::test]
    async fn disconnected_intent_stops_data_but_keeps_control() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.2"]));
        let b = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1"]));
        manual_pair(&a, &b).await;
        let before = status_of(&a).await;
        let before_peer = before.peers.iter().find(|p| p.peer == b.ip).unwrap();
        assert!(before_peer.control_available);
        assert!(before_peer.generation.is_some(), "a data link exists");

        let outcome = a
            .handle
            .execute(Command::SetConnectionIntent {
                peer: b.ip,
                intent: ConnectionIntent::Disconnected,
            })
            .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);

        let after = status_of(&a).await;
        let peer = after.peers.iter().find(|p| p.peer == b.ip).unwrap();
        assert_eq!(peer.intent, Some(ConnectionIntent::Disconnected));
        assert!(peer.control_available, "断开 keeps the control channel");
        assert!(peer.generation.is_none(), "断开 stops the data link");

        a.handle.shutdown().await;
        b.handle.shutdown().await;
    }

    #[tokio::test]
    async fn detached_intent_stops_data_and_direct_control() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.2"]));
        let b = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1"]));
        manual_pair(&a, &b).await;

        let outcome = a
            .handle
            .execute(Command::SetConnectionIntent {
                peer: b.ip,
                intent: ConnectionIntent::Detached,
            })
            .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);

        let after = status_of(&a).await;
        let peer = after.peers.iter().find(|p| p.peer == b.ip).unwrap();
        assert_eq!(peer.intent, Some(ConnectionIntent::Detached));
        assert!(!peer.control_available, "彻底断开 closes direct control");
        assert!(peer.generation.is_none(), "彻底断开 stops the data link");

        a.handle.shutdown().await;
        b.handle.shutdown().await;
    }

    #[tokio::test]
    async fn cleared_intent_restores_the_status_and_a_ban_requires_clear() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.2"]));
        let b = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1"]));
        manual_pair(&a, &b).await;

        let ban = a
            .handle
            .execute(Command::SetConnectionIntent {
                peer: b.ip,
                intent: ConnectionIntent::Banned,
            })
            .await;
        assert!(ban.error.is_none(), "{:?}", ban.error);
        let banned = status_of(&a).await;
        let peer = banned.peers.iter().find(|p| p.peer == b.ip).unwrap();
        assert_eq!(peer.intent, Some(ConnectionIntent::Banned));
        assert!(!peer.control_available);

        let clear = a
            .handle
            .execute(Command::ClearConnectionIntent { peer: b.ip })
            .await;
        assert!(clear.error.is_none(), "{:?}", clear.error);
        let cleared = status_of(&a).await;
        let peer = cleared.peers.iter().find(|p| p.peer == b.ip).unwrap();
        assert_eq!(peer.intent, None, "clearing lifts the ban");

        a.handle.shutdown().await;
        b.handle.shutdown().await;
    }

    #[tokio::test]
    async fn banned_target_is_skipped_by_evaluate_introductions() {
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        let introducer = ip("10.77.0.2");
        let target = ip("10.77.0.3");
        // A has an authenticated control channel to .2 and a roster for .3
        // naming .2 as the relay, so an introduction is otherwise possible.
        let control = MockControlTransport::new(
            Arc::new(MockNet::default()),
            actor.config.virtual_ip,
            introducer,
        );
        actor.controls.insert(introducer, control);
        actor.rosters.insert(target, vec![introducer]);

        let banned = run_bare(
            &mut actor,
            Command::SetConnectionIntent {
                peer: target,
                intent: ConnectionIntent::Banned,
            },
        )
        .await;
        assert!(banned.error.is_none(), "{:?}", banned.error);

        actor.evaluate_introductions().await;
        assert!(
            actor.introductions.is_empty(),
            "a ban must block introduction"
        );
        assert_eq!(actor.intro_stats.started, 0);

        // The explicit local lift makes the same evaluation start.
        let cleared = run_bare(&mut actor, Command::ClearConnectionIntent { peer: target }).await;
        assert!(cleared.error.is_none(), "{:?}", cleared.error);
        actor.evaluate_introductions().await;
        assert!(
            actor.introductions.contains_key(&target),
            "lifting the ban allows introduction"
        );
        assert_eq!(actor.intro_stats.started, 1);
    }

    #[tokio::test]
    async fn disconnected_and_detached_targets_are_not_auto_introduced() {
        for intent in [ConnectionIntent::Disconnected, ConnectionIntent::Detached] {
            let (mut actor, _events) =
                bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
            let introducer = ip("10.77.0.2");
            let target = ip("10.77.0.3");
            let control = MockControlTransport::new(
                Arc::new(MockNet::default()),
                actor.config.virtual_ip,
                introducer,
            );
            actor.controls.insert(introducer, control);
            actor.rosters.insert(target, vec![introducer]);

            let set = run_bare(
                &mut actor,
                Command::SetConnectionIntent {
                    peer: target,
                    intent,
                },
            )
            .await;
            assert!(set.error.is_none(), "{:?}", set.error);
            actor.evaluate_introductions().await;
            assert!(
                actor.introductions.is_empty(),
                "{intent:?} must block automatic introduction"
            );
        }
    }

    #[tokio::test]
    async fn coordinator_falls_back_to_d_after_b_drops_mid_introduction() {
        let (mut actor, _events) = bare_actor(test_config(
            "10.77.0.1",
            &["10.77.0.2", "10.77.0.3", "10.77.0.4"],
        ));
        let b = ip("10.77.0.2");
        let target = ip("10.77.0.3");
        let d = ip("10.77.0.4");
        // A holds authenticated control channels to B and D, and C's roster
        // lists both as common members.
        let net = Arc::new(MockNet::default());
        let to_b = MockControlTransport::new(net.clone(), actor.config.virtual_ip, b);
        let to_d = MockControlTransport::new(net.clone(), actor.config.virtual_ip, d);
        actor.controls.insert(b, to_b);
        actor.controls.insert(d, to_d);
        actor.rosters.insert(target, vec![b, d]);

        actor.evaluate_introductions().await;
        let first = match actor.introductions.get(&target) {
            Some(IntroSession::Creator { introducer, .. }) => *introducer,
            other => panic!("expected a creator introduction, got {other:?}"),
        };
        assert_eq!(first, b, "the first common member B is tried");

        // B drops out mid-coordination: the failure is recorded and, once the
        // backoff is past, the next evaluation falls back to D (ticket 24).
        actor.fail_introduction(target, b, NetError::Internal("b dropped".to_string()));
        actor.intro_next_at.remove(&target);

        actor.evaluate_introductions().await;
        let second = match actor.introductions.get(&target) {
            Some(IntroSession::Creator { introducer, .. }) => *introducer,
            other => panic!("expected a fallback introduction, got {other:?}"),
        };
        assert_eq!(second, d, "B dropping out falls back to D");
        assert_eq!(actor.intro_stats.started, 2);
    }

    fn member_id(byte: u8) -> MemberId {
        MemberId::from_remote_certificate_sha256([byte; 32]).expect("non-zero fingerprint")
    }

    fn seeded_directory(
        tag: &str,
        entries: &[(MemberId, &str, Option<MemberId>)],
    ) -> MemberDirectory {
        let dir = unique_dir(tag);
        let store = MemberStore::new(&dir);
        for (id, address, inviter) in entries {
            store
                .register(&network_id(), *id, ip(address), None, *inviter)
                .expect("register member");
        }
        MemberDirectory::new(&dir, &network_id()).expect("build member directory")
    }

    #[tokio::test]
    async fn explicit_connect_to_known_member_routes_through_coordinator_not_invite() {
        let a = ip("10.77.0.4");
        let c = ip("10.77.0.2");
        let f = ip("10.77.0.3");
        let a_id = member_id(0x01);
        let c_id = member_id(0x02);
        let f_id = member_id(0x03);
        let directory = seeded_directory(
            "ticket43-explicit",
            &[
                (a_id, "10.77.0.4", None),
                (c_id, "10.77.0.2", Some(a_id)),
                (f_id, "10.77.0.3", Some(c_id)),
            ],
        );
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.4", &["10.77.0.2", "10.77.0.3"]));
        actor.member_directory = Some(directory);
        actor.self_member_id = Some(a_id);

        // A holds an authenticated control channel to C; the capture mailbox
        // receives the PairOffer A sends through C.
        let net = Arc::new(MockNet::default());
        let (tx, mut routed) = mpsc::channel(8);
        net.mailboxes
            .lock()
            .expect("mock mailbox lock")
            .insert((c, a), tx);
        actor
            .controls
            .insert(c, MockControlTransport::new(Arc::clone(&net), a, c));

        let outcome = run_bare(
            &mut actor,
            Command::Pair {
                peer: f,
                action: PairAction::CreateInvite,
            },
        )
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert!(
            !outcome
                .events
                .iter()
                .any(|event| matches!(event, Event::PairingPrompt(PairingPrompt::Invite { peer, .. }) if *peer == f)),
            "coordinated connect must not fall back to a manual INVITE code"
        );
        assert!(
            matches!(
                actor.introductions.get(&f),
                Some(IntroSession::Creator { target, introducer, .. }) if *target == f && *introducer == c
            ),
            "A must start an introduced pairing through C: {:?}",
            actor.introductions.get(&f)
        );

        // The generated offer travels through C with both identities filled.
        let created = tokio::time::timeout(Duration::from_secs(2), actor.feedback_rx.recv())
            .await
            .expect("pairing created feedback")
            .expect("feedback channel");
        actor.handle_feedback(created).await;
        let routed_message = tokio::time::timeout(Duration::from_secs(2), routed.recv())
            .await
            .expect("pair offer routed to C")
            .expect("routed message");
        assert_eq!(routed_message.from, a);
        assert_eq!(routed_message.to, f);
        match routed_message.body {
            ControlBody::PairOffer {
                creator_id,
                target_id,
                ..
            } => {
                assert_eq!(creator_id, a_id.hex());
                assert_eq!(target_id, f_id.hex());
            }
            other => panic!("expected a pair offer, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn retry_after_failure_keeps_coordination_and_never_reinvites() {
        let a = ip("10.77.0.4");
        let c = ip("10.77.0.2");
        let f = ip("10.77.0.3");
        let a_id = member_id(0x01);
        let c_id = member_id(0x02);
        let f_id = member_id(0x03);
        let directory = seeded_directory(
            "ticket43-retry",
            &[
                (a_id, "10.77.0.4", None),
                (c_id, "10.77.0.2", Some(a_id)),
                (f_id, "10.77.0.3", Some(c_id)),
            ],
        );
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.4", &["10.77.0.2", "10.77.0.3"]));
        actor.member_directory = Some(directory);
        actor.self_member_id = Some(a_id);
        let net = Arc::new(MockNet::default());
        let (tx, mut routed) = mpsc::channel(8);
        net.mailboxes
            .lock()
            .expect("mock mailbox lock")
            .insert((c, a), tx);
        actor
            .controls
            .insert(c, MockControlTransport::new(Arc::clone(&net), a, c));

        // A previous introduced attempt through C failed and exhausted every
        // automatic retry budget.
        {
            let record = actor
                .sessions
                .records
                .entry(f)
                .or_insert_with(PeerRecord::idle);
            record.state = SessionState::Failed;
            record.origin = PairingOrigin::Introduced;
            record.introduced_by = Some(c);
        }
        actor.intro_attempts.insert(f, MAX_INTRODUCTIONS);
        actor
            .intro_tried_introducers
            .entry(f)
            .or_default()
            .insert(c);
        actor
            .intro_next_at
            .insert(f, Instant::now() + Duration::from_secs(60));

        let outcome = run_bare(
            &mut actor,
            Command::Pair {
                peer: f,
                action: PairAction::CreateInvite,
            },
        )
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert!(
            !outcome
                .events
                .iter()
                .any(|event| matches!(event, Event::PairingPrompt(PairingPrompt::Invite { peer, .. }) if *peer == f)),
            "retry must not fall back to re-invite code generation"
        );
        assert!(matches!(
            actor.introductions.get(&f),
            Some(IntroSession::Creator { target, introducer, .. }) if *target == f && *introducer == c
        ));
        assert_eq!(actor.intro_attempts.get(&f), Some(&1));
        assert!(actor
            .intro_tried_introducers
            .get(&f)
            .is_none_or(|tried| !tried.contains(&c)));

        let created = tokio::time::timeout(Duration::from_secs(2), actor.feedback_rx.recv())
            .await
            .expect("pairing created feedback")
            .expect("feedback channel");
        actor.handle_feedback(created).await;
        let routed_message = tokio::time::timeout(Duration::from_secs(2), routed.recv())
            .await
            .expect("retry offer routed to C")
            .expect("routed message");
        assert!(matches!(routed_message.body, ControlBody::PairOffer { .. }));
    }

    #[tokio::test]
    async fn a_connects_f_through_c_with_identity_fields_and_no_invite_code() {
        let net = Arc::new(MockNet::default());
        let a_id = member_id(0x01);
        let c_id = member_id(0x02);
        let f_id = member_id(0x03);

        // A invited C, and C invited F (ticket 42 invite chain). F's identity
        // reaches A only because C explicitly shares F's visibility with A.
        let c_directory = seeded_directory(
            "ticket43-c",
            &[
                (a_id, "10.77.0.4", None),
                (c_id, "10.77.0.2", Some(a_id)),
                (f_id, "10.77.0.3", Some(c_id)),
            ],
        );
        c_directory
            .share(c_id, f_id, a_id)
            .expect("C invited F so C may share F with A");
        // A config: only C is connected initially; F arrives via C's roster.
        let a_node = spawn_identified_node(
            &net,
            test_config("10.77.0.4", &["10.77.0.2"]),
            seeded_directory(
                "ticket43-a",
                &[(a_id, "10.77.0.4", None), (c_id, "10.77.0.2", Some(a_id))],
            ),
            a_id,
        );
        // C already knows the offline member F and its identity.
        let c_node = spawn_identified_node(
            &net,
            test_config("10.77.0.2", &["10.77.0.4", "10.77.0.3"]),
            c_directory,
            c_id,
        );
        // F knows the invite chain (A creator, C inviter, F invitee).
        let f_node = spawn_identified_node(
            &net,
            test_config("10.77.0.3", &["10.77.0.2"]),
            seeded_directory(
                "ticket43-f",
                &[
                    (a_id, "10.77.0.4", None),
                    (c_id, "10.77.0.2", Some(a_id)),
                    (f_id, "10.77.0.3", Some(c_id)),
                ],
            ),
            f_id,
        );
        let mut a_events = a_node.handle.subscribe();

        // C -> F connected first, then A -> C connects; A learns F (address
        // and identity) from C's roster and coordinates through C.
        manual_pair(&c_node, &f_node).await;
        wait_connected(&c_node, f_node.ip).await;
        wait_connected(&f_node, c_node.ip).await;
        manual_pair(&a_node, &c_node).await;
        wait_connected(&a_node, c_node.ip).await;
        wait_connected(&c_node, a_node.ip).await;
        wait_connected(&a_node, f_node.ip).await;
        wait_connected(&f_node, a_node.ip).await;

        let a_status = status_of(&a_node).await;
        let f_peer = a_status
            .peers
            .iter()
            .find(|peer| peer.peer == f_node.ip)
            .expect("A lists F");
        assert_eq!(f_peer.origin, PairingOrigin::Introduced);
        assert_eq!(f_peer.introduced_by, Some(c_node.ip));
        assert!(f_peer.control_available);

        let f_status = status_of(&f_node).await;
        let a_peer = f_status
            .peers
            .iter()
            .find(|peer| peer.peer == a_node.ip)
            .expect("F lists A");
        assert_eq!(a_peer.origin, PairingOrigin::Introduced);
        assert_eq!(a_peer.introduced_by, Some(c_node.ip));

        let mut a_prompts = Vec::new();
        while let Ok(event) = a_events.try_recv() {
            if let Event::PairingPrompt(PairingPrompt::Invite { peer, .. }) = event {
                a_prompts.push(peer);
            }
        }
        assert!(
            !a_prompts.contains(&f_node.ip),
            "A never generated a manual INVITE for F: {a_prompts:?}"
        );

        // The coordinator forwards signaling only; its data-plane counters
        // stay at zero.
        let c_status = status_of(&c_node).await;
        for peer in &c_status.peers {
            assert_eq!(peer.stats.sent_packets, 0, "C must not relay data");
            assert_eq!(peer.stats.received_packets, 0, "C must not relay data");
        }

        // The A-F link is direct: after C disconnects, traffic still flows.
        c_node.handle.execute(Command::DisconnectAll).await;
        let packet = ipv4_packet(a_node.ip, f_node.ip, 24);
        a_node.io.inject(packet.clone());
        wait_until("F receives A's packet after C left", || {
            let f_io = f_node.io.clone();
            let expected = packet.clone();
            Box::pin(async move { f_io.written().iter().any(|written| written == &expected) })
        })
        .await;

        for node in [&a_node, &c_node, &f_node] {
            node.handle.shutdown().await;
        }
    }

    #[tokio::test]
    async fn introduced_offer_must_target_this_identity_not_the_coordinators_claim() {
        let a = ip("10.77.0.1");
        let c = ip("10.77.0.2");
        let f = ip("10.77.0.3");
        let a_id = member_id(0x0a);
        let c_id = member_id(0x0c);
        let f_id = member_id(0x0f);
        let directory = seeded_directory(
            "ticket43-target-id",
            &[
                (a_id, "10.77.0.1", None),
                (c_id, "10.77.0.2", Some(a_id)),
                (f_id, "10.77.0.3", Some(c_id)),
            ],
        );
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.3", &["10.77.0.1", "10.77.0.2"]));
        actor.member_directory = Some(directory);
        actor.self_member_id = Some(f_id);

        let roster = vec![a, c, f];
        let invite = encode_invite_roster("offer-identity", a, &roster);
        // The coordinator C tries to redirect an offer meant for another
        // device identity to F.
        let redirected = ControlMessage::new(
            "offer-wrong-target",
            a,
            f,
            ControlBody::PairOffer {
                session_id: "s-redirected".to_string(),
                invite: invite.clone(),
                roster: roster.clone(),
                creator_id: a_id.hex(),
                target_id: c_id.hex(),
            },
        );
        actor.handle_pair_offer(c, redirected).await;
        assert_eq!(actor.intro_stats.rejected, 1);
        assert!(actor.introductions.is_empty());
        assert_eq!(actor.sessions.state(a), SessionState::Idle);

        // Even addressed to F, a creator identity that contradicts the
        // directory entry is refused.
        let forged_creator = ControlMessage::new(
            "offer-wrong-creator",
            a,
            f,
            ControlBody::PairOffer {
                session_id: "s-forged".to_string(),
                invite,
                roster,
                creator_id: c_id.hex(),
                target_id: f_id.hex(),
            },
        );
        actor.handle_pair_offer(c, forged_creator).await;
        assert_eq!(actor.intro_stats.rejected, 2);
        assert!(actor.introductions.is_empty());
        assert_eq!(actor.sessions.state(a), SessionState::Idle);
    }

    #[tokio::test]
    async fn simultaneous_explicit_requests_converge_on_the_identity_ordered_creator() {
        let a = ip("10.77.0.3");
        let c = ip("10.77.0.2");
        let f = ip("10.77.0.1");
        // A has the larger identity, so F is the deterministic creator.
        let a_id = member_id(0x03);
        let c_id = member_id(0x02);
        let f_id = member_id(0x01);
        let directory = seeded_directory(
            "ticket43-simultaneous",
            &[
                (f_id, "10.77.0.1", None),
                (c_id, "10.77.0.2", Some(f_id)),
                (a_id, "10.77.0.3", Some(c_id)),
            ],
        );
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.3", &["10.77.0.1", "10.77.0.2"]));
        actor.member_directory = Some(directory);
        actor.self_member_id = Some(a_id);
        let net = Arc::new(MockNet::default());
        let (tx, _routed) = mpsc::channel(8);
        net.mailboxes
            .lock()
            .expect("mock mailbox lock")
            .insert((c, a), tx);
        actor
            .controls
            .insert(c, MockControlTransport::new(Arc::clone(&net), a, c));

        // A clicks connect and starts its own outgoing offer.
        let outcome = run_bare(
            &mut actor,
            Command::Pair {
                peer: f,
                action: PairAction::CreateInvite,
            },
        )
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert!(matches!(
            actor.introductions.get(&f),
            Some(IntroSession::Creator { .. })
        ));
        assert_eq!(actor.sessions.state(f), SessionState::Pairing);

        // F's simultaneous offer arrives through C. The identity-ordered role
        // says F is the creator, so A abandons its offer and joins this one.
        let roster = vec![f, c, a];
        let invite = encode_invite_roster("f-invite", f, &roster);
        let incoming = ControlMessage::new(
            "offer-simultaneous",
            f,
            a,
            ControlBody::PairOffer {
                session_id: "s-incoming".to_string(),
                invite,
                roster,
                creator_id: f_id.hex(),
                target_id: a_id.hex(),
            },
        );
        actor.handle_pair_offer(c, incoming).await;
        assert!(
            matches!(
                actor.introductions.get(&f),
                Some(IntroSession::Target { creator, introducer, session_id })
                    if *creator == f && *introducer == c && session_id == "s-incoming"
            ),
            "A must join F's winning offer: {:?}",
            actor.introductions.get(&f)
        );
        assert_eq!(actor.sessions.state(f), SessionState::Pairing);
    }

    #[tokio::test]
    async fn target_rejects_a_pair_offer_that_contradicts_its_address_book() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.5"]));
        let b = spawn_node(&net, test_config("10.77.0.5", &["10.77.0.1", "10.77.0.3"]));
        manual_pair(&a, &b).await;

        // A delivers a forged offer from C (smaller than B, so B waits rather
        // than initiating) whose INVITE assigns an address other than B's.
        let creator = ip("10.77.0.3");
        let invite = encode_invite_v2("forged-invite", creator, ip("10.77.0.9"), &[creator, b.ip]);
        let message = ControlMessage::new(
            "forged-1",
            creator,
            b.ip,
            ControlBody::PairOffer {
                session_id: "forged-session".to_string(),
                invite,
                roster: vec![creator, b.ip],
                creator_id: String::new(),
                target_id: String::new(),
            },
        );
        let sender = net
            .mailboxes
            .lock()
            .expect("mock mailbox lock")
            .get(&(b.ip, a.ip))
            .cloned()
            .expect("B has a control mailbox for A");
        sender.send(message).await.expect("inject forged offer");

        wait_until("B rejects the forged offer", {
            let handle = b.handle.clone();
            move || {
                let handle = handle.clone();
                Box::pin(async move { status_of_handle(&handle).await.introduction.rejected >= 1 })
            }
        })
        .await;

        let status = status_of(&b).await;
        let c_peer = status
            .peers
            .iter()
            .find(|peer| peer.peer == creator)
            .expect("C is in B's address book");
        assert_eq!(c_peer.state, SessionState::Idle);
        assert_eq!(status.introduction.started, 0);
        assert_eq!(status.introduction.succeeded, 0);

        for node in [&a, &b] {
            node.handle.shutdown().await;
        }
    }

    /// A minimal actor for driving synchronous decision paths without the run
    /// loop or a data plane.
    fn bare_actor(config: NetworkConfig) -> (Actor, broadcast::Receiver<Event>) {
        let (events, events_rx) = broadcast::channel(256);
        let (_commands_tx, commands) = mpsc::channel(1);
        let (feedback_tx, feedback_rx) = mpsc::unbounded_channel();
        let (_engine_tx, engine_events) = broadcast::channel(4);
        let (_fatal_tx, fatal) = tokio::sync::watch::channel(false);
        let actor = Actor {
            embedded: false,
            created_here: None,
            config,
            hostname: None,
            config_path: None,
            config_store: None,
            owner: None,
            data_plane: None,
            events: EventEmitter::raw(events),
            commands,
            feedback_rx,
            feedback_tx,
            engine_events,
            fatal,
            engine: EngineState::Running,
            sessions: SessionTable::new(),
            backend: Arc::new(MockPairingBackend {
                net: Arc::new(MockNet::default()),
            }),
            controls: HashMap::new(),
            rosters: HashMap::new(),
            member_directory: None,
            self_member_id: None,
            reservations: ReservationBook::new(),
            reservation_path: None,
            reservation_error: None,
            unpersisted_reservations: BTreeSet::new(),
            reservations_synced: true,
            unpersisted: BTreeSet::new(),
            introduced_by: HashMap::new(),
            peer_failures: HashMap::new(),
            intents: HashMap::new(),
            banned: BTreeSet::new(),
            banned_members: BTreeSet::new(),
            introductions: HashMap::new(),
            dedup: ControlDedup::default(),
            intro_stats: IntroductionStatus::default(),
            intro_attempts: HashMap::new(),
            intro_next_at: HashMap::new(),
            intro_tried_introducers: HashMap::new(),
            instance_id: random_instance_id(),
            message_counter: 1,
        };
        (actor, events_rx)
    }

    /// A bare actor with a writable config path for persistence paths.
    fn bare_actor_with_path(
        config: NetworkConfig,
        path: &std::path::Path,
    ) -> (Actor, broadcast::Receiver<Event>) {
        let (mut actor, events_rx) = bare_actor(config);
        let reservation_path = reservation_path_for(path);
        actor.reservations =
            ReservationBook::load(&reservation_path).expect("load reservation book");
        actor.config_path = Some(path.to_path_buf());
        actor.reservation_path = Some(reservation_path);
        actor.reservations_synced = false;
        (actor, events_rx)
    }

    // ---- Persistent reservations (ticket 033) -----------------------------

    fn load_book(path: &std::path::Path) -> ReservationBook {
        ReservationBook::load(&reservation_path_for(path)).expect("load reservation book")
    }

    fn remote_reservation_message(
        self_ip: VirtualIp,
        inviter: VirtualIp,
        assigned: VirtualIp,
        nonce_byte: u8,
        state: ReservationState,
        epoch: u64,
        ttl: u8,
    ) -> ControlMessage {
        ControlMessage::new(
            format!(
                "res-{inviter}-{assigned}-{nonce_byte}-{epoch}-{}",
                state.as_str()
            ),
            inviter,
            self_ip,
            ControlBody::AddressReservation {
                state,
                inviter,
                assigned,
                nonce: [nonce_byte; crate::reservation::NONCE_LEN].into(),
                roster: Vec::new(),
                epoch,
                origin: inviter,
                ttl,
            },
        )
    }

    fn credential_event(outcome: &CommandOutcome) -> (VirtualIp, String) {
        outcome
            .events
            .iter()
            .find_map(|event| match event {
                Event::JoinCredential {
                    assigned,
                    credential,
                    ..
                } => Some((*assigned, credential.clone())),
                _ => None,
            })
            .expect("a join credential event")
    }

    #[tokio::test]
    async fn reserve_persists_offered_then_ack_persists_acknowledged() {
        let dir = unique_dir("reserve-ack");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, creator_config(), &path);

        let reserved = node.handle.execute(Command::Reserve).await;
        assert!(reserved.error.is_none(), "{:?}", reserved.error);
        let (assigned, text) = credential_event(&reserved);
        assert_eq!(assigned, ip("10.77.0.2"));
        assert!(text.starts_with("p2pjoin1:"), "{text}");
        let credential = JoinCredential::decode(&text).expect("short credential decodes");
        assert_eq!(credential.assigned(), assigned);
        assert_eq!(credential.inviter(), ip("10.77.0.1"));

        // The file exists before any receipt and contains `Offered`.
        let book = load_book(&path);
        let entry = book
            .find_local(assigned)
            .expect("owner reservation persisted");
        assert_eq!(entry.state, ReservationState::Offered);
        assert!(entry.owner);
        assert_eq!(
            crate::config::load_config(&path)
                .expect("config still loads")
                .peers
                .len(),
            0,
            "a config-stage reservation must not touch the peer table"
        );

        let receipt = credential.receipt(JoinNonce::from_bytes([9; 8]));
        let acked = node
            .handle
            .execute(Command::ReserveAck {
                receipt: receipt.encode(),
            })
            .await;
        assert!(acked.error.is_none(), "{:?}", acked.error);
        let entry = load_book(&path)
            .find_local(assigned)
            .cloned()
            .expect("acknowledged reservation");
        assert_eq!(entry.state, ReservationState::Acknowledged);
        assert!(
            crate::config::load_config(&path)
                .expect("config still loads")
                .peers
                .is_empty(),
            "acknowledgement still does not create a member"
        );
        let status = status_of(&node).await;
        assert_eq!(status.reservations.len(), 1);
        assert_eq!(status.reservations[0].state, ReservationState::Acknowledged);
        assert!(status.reservations[0].owner);
        assert!(status.reservations[0].persisted);

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Ticket 037: a successful engine-mode `reserve ack` also generates the
    /// connection-stage INVITE for the same acknowledged address. It must not
    /// allocate another address (the old flow handed out `.4` here).
    #[tokio::test]
    async fn reserve_ack_generates_the_connection_invite_without_reallocating() {
        let dir = unique_dir("ack-invite");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let net = Arc::new(MockNet::default());
        let creator = spawn_node_persistent(&net, creator_config(), &path);

        // A reserve(.2) -> C config(.2) -> A reserve ack.
        let reserved = creator.handle.execute(Command::Reserve).await;
        assert!(reserved.error.is_none(), "{:?}", reserved.error);
        let (assigned, text) = credential_event(&reserved);
        assert_eq!(assigned, ip("10.77.0.2"));
        let credential = JoinCredential::decode(&text).expect("short credential decodes");
        let receipt = credential.receipt(JoinNonce::from_bytes([9; 8]));
        let acked = creator
            .handle
            .execute(Command::ReserveAck {
                receipt: receipt.encode(),
            })
            .await;
        assert!(acked.error.is_none(), "{:?}", acked.error);

        // The config-stage acknowledgement is still reported...
        let acknowledged = acked.events.iter().find_map(|event| match event {
            Event::ReservationState {
                assigned,
                state: ReservationState::Acknowledged,
                owner: true,
                ..
            } => Some(*assigned),
            _ => None,
        });
        assert_eq!(acknowledged, Some(assigned));

        // ... and the same outcome carries the connection-stage INVITE.
        assert_eq!(invite_peer(&acked), assigned);
        let invite = invite_text(&acked);
        let envelope = decode_envelope(&invite).expect("valid invite");
        assert_eq!(envelope.assigned_ip, None);
        assert_eq!(envelope.ip, ip("10.77.0.1"));
        assert_eq!(
            envelope.roster,
            Some(vec![ip("10.77.0.1"), ip("10.77.0.2")])
        );

        // No new address: one acknowledgement, no persisted peer, no `.4`.
        let status = status_of(&creator).await;
        assert_eq!(status.reservations.len(), 1);
        assert_eq!(status.reservations[0].state, ReservationState::Acknowledged);
        assert!(status.reservations[0].owner);
        assert!(crate::config::load_config(&path)
            .expect("load after ack")
            .peers
            .is_empty());
        let book = load_book(&path);
        assert_eq!(book.entries().len(), 1);
        assert!(book.find_local(ip("10.77.0.4")).is_none());

        // C joins with the INVITE printed by `reserve ack`; no separate invite.
        let joiner_config = NetworkConfig {
            virtual_ip: assigned,
            peers: vec![crate::config::PeerConfig {
                virtual_ip: ip("10.77.0.1"),
                label: None,
            }],
            ..creator_config()
        };
        let joiner = spawn_node(&net, joiner_config);
        let joined = joiner
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::JoinInvite {
                    invite: invite.clone(),
                },
            })
            .await;
        assert!(joined.error.is_none(), "{:?}", joined.error);
        let reply = joined
            .events
            .iter()
            .find_map(|event| match event {
                Event::PairingPrompt(PairingPrompt::Reply { text, .. }) => Some(text.clone()),
                _ => None,
            })
            .expect("the joiner replies");
        assert!(creator
            .handle
            .execute(Command::Pair {
                peer: assigned,
                action: PairAction::SubmitReply { reply },
            })
            .await
            .error
            .is_none());
        assert!(creator
            .handle
            .execute(Command::Pair {
                peer: assigned,
                action: PairAction::Confirm { accept: true },
            })
            .await
            .error
            .is_none());
        assert!(joiner
            .handle
            .execute(Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::Confirm { accept: true },
            })
            .await
            .error
            .is_none());

        creator.handle.shutdown().await;
        joiner.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Ticket 037: if INVITE generation fails after the acknowledgement was
    /// persisted, report the acknowledgement plus an actionable error and do
    /// not roll the reservation back.
    #[tokio::test]
    async fn reserve_ack_keeps_the_acknowledgement_when_invite_generation_fails() {
        let dir = unique_dir("ack-invite-fail");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());

        struct FailingCreateBackend;
        #[async_trait]
        impl PairingBackend for FailingCreateBackend {
            async fn create(
                &self,
                _peer: VirtualIp,
                _self_ip: VirtualIp,
                _roster: Vec<VirtualIp>,
                _origin: PairingOrigin,
            ) -> Result<(Box<dyn PairingFlow>, String), NetError> {
                Err(NetError::Internal("sdk create failed".to_string()))
            }
            async fn join(
                &self,
                _invite: &str,
                _peer: VirtualIp,
                _self_ip: VirtualIp,
            ) -> Result<(Box<dyn PairingFlow>, String), NetError> {
                Err(NetError::Internal("unused".to_string()))
            }
        }

        let config = creator_config();
        let io = MockIo::new();
        let (events, _events_rx) = broadcast::channel(64);
        let plane = spawn_data_plane(&config, Box::new(io.clone()), Arc::new(io), events.clone());
        let creator = ActorHandle::spawn_inner(
            config,
            plane,
            events,
            Some(path.clone()),
            None,
            Arc::new(FailingCreateBackend),
            None,
        );

        let reserved = creator.execute(Command::Reserve).await;
        let (assigned, text) = credential_event(&reserved);
        let credential = JoinCredential::decode(&text).expect("short credential decodes");
        let receipt = credential.receipt(JoinNonce::from_bytes([9; 8]));
        let acked = creator
            .execute(Command::ReserveAck {
                receipt: receipt.encode(),
            })
            .await;

        // The acknowledgement is reported even though the INVITE failed.
        let acknowledged = acked.events.iter().find_map(|event| match event {
            Event::ReservationState {
                assigned,
                state: ReservationState::Acknowledged,
                owner: true,
                ..
            } => Some(*assigned),
            _ => None,
        });
        assert_eq!(acknowledged, Some(assigned));
        let error = acked.error.expect("invite failure is reported");
        let message = error.to_string();
        assert!(message.contains("已确认"), "{message}");
        assert!(message.contains("INVITE"), "{message}");
        assert!(message.contains("invite"), "{message}");
        assert!(
            !message.contains("reserve ack"),
            "the follow-up must be the connection-stage invite: {message}"
        );

        // Never rolled back and never reallocated.
        let book = load_book(&path);
        let entry = book.find_local(assigned).expect("ack stays persisted");
        assert_eq!(entry.state, ReservationState::Acknowledged);
        assert_eq!(book.entries().len(), 1);
        assert!(crate::config::load_config(&path)
            .expect("config loads")
            .peers
            .is_empty());

        creator.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn bare_reserve_refuses_an_active_local_entry_but_reserve_new_allocates() {
        let dir = unique_dir("reserve-bare-gate");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, creator_config(), &path);

        let first = node.handle.execute(Command::Reserve).await;
        assert!(first.error.is_none(), "{:?}", first.error);
        assert_eq!(credential_event(&first).0, ip("10.77.0.2"));

        let refused = node.handle.execute(Command::Reserve).await;
        let error = refused
            .error
            .as_ref()
            .expect("bare reserve refuses while a local reservation is active");
        let message = error.to_string();
        assert!(message.contains("10.77.0.2"), "{message}");
        assert!(message.contains("reserve list"), "{message}");
        assert!(message.contains("reserve ack"), "{message}");
        assert!(message.contains("reserve cancel"), "{message}");
        assert!(message.contains("reserve new"), "{message}");
        let status = status_of(&node).await;
        assert_eq!(
            status.reservations.len(),
            1,
            "a refused bare reserve must not allocate another address"
        );

        let second = node.handle.execute(Command::ReserveNew).await;
        assert!(second.error.is_none(), "{:?}", second.error);
        assert_eq!(
            credential_event(&second).0,
            ip("10.77.0.3"),
            "reserve new explicitly allocates another address"
        );

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn accept_receipt_does_not_start_pairing() {
        let dir = unique_dir("accept-only");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        let (assigned, text) = credential_event(&node.handle.execute(Command::Reserve).await);
        let receipt = JoinCredential::decode(&text)
            .unwrap()
            .receipt(JoinNonce::from_bytes([9; 8]))
            .encode();
        for _ in 0..2 {
            let result = node
                .handle
                .execute(Command::ReserveAccept {
                    receipt: receipt.clone(),
                })
                .await;
            assert!(result.error.is_none());
            assert!(matches!(
                result.events.as_slice(),
                [Event::ReservationState {
                    state: ReservationState::Acknowledged,
                    ..
                }]
            ));
            assert_eq!(
                load_book(&path).find_local(assigned).unwrap().state,
                ReservationState::Acknowledged
            );
        }
        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn joiner_on_one_cannot_allocate_after_losing_the_peer_table() {
        let dir = unique_dir("joiner-one");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &["10.77.0.5"]);
        crate::config_store::join_local_network(&path, &config).unwrap();
        crate::config_store::write_peers_atomic(&path, &[], None).unwrap();
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, load_config(&path).unwrap(), &path);
        assert!(node.handle.execute(Command::Reserve).await.error.is_some());
        assert!(status_of(&node).await.reservations.is_empty());
        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn online_creator_five_gets_one_then_two_around_a_manual_high_reservation() {
        let dir = unique_dir("reserve-automatic");
        let path = dir.join("config.toml");
        let config = crate::config_init::config_for_creator_at(ip("10.77.0.5")).unwrap();
        crate::config_store::create_local_network(&path, &config).unwrap();
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, load_config(&path).unwrap(), &path);
        for (command, expected) in [
            (Command::Reserve, "10.77.0.1"),
            (
                Command::ReserveAt {
                    peer: ip("10.77.0.254"),
                },
                "10.77.0.254",
            ),
            (Command::ReserveNew, "10.77.0.2"),
        ] {
            let (assigned, text) = credential_event(&node.handle.execute(command).await);
            assert_eq!(assigned, ip(expected));
            assert_eq!(JoinCredential::decode(&text).unwrap().assigned(), assigned);
            assert!(load_book(&path).find_local(assigned).is_some());
        }
        node.handle.shutdown().await;
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn explicit_creator_reserves_one_online_and_rejects_conflicts() {
        let dir = unique_dir("reserve-explicit");
        let path = dir.join("config.toml");
        let config = crate::config_init::config_for_creator_at(ip("10.77.0.5")).unwrap();
        crate::config_store::create_local_network(&path, &config).unwrap();
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, load_config(&path).unwrap(), &path);
        let request = Command::ReserveAt {
            peer: ip("10.77.0.1"),
        };
        let result = node.handle.execute(request.clone()).await;
        assert!(result.error.is_none(), "{:?}", result.error);
        let (assigned, text) = credential_event(&result);
        assert_eq!(assigned, ip("10.77.0.1"));
        for conflict in [
            request,
            Command::ReserveAt {
                peer: ip("10.77.0.5"),
            },
            Command::ReserveAt {
                peer: ip("10.88.0.2"),
            },
        ] {
            assert!(node.handle.execute(conflict).await.error.is_some());
        }
        let receipt = JoinCredential::decode(&text)
            .unwrap()
            .receipt(JoinNonce::from_bytes([6; 8]))
            .encode();
        assert!(node
            .handle
            .execute(Command::ReserveAccept { receipt })
            .await
            .error
            .is_none());
        assert_eq!(status_of(&node).await.reservations.len(), 1);
        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_receipt_with_the_wrong_nonce_is_rejected() {
        let dir = unique_dir("reserve-ack-wrong");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, creator_config(), &path);

        let reserved = node.handle.execute(Command::Reserve).await;
        let (assigned, text) = credential_event(&reserved);
        let _credential = JoinCredential::decode(&text).expect("credential");
        let wrong = JoinReceipt::new(
            ip("10.77.0.1"),
            assigned,
            JoinNonce::from_bytes([1; 8]),
            JoinNonce::from_bytes([2; 8]),
        )
        .expect("well-formed receipt");

        let acked = node
            .handle
            .execute(Command::ReserveAck {
                receipt: wrong.encode(),
            })
            .await;
        assert!(
            matches!(
                acked.error,
                Some(NetError::Config(ConfigError::Reservation(_)))
            ),
            "{:?}",
            acked.error
        );
        assert_eq!(
            load_book(&path).find_local(assigned).expect("entry").state,
            ReservationState::Offered,
            "a bad receipt must not advance the reservation"
        );

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_member_persists_a_remote_reservation_and_restart_still_skips_it() {
        let dir = unique_dir("remote-restart");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.2", &["10.77.0.1"]);
        let (mut actor, _events) = bare_actor_with_path(config.clone(), &path);
        let message = remote_reservation_message(
            ip("10.77.0.2"),
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            7,
            ReservationState::Offered,
            1,
            0,
        );
        actor
            .handle_address_reservation(ip("10.77.0.1"), message)
            .await;
        assert!(
            actor
                .reservations
                .find_remote(
                    ip("10.77.0.1"),
                    ip("10.77.0.3"),
                    [7; crate::reservation::NONCE_LEN].into(),
                )
                .is_some(),
            "the remote reservation is in memory"
        );
        drop(actor);

        // Restart: the file is the memory. A offline is irrelevant.
        let (mut restarted, _events) = bare_actor_with_path(config, &path);
        assert_eq!(
            restarted
                .reservations
                .find_remote(
                    ip("10.77.0.1"),
                    ip("10.77.0.3"),
                    [7; crate::reservation::NONCE_LEN].into(),
                )
                .expect("remote reservation reloaded")
                .state,
            ReservationState::Offered
        );
        // Saturate the roster-sync gate and allocate: `.3` is skipped.
        restarted.controls.insert(
            ip("10.77.0.1"),
            MockControlTransport::new(
                Arc::new(MockNet::default()),
                ip("10.77.0.2"),
                ip("10.77.0.1"),
            ),
        );
        restarted
            .rosters
            .insert(ip("10.77.0.1"), vec![ip("10.77.0.1"), ip("10.77.0.2")]);
        restarted.reservations_synced = true;
        assert_eq!(
            restarted.allocate_reservation_address().expect("allocate"),
            ip("10.77.0.4"),
            "the persisted remote `.3` must still be skipped"
        );
        restarted.reservations_synced = false;
        assert!(
            matches!(
                restarted.allocate_reservation_address(),
                Err(NetError::Pairing(PairingError::NotReady(message)))
                    if message.contains("预留快照")
            ),
            "no new address may be allocated before the reservation snapshot syncs"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn revoke_invitation_rejects_stale_confirmation_and_keeps_other_addresses() {
        let dir = unique_dir("revoke-selected");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, creator_config(), &path);
        let peer = ip("10.77.0.5");
        assert!(node
            .handle
            .execute(Command::ReserveAt { peer })
            .await
            .error
            .is_none());
        let epoch = status_of(&node).await.reservations[0].epoch;
        let (other, _) = credential_event(&node.handle.execute(Command::ReserveNew).await);
        let revoke = Command::RevokeInvitation { peer, epoch };
        assert!(node.handle.execute(revoke.clone()).await.error.is_none());
        assert!(load_book(&path).find_local(peer).is_none());
        assert!(node
            .handle
            .execute(Command::ReserveAt { peer })
            .await
            .error
            .is_none());
        assert!(node.handle.execute(revoke).await.error.is_some());
        node.handle.shutdown().await;
        let book = load_book(&path);
        assert!(book.find_local(other).is_some());
        assert!(book.find_local(peer).is_some());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn cancel_releases_the_owner_address_and_persists_a_tombstone() {
        let dir = unique_dir("cancel-release");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, creator_config(), &path);

        let first = node.handle.execute(Command::Reserve).await;
        let (assigned, text) = credential_event(&first);
        let first_nonce = JoinCredential::decode(&text).expect("credential").nonce();
        assert_eq!(assigned, ip("10.77.0.2"));

        let cancelled = node
            .handle
            .execute(Command::ReserveCancel { peer: assigned })
            .await;
        assert!(cancelled.error.is_none(), "{:?}", cancelled.error);
        let book = load_book(&path);
        assert!(
            book.entries().iter().any(
                |entry| entry.assigned == assigned && entry.state == ReservationState::Released
            ),
            "the tombstone must be persisted"
        );

        let again = node.handle.execute(Command::Reserve).await;
        let (reassigned, text) = credential_event(&again);
        assert_eq!(reassigned, assigned, "the released address is reusable");
        let second_nonce = JoinCredential::decode(&text).expect("credential").nonce();
        assert_ne!(
            first_nonce, second_nonce,
            "a new reservation must not reuse the released nonce"
        );
        assert!(
            status_of(&node)
                .await
                .reservations
                .iter()
                .all(|entry| entry.state != ReservationState::Released),
            "tombstones are not listed as live reservations"
        );

        // Cancelling the *new* reservation must not stop at the old tombstone.
        let cancelled_again = node
            .handle
            .execute(Command::ReserveCancel { peer: assigned })
            .await;
        assert!(
            cancelled_again.error.is_none(),
            "{:?}",
            cancelled_again.error
        );
        assert!(
            load_book(&path)
                .entries()
                .iter()
                .filter(|entry| {
                    entry.assigned == assigned && entry.state == ReservationState::Released
                })
                .count()
                >= 2,
            "both canceled reservations keep their own tombstones"
        );

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_remote_released_broadcast_frees_the_address() {
        let dir = unique_dir("remote-released");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.2", &["10.77.0.1"]);
        let (mut actor, _events) = bare_actor_with_path(config, &path);
        let offered = remote_reservation_message(
            ip("10.77.0.2"),
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            7,
            ReservationState::Offered,
            1,
            0,
        );
        actor
            .handle_address_reservation(ip("10.77.0.1"), offered)
            .await;
        assert_eq!(actor.reservations.active_assigned(), vec![ip("10.77.0.3")]);

        let released = remote_reservation_message(
            ip("10.77.0.2"),
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            7,
            ReservationState::Released,
            2,
            0,
        );
        actor
            .handle_address_reservation(ip("10.77.0.1"), released)
            .await;
        assert!(actor.reservations.active_assigned().is_empty());
        assert_eq!(
            actor
                .reservations
                .find_remote(
                    ip("10.77.0.1"),
                    ip("10.77.0.3"),
                    [7; crate::reservation::NONCE_LEN].into(),
                )
                .expect("tombstone")
                .state,
            ReservationState::Released
        );
        assert!(
            load_book(&path)
                .entries()
                .iter()
                .any(|entry| entry.state == ReservationState::Released),
            "the released tombstone was written"
        );

        // Old Offered cannot resurrect the address.
        let stale = remote_reservation_message(
            ip("10.77.0.2"),
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            7,
            ReservationState::Offered,
            1,
            0,
        );
        actor
            .handle_address_reservation(ip("10.77.0.1"), stale)
            .await;
        assert!(actor.reservations.active_assigned().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_local_conflict_loser_is_released_and_reported() {
        let dir = unique_dir("conflict-local-lost");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.2", &["10.77.0.1"]);
        let (mut actor, mut events) = bare_actor_with_path(config, &path);
        actor
            .commit_owner_entry(Reservation::new(
                ip("10.77.0.2"),
                ip("10.77.0.3"),
                [2; crate::reservation::NONCE_LEN].into(),
                ReservationState::Offered,
                true,
                1,
                0,
            ))
            .expect("local reservation");

        let remote = remote_reservation_message(
            ip("10.77.0.2"),
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            1,
            ReservationState::Offered,
            1,
            0,
        );
        actor
            .handle_address_reservation(ip("10.77.0.1"), remote)
            .await;

        let local = actor
            .reservations
            .find_local_any(ip("10.77.0.3"))
            .expect("local entry");
        assert_eq!(
            local.state,
            ReservationState::Released,
            "the higher inviter address (`.2`) loses to `.1`"
        );
        assert!(
            actor
                .reservations
                .find_remote(
                    ip("10.77.0.1"),
                    ip("10.77.0.3"),
                    [1; crate::reservation::NONCE_LEN].into(),
                )
                .is_some(),
            "the winner stays active"
        );

        let mut saw_conflict = false;
        let mut saw_error = false;
        while let Ok(event) = events.try_recv() {
            match event {
                Event::ReservationConflict {
                    assigned,
                    local_lost,
                    winner,
                    ..
                } => {
                    saw_conflict = true;
                    assert_eq!(assigned, ip("10.77.0.3"));
                    assert!(local_lost);
                    assert_eq!(winner, ip("10.77.0.1"));
                }
                Event::Error(NetError::Config(ConfigError::Reservation(_))) => saw_error = true,
                _ => {}
            }
        }
        assert!(saw_conflict, "a conflict event must be emitted");
        assert!(saw_error, "the local joiner must be told to reconfigure");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_remote_release_that_failed_to_persist_cannot_be_reallocated() {
        let dir = unique_dir("unwritten-release");
        let path = dir.join("config.toml");
        let (mut actor, _events) = bare_actor_with_path(creator_config(), &path);
        let remote = ip("10.77.0.9");
        let slot = ip("10.77.0.2");
        let message = |state, epoch| {
            remote_reservation_message(ip("10.77.0.1"), remote, slot, 7, state, epoch, 0)
        };
        actor
            .handle_address_reservation(remote, message(ReservationState::Offered, 1))
            .await;
        crate::reservation::inject_write_failure();
        actor
            .handle_address_reservation(remote, message(ReservationState::Released, 2))
            .await;
        assert_eq!(load_book(&path).active_assigned(), vec![slot]);
        assert!(actor.reserve_inner(ReserveMode::At(slot)).await.is_err());
        let (entry, _) = actor.reserve_inner(ReserveMode::Bare).await.unwrap();
        assert_eq!(entry.assigned, ip("10.77.0.3"));
        assert!(actor.reserve_inner(ReserveMode::At(slot)).await.is_ok());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn a_corrupt_reservation_file_blocks_allocation() {
        let dir = unique_dir("corrupt-store");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        std::fs::write(reservation_path_for(&path), b"not toml").expect("corrupt store");

        let net = Arc::new(MockNet::default());
        let node = spawn_node_persistent(&net, creator_config(), &path);

        for command in [
            Command::CreateNewInvite,
            Command::QueryInviteCandidates,
            Command::Reserve,
        ] {
            let outcome = node.handle.execute(command).await;
            assert!(
                matches!(
                    outcome.error,
                    Some(NetError::Config(ConfigError::ReservationStore(_)))
                ),
                "allocation must fail closed: {:?}",
                outcome.error
            );
        }
        let status = status_of(&node).await;
        assert!(status.reservation_error.is_some());

        node.handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn forget_removes_only_the_targeted_remote_reservation() {
        let dir = unique_dir("forget");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.2", &["10.77.0.1"]);
        let (mut actor, _events) = bare_actor_with_path(config, &path);
        for (assigned, nonce_byte) in [("10.77.0.3", 1u8), ("10.77.0.4", 2)] {
            let message = remote_reservation_message(
                ip("10.77.0.2"),
                ip("10.77.0.1"),
                ip(assigned),
                nonce_byte,
                ReservationState::Offered,
                1,
                0,
            );
            actor
                .handle_address_reservation(ip("10.77.0.1"), message)
                .await;
        }

        let (reply, response) = oneshot::channel();
        actor.handle_reserve_forget(ip("10.77.0.1"), ip("10.77.0.3"), reply);
        let outcome = response.await.expect("forget reply");
        assert!(outcome.error.is_none(), "{:?}", outcome.error);

        assert!(actor
            .reservations
            .find_remote(
                ip("10.77.0.1"),
                ip("10.77.0.3"),
                [1; crate::reservation::NONCE_LEN].into(),
            )
            .is_none());
        assert!(actor
            .reservations
            .find_remote(
                ip("10.77.0.1"),
                ip("10.77.0.4"),
                [2; crate::reservation::NONCE_LEN].into(),
            )
            .is_some());
        let book = load_book(&path);
        assert!(book
            .find_remote(
                ip("10.77.0.1"),
                ip("10.77.0.3"),
                [1; crate::reservation::NONCE_LEN].into(),
            )
            .is_none());
        assert!(book
            .find_remote(
                ip("10.77.0.1"),
                ip("10.77.0.4"),
                [2; crate::reservation::NONCE_LEN].into(),
            )
            .is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn reserve_writes_the_offered_entry_before_broadcasting_it() {
        let dir = unique_dir("write-before-broadcast");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &[]);
        let (mut actor, _events) = bare_actor_with_path(config, &path);
        let net = Arc::new(MockNet::default());
        let member = ip("10.77.0.2");
        let member_side = MockControlTransport::new(Arc::clone(&net), member, ip("10.77.0.1"));
        let mut member_incoming = member_side.take_incoming().expect("member receiver");
        actor.controls.insert(
            member,
            MockControlTransport::new(Arc::clone(&net), ip("10.77.0.1"), member),
        );

        let (entry, credential) = actor
            .reserve_inner(ReserveMode::Bare)
            .await
            .expect("reserve");
        assert_eq!(entry.assigned, ip("10.77.0.2"));
        assert!(credential.starts_with("p2pjoin1:"));

        // The file already holds `Offered` when the broadcast is observable.
        assert_eq!(
            load_book(&path)
                .find_local(entry.assigned)
                .expect("persisted before broadcast")
                .state,
            ReservationState::Offered
        );
        let broadcast = member_incoming.try_recv().expect("broadcast");
        assert!(matches!(
            broadcast.body,
            ControlBody::AddressReservation {
                state: ReservationState::Offered,
                assigned,
                ..
            } if assigned == entry.assigned
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn restart_resends_the_persisted_reservation_snapshot() {
        let dir = unique_dir("snapshot-restart");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &[]);
        let (mut actor, _events) = bare_actor_with_path(config.clone(), &path);
        actor
            .commit_owner_entry(Reservation::new(
                ip("10.77.0.1"),
                ip("10.77.0.3"),
                [5; crate::reservation::NONCE_LEN].into(),
                ReservationState::Offered,
                true,
                1,
                0,
            ))
            .expect("persist reservation");
        drop(actor);

        // Restart and attach a control channel: the snapshot is sent from the
        // persisted file, so a crash between write and broadcast recovers.
        let (mut restarted, _events) = bare_actor_with_path(config, &path);
        let net = Arc::new(MockNet::default());
        let peer = ip("10.77.0.2");
        let peer_side = MockControlTransport::new(Arc::clone(&net), peer, ip("10.77.0.1"));
        let mut peer_incoming = peer_side.take_incoming().expect("peer receiver");
        restarted.controls.insert(
            peer,
            MockControlTransport::new(Arc::clone(&net), ip("10.77.0.1"), peer),
        );
        restarted.send_reservation_snapshot(peer).await;

        let mut seen = Vec::new();
        while let Ok(message) = peer_incoming.try_recv() {
            if let ControlBody::AddressReservation {
                inviter,
                assigned,
                state,
                ..
            } = message.body
            {
                seen.push((inviter, assigned, state));
            }
        }
        assert_eq!(
            seen,
            vec![(ip("10.77.0.1"), ip("10.77.0.3"), ReservationState::Offered)]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn snapshot_skips_the_address_assigned_to_its_recipient() {
        let dir = unique_dir("snapshot-own-address");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &[]);
        let (mut actor, _events) = bare_actor_with_path(config, &path);
        for (assigned, nonce) in [
            (ip("10.77.0.2"), [1; crate::reservation::NONCE_LEN]),
            (ip("10.77.0.3"), [2; crate::reservation::NONCE_LEN]),
        ] {
            actor
                .commit_owner_entry(Reservation::new(
                    ip("10.77.0.1"),
                    assigned,
                    nonce.into(),
                    ReservationState::Offered,
                    true,
                    1,
                    0,
                ))
                .expect("persist reservation");
        }
        let before = load_book(&path);

        let net = Arc::new(MockNet::default());
        let peer = ip("10.77.0.2");
        let peer_side = MockControlTransport::new(Arc::clone(&net), peer, ip("10.77.0.1"));
        let mut peer_incoming = peer_side.take_incoming().expect("peer receiver");
        actor.controls.insert(
            peer,
            MockControlTransport::new(Arc::clone(&net), ip("10.77.0.1"), peer),
        );

        actor.send_reservation_snapshot(peer).await;

        let mut seen = Vec::new();
        while let Ok(message) = peer_incoming.try_recv() {
            if let ControlBody::AddressReservation { assigned, .. } = message.body {
                seen.push(assigned);
            }
        }
        // Ticket 048: a peer never receives a reservation for its own address;
        // it would reject it as `assigns this node's own address`. Every other
        // entry still goes out, and the book is unchanged.
        assert_eq!(seen, vec![ip("10.77.0.3")]);
        assert_eq!(
            load_book(&path),
            before,
            "sending a snapshot must not change reservation state"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn startup_rebroadcasts_a_pending_offline_reservation_and_clears_the_marker() {
        let dir = unique_dir("pending-startup");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &[]);
        seed_config_file(&path, &config);
        // Written by the offline config stage (ticket 035): no engine has
        // broadcast it yet.
        let mut book = ReservationBook::new();
        book.merge(
            Reservation::new(
                ip("10.77.0.1"),
                ip("10.77.0.2"),
                [5; crate::reservation::NONCE_LEN].into(),
                ReservationState::Offered,
                true,
                1,
                0,
            )
            .with_pending_broadcast(true),
        );
        book.save(&reservation_path_for(&path), None)
            .expect("persist offline reservation");

        let (mut actor, _events) = bare_actor_with_path(config, &path);
        let net = Arc::new(MockNet::default());
        let peer = ip("10.77.0.2");
        let peer_side = MockControlTransport::new(Arc::clone(&net), peer, ip("10.77.0.1"));
        let mut peer_incoming = peer_side.take_incoming().expect("peer receiver");
        actor.controls.insert(
            peer,
            MockControlTransport::new(Arc::clone(&net), ip("10.77.0.1"), peer),
        );

        actor.rebroadcast_pending_reservations().await;

        let message = peer_incoming.try_recv().expect("rebroadcast");
        assert!(matches!(
            message.body,
            ControlBody::AddressReservation {
                state: ReservationState::Offered,
                assigned,
                ..
            } if assigned == ip("10.77.0.2")
        ));
        assert!(
            !load_book(&path)
                .find_local(ip("10.77.0.2"))
                .expect("entry")
                .pending_broadcast,
            "the marker is cleared only after a successful broadcast"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Ticket 035: a root engine must be able to read and broadcast a
    /// reservation written by the (non-root) caller, restoring that caller's
    /// ownership when it rewrites the file. Root-only because it chowns a
    /// temporary file to a different uid; skipped (never faked) otherwise.
    #[tokio::test]
    async fn root_engine_reads_and_broadcasts_a_user_owned_offline_reservation() {
        if unsafe { libc::geteuid() } != 0 {
            eprintln!(
                "SKIP root_engine_reads_and_broadcasts_a_user_owned_offline_reservation: requires root"
            );
            return;
        }
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::fs::PermissionsExt;

        let dir = unique_dir("root-owned-reservation");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &[]);
        seed_config_file(&path, &config);
        let book_path = reservation_path_for(&path);
        let mut book = ReservationBook::new();
        book.merge(
            Reservation::new(
                ip("10.77.0.1"),
                ip("10.77.0.2"),
                [5; crate::reservation::NONCE_LEN].into(),
                ReservationState::Offered,
                true,
                1,
                0,
            )
            .with_pending_broadcast(true),
        );
        book.save(&book_path, None).expect("save as root");
        let user_owner = Owner {
            uid: 65534,
            gid: 65534,
        };
        std::fs::set_permissions(&book_path, std::fs::Permissions::from_mode(0o600))
            .expect("set file mode");
        let c_path =
            std::ffi::CString::new(book_path.as_os_str().as_bytes()).expect("path has no NUL");
        assert_eq!(
            unsafe { libc::chown(c_path.as_ptr(), user_owner.uid, user_owner.gid) },
            0,
            "chown reservation file to the simulated caller"
        );

        let (mut actor, _events) = bare_actor_with_path(config, &path);
        actor.owner = Some(user_owner);
        let net = Arc::new(MockNet::default());
        let peer = ip("10.77.0.3");
        let peer_side = MockControlTransport::new(Arc::clone(&net), peer, ip("10.77.0.1"));
        let mut peer_incoming = peer_side.take_incoming().expect("peer receiver");
        actor.controls.insert(
            peer,
            MockControlTransport::new(Arc::clone(&net), ip("10.77.0.1"), peer),
        );

        actor.rebroadcast_pending_reservations().await;

        let message = peer_incoming.try_recv().expect("broadcast");
        assert!(matches!(
            message.body,
            ControlBody::AddressReservation {
                assigned,
                state: ReservationState::Offered,
                ..
            } if assigned == ip("10.77.0.2")
        ));
        let metadata = std::fs::metadata(&book_path).expect("metadata");
        assert_eq!(
            (metadata.uid(), metadata.gid()),
            (user_owner.uid, user_owner.gid),
            "the root engine must hand the file back to the caller"
        );
        assert!(
            !load_book(&path)
                .find_local(ip("10.77.0.2"))
                .expect("entry")
                .pending_broadcast
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Ticket 035: when the engine cannot rewrite a reservation file it must
    /// keep the pending marker (and re-read the file as still pending) instead
    /// of falsely claiming the broadcast was persisted. Skipped as root, where
    /// a read-only directory cannot block the write.
    #[tokio::test]
    async fn engine_keeps_the_pending_marker_when_the_reservation_file_is_not_writable() {
        if unsafe { libc::geteuid() } == 0 {
            eprintln!(
                "SKIP engine_keeps_the_pending_marker_when_the_reservation_file_is_not_writable: running as root"
            );
            return;
        }
        let dir = unique_dir("unwritable-reservation");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &[]);
        seed_config_file(&path, &config);
        let book_path = reservation_path_for(&path);
        let mut book = ReservationBook::new();
        book.merge(
            Reservation::new(
                ip("10.77.0.1"),
                ip("10.77.0.2"),
                [5; crate::reservation::NONCE_LEN].into(),
                ReservationState::Offered,
                true,
                1,
                0,
            )
            .with_pending_broadcast(true),
        );
        book.save(&book_path, None).expect("seed reservation");

        let (mut actor, _events) = bare_actor_with_path(config, &path);
        let net = Arc::new(MockNet::default());
        let peer = ip("10.77.0.3");
        let peer_side = MockControlTransport::new(Arc::clone(&net), peer, ip("10.77.0.1"));
        let mut peer_incoming = peer_side.take_incoming().expect("peer receiver");
        actor.controls.insert(
            peer,
            MockControlTransport::new(Arc::clone(&net), ip("10.77.0.1"), peer),
        );

        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500))
            .expect("make directory read-only");
        actor.rebroadcast_pending_reservations().await;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("restore directory mode");

        assert!(
            peer_incoming.try_recv().is_ok(),
            "the broadcast itself worked"
        );
        assert!(
            actor
                .reservations
                .find_local(ip("10.77.0.2"))
                .expect("entry")
                .pending_broadcast,
            "a failed marker write must keep the in-memory marker"
        );
        assert!(
            load_book(&path)
                .find_local(ip("10.77.0.2"))
                .expect("entry")
                .pending_broadcast,
            "the on-disk file must still say pending"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_pending_offline_reservation_already_committed_as_a_peer_is_reconciled_on_startup() {
        let dir = unique_dir("pending-peer-committed");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &["10.77.0.2"]);
        seed_config_file(&path, &config);
        // Crash window: the address was committed to the peer table but the
        // pending marker was never cleared. On restart the committed peer must
        // win; the stale reservation is removed instead of asking the operator
        // to cancel a real member's address (SPEC §8.1, ticket 035).
        let mut book = ReservationBook::new();
        book.merge(
            Reservation::new(
                ip("10.77.0.1"),
                ip("10.77.0.2"),
                [5; crate::reservation::NONCE_LEN].into(),
                ReservationState::Offered,
                true,
                1,
                0,
            )
            .with_pending_broadcast(true),
        );
        book.save(&reservation_path_for(&path), None)
            .expect("persist offline reservation");

        let (mut actor, _events) = bare_actor_with_path(config, &path);
        actor.prune_persisted();
        actor.detect_pending_broadcast_conflicts();

        assert!(
            actor.reservations.find_local(ip("10.77.0.2")).is_none(),
            "the committed peer replaces the pending reservation"
        );
        assert!(
            actor.reservation_error.is_none(),
            "a committed member must not be reported as a conflict: {:?}",
            actor.reservation_error
        );
        assert!(
            load_book(&path).find_local(ip("10.77.0.2")).is_none(),
            "the reconciled removal is persisted"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_pending_offline_reservation_conflicting_with_another_reservation_fails_closed() {
        let dir = unique_dir("pending-reservation-conflict");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &[]);
        seed_config_file(&path, &config);
        std::fs::write(
            reservation_path_for(&path),
            r#"
[[reservation]]
inviter = "10.77.0.1"
assigned = "10.77.0.3"
nonce = "AAAAAAAAAAA"
state = "offered"
owner = true
epoch = 1
updated_at = 1
pending_broadcast = true

[[reservation]]
inviter = "10.77.0.2"
assigned = "10.77.0.3"
nonce = "AQEBAQEBAQE"
state = "offered"
owner = false
epoch = 1
updated_at = 1
"#,
        )
        .expect("seed conflicting reservations");

        for mode in [ReserveMode::New, ReserveMode::At(ip("10.77.0.4"))] {
            assert!(crate::config_stage::reserve_offline(&path, None, mode).is_err());
        }
        assert_eq!(load_book(&path).entries().len(), 2);
        let (mut actor, _events) = bare_actor_with_path(config, &path);
        actor.detect_pending_broadcast_conflicts();

        let message = actor.reservation_error.clone().expect("conflict error");
        assert!(message.contains("10.77.0.3"), "{message}");
        assert!(message.contains("reserve cancel"), "{message}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_pending_offline_reservation_conflicting_with_a_synced_roster_fails_closed() {
        let dir = unique_dir("pending-roster-conflict");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &[]);
        seed_config_file(&path, &config);
        let mut book = ReservationBook::new();
        book.merge(
            Reservation::new(
                ip("10.77.0.1"),
                ip("10.77.0.2"),
                [5; crate::reservation::NONCE_LEN].into(),
                ReservationState::Offered,
                true,
                1,
                0,
            )
            .with_pending_broadcast(true),
        );
        book.save(&reservation_path_for(&path), None)
            .expect("persist offline reservation");

        let (mut actor, _events) = bare_actor_with_path(config, &path);
        actor.prune_persisted();
        // A synced roster names .2 as a member even though the local peer table
        // has not persisted it yet; it still counts as committed (ticket 035).
        actor.rosters.insert(
            ip("10.77.0.3"),
            vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.3")],
        );
        actor.detect_pending_broadcast_conflicts();

        let message = actor.reservation_error.clone().expect("conflict error");
        assert!(message.contains("10.77.0.2"), "{message}");
        assert!(message.contains("reserve cancel"), "{message}");
        assert!(
            actor.reservations.find_local(ip("10.77.0.2")).is_some(),
            "the roster conflict must not be silently pruned"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_creator_with_a_peer_reserves_online_after_the_sync_gate() {
        let dir = unique_dir("creator-online");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.1", &["10.77.0.2"]);
        seed_config_file(&path, &config);
        let (mut actor, _events) = bare_actor_with_path(config, &path);
        let net = Arc::new(MockNet::default());
        let peer = ip("10.77.0.2");
        actor.controls.insert(
            peer,
            MockControlTransport::new(Arc::clone(&net), ip("10.77.0.1"), peer),
        );
        actor.rosters.insert(peer, vec![ip("10.77.0.1"), peer]);
        actor.reservations_synced = true;

        let (entry, _credential) = actor
            .reserve_inner(ReserveMode::Bare)
            .await
            .expect("online reserve");

        assert_eq!(
            entry.assigned,
            ip("10.77.0.3"),
            "the persisted peer keeps .2 occupied"
        );
        assert_eq!(
            load_book(&path)
                .find_local(ip("10.77.0.3"))
                .expect("persisted")
                .state,
            ReservationState::Offered
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_reservation_readback_failure_reconciles_memory_from_disk() {
        let dir = unique_dir("reservation-readback-reconcile");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let (mut actor, _events) = bare_actor_with_path(creator_config(), &path);

        crate::config_store::inject_readback_failure();
        let error = actor
            .reserve_inner(ReserveMode::Bare)
            .await
            .expect_err("injected read-back failure is reported");
        assert!(
            matches!(error, NetError::Config(ConfigError::ReservationStore(_))),
            "{error:?}"
        );

        // The rename already happened: memory must match the file so the
        // allocator cannot hand `.2` out a second time.
        let on_disk = load_book(&path);
        assert_eq!(actor.reservations, on_disk);
        assert_eq!(
            on_disk
                .find_local(ip("10.77.0.2"))
                .expect("offered entry landed on disk")
                .state,
            ReservationState::Offered
        );
        assert_eq!(
            actor.allocate_reservation_address().expect("allocate"),
            ip("10.77.0.3"),
            "the reconciled `.2` must be skipped"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn a_failed_reservation_write_hands_out_nothing() {
        let dir = unique_dir("reservation-write-fail");
        let path = dir.join("config.toml");
        seed_config_file(&path, &creator_config());
        let (mut actor, _events) = bare_actor_with_path(creator_config(), &path);

        crate::reservation::inject_write_failure();
        let error = actor
            .reserve_inner(ReserveMode::Bare)
            .await
            .expect_err("a failed write must fail closed");

        assert!(
            matches!(error, NetError::Config(ConfigError::ReservationStore(_))),
            "{error:?}"
        );
        assert!(
            !reservation_path_for(&path).exists(),
            "the failed write must not create a file"
        );
        assert!(
            actor.reservations.find_local(ip("10.77.0.2")).is_none(),
            "nothing is handed out when the reservation cannot be persisted"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn forget_removes_the_active_remote_entry_not_an_old_tombstone() {
        let dir = unique_dir("forget-new-nonce");
        let path = dir.join("config.toml");
        let config = test_config("10.77.0.2", &["10.77.0.1"]);
        let (mut actor, _events) = bare_actor_with_path(config, &path);

        for (nonce_byte, state, epoch) in [
            (1u8, ReservationState::Released, 1u64),
            (2, ReservationState::Offered, 2),
        ] {
            let message = remote_reservation_message(
                ip("10.77.0.2"),
                ip("10.77.0.1"),
                ip("10.77.0.3"),
                nonce_byte,
                state,
                epoch,
                0,
            );
            actor
                .handle_address_reservation(ip("10.77.0.1"), message)
                .await;
        }
        assert_eq!(
            actor
                .reservations
                .find_active_remote(ip("10.77.0.1"), ip("10.77.0.3"))
                .expect("active entry")
                .nonce,
            [2; crate::reservation::NONCE_LEN].into()
        );

        let (reply, response) = oneshot::channel();
        actor.handle_reserve_forget(ip("10.77.0.1"), ip("10.77.0.3"), reply);
        let outcome = response.await.expect("forget reply");
        assert!(outcome.error.is_none(), "{:?}", outcome.error);

        assert!(actor
            .reservations
            .find_active_remote(ip("10.77.0.1"), ip("10.77.0.3"))
            .is_none());
        assert_eq!(
            actor
                .reservations
                .find_remote(
                    ip("10.77.0.1"),
                    ip("10.77.0.3"),
                    [1; crate::reservation::NONCE_LEN].into(),
                )
                .expect("the old tombstone survives")
                .state,
            ReservationState::Released
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pair_offer_uses_the_invite_roster_even_if_the_address_book_changed() {
        let creator = ip("10.77.0.1");
        let target = ip("10.77.0.3");
        let invite_roster = vec![creator, ip("10.77.0.2"), target];
        let invite = encode_invite_v2("raw-invite", creator, target, &invite_roster);
        // After the INVITE was generated, a roster merge added `.4` locally.
        let changed_book = vec![creator, ip("10.77.0.2"), target, ip("10.77.0.4")];

        assert_eq!(
            Actor::offer_roster(&invite, changed_book.clone()),
            invite_roster,
            "the offer roster must equal the roster the target decodes from the INVITE"
        );

        // Legacy INVITEs have no roster, so the current book is the fallback.
        let legacy = crate::pairing::encode_pairing_text("sdk-invite", creator);
        assert_eq!(
            Actor::offer_roster(&legacy, changed_book.clone()),
            changed_book
        );
    }

    #[tokio::test]
    async fn replayed_control_messages_are_counted_as_replays_not_rejected() {
        let self_ip = ip("10.77.0.1");
        let peer = ip("10.77.0.2");
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let roster = ControlMessage::new(
            "replay-me",
            peer,
            self_ip,
            ControlBody::Roster {
                members: vec![peer, self_ip],
                epoch: 1,
                names: BTreeMap::new(),
                directory: Vec::new(),
                creator: None,
                invite_open: true,
                removals: Vec::new(),
            },
        );

        actor.handle_control(peer, roster.clone()).await;
        assert_eq!(actor.intro_stats.replays, 0);
        actor.handle_control(peer, roster).await;

        assert_eq!(
            actor.intro_stats.replays, 1,
            "a duplicate (from, msg_id) is a replay, not a rejection"
        );
        assert_eq!(actor.intro_stats.rejected, 0);
    }

    #[test]
    fn control_message_ids_carry_a_distinct_component_per_engine_instance() {
        let (mut first, _first_events) = bare_actor(test_config("10.77.0.1", &[]));
        let (mut second, _second_events) = bare_actor(test_config("10.77.0.1", &[]));
        let message = |actor: &mut Actor| {
            actor.next_message(
                ip("10.77.0.2"),
                ControlBody::GoingAway {
                    reason: GoingAwayReason::Shutdown,
                },
            )
        };

        let first_id = message(&mut first);
        let second_id = message(&mut second);
        let instance_of = |message: &ControlMessage| {
            message
                .msg_id
                .split_once('/')
                .expect("msg_id carries the instance after a slash")
                .1
                .rsplit_once('-')
                .expect("msg_id ends with the counter")
                .0
                .to_string()
        };

        assert!(first_id.msg_id.starts_with("10.77.0.1/"), "{first_id:?}");
        assert!(first_id.msg_id.ends_with("-1"), "{first_id:?}");
        assert!(second_id.msg_id.ends_with("-1"), "{second_id:?}");
        assert_ne!(
            instance_of(&first_id),
            instance_of(&second_id),
            "each engine start must use a fresh instance id"
        );
        assert_ne!(first_id.msg_id, second_id.msg_id);
        // The id is still opaque: the protocol version is unchanged.
        assert_eq!(first_id.version, 1);
    }

    #[tokio::test]
    async fn same_counter_from_a_new_sender_instance_is_accepted_and_merged() {
        let self_ip = ip("10.77.0.1");
        let peer = ip("10.77.0.2");
        let newcomer = ip("10.77.0.3");
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let restarted_roster = |instance: &str, epoch: u64| {
            ControlMessage::new(
                format!("10.77.0.2/{instance}-1"),
                peer,
                self_ip,
                ControlBody::Roster {
                    members: vec![self_ip, peer, newcomer],
                    epoch,
                    names: BTreeMap::new(),
                    directory: Vec::new(),
                    creator: None,
                    invite_open: true,
                    removals: Vec::new(),
                },
            )
        };

        actor
            .handle_control(peer, restarted_roster("aaaa", 1))
            .await;
        assert_eq!(actor.intro_stats.replays, 0);
        // Counter reset (both id suffixes are `-1`) but a new instance: accept.
        actor
            .handle_control(peer, restarted_roster("bbbb", 2))
            .await;
        assert_eq!(
            actor.intro_stats.replays, 0,
            "a new sender instance with a reset counter is not a replay"
        );
        assert!(
            actor
                .config
                .peers
                .iter()
                .any(|known| known.virtual_ip == newcomer),
            "the restarted roster must be merged"
        );

        // The same instance resending the same id is still a replay.
        actor
            .handle_control(peer, restarted_roster("bbbb", 2))
            .await;
        assert_eq!(actor.intro_stats.replays, 1);
    }

    #[tokio::test]
    async fn a_new_authenticated_control_channel_clears_that_peers_replay_history() {
        let self_ip = ip("10.77.0.1");
        let peer = ip("10.77.0.2");
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let roster = ControlMessage::new(
            "10.77.0.2/aaaa-1",
            peer,
            self_ip,
            ControlBody::Roster {
                members: vec![self_ip, peer],
                epoch: 1,
                names: BTreeMap::new(),
                directory: Vec::new(),
                creator: None,
                invite_open: true,
                removals: Vec::new(),
            },
        );

        actor.handle_control(peer, roster.clone()).await;
        actor.handle_control(peer, roster.clone()).await;
        assert_eq!(actor.intro_stats.replays, 1);

        // A fresh authenticated channel makes the defensive cleanup forget the
        // old channel's ids; this complements, and does not replace, the
        // instance-unique msg_id.
        let net = Arc::new(MockNet::default());
        actor.attach_control(peer, MockControlTransport::new(net, peer, self_ip));
        actor.handle_control(peer, roster).await;
        assert_eq!(
            actor.intro_stats.replays, 1,
            "old ids from the previous channel are forgotten"
        );
    }

    #[tokio::test]
    async fn restarted_sender_with_a_reset_counter_still_produces_peer_left() {
        let self_ip = ip("10.77.0.1");
        let peer = ip("10.77.0.2");
        let newcomer = ip("10.77.0.3");
        let (mut actor, mut events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));

        // First session: the peer is connected, then leaves gracefully.
        actor.sessions.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Connected,
                ..PeerRecord::idle()
            },
        );

        // First session: instance "aaaa", Roster at counter 1, leave at 2.
        actor
            .handle_control(
                peer,
                ControlMessage::new(
                    "10.77.0.2/aaaa-1",
                    peer,
                    self_ip,
                    ControlBody::Roster {
                        members: vec![self_ip, peer],
                        epoch: 1,
                        names: BTreeMap::new(),
                        directory: Vec::new(),
                        creator: None,
                        invite_open: true,
                        removals: Vec::new(),
                    },
                ),
            )
            .await;
        actor
            .handle_control(
                peer,
                ControlMessage::new(
                    "10.77.0.2/aaaa-2",
                    peer,
                    self_ip,
                    ControlBody::GoingAway {
                        reason: GoingAwayReason::Shutdown,
                    },
                ),
            )
            .await;
        assert!(matches!(
            events.try_recv(),
            Ok(Event::PeerLeft { peer: left, .. }) if left == peer
        ));

        // The sender restarted: reconnect on a new authenticated channel with a
        // fresh instance id and the counter back at 1.
        actor.sessions.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Connected,
                ..PeerRecord::idle()
            },
        );
        let net = Arc::new(MockNet::default());
        actor.attach_control(peer, MockControlTransport::new(net, peer, self_ip));
        actor
            .handle_control(
                peer,
                ControlMessage::new(
                    "10.77.0.2/bbbb-1",
                    peer,
                    self_ip,
                    ControlBody::Roster {
                        members: vec![self_ip, peer, newcomer],
                        epoch: 2,
                        names: BTreeMap::new(),
                        directory: Vec::new(),
                        creator: None,
                        invite_open: true,
                        removals: Vec::new(),
                    },
                ),
            )
            .await;
        assert!(
            actor
                .config
                .peers
                .iter()
                .any(|known| known.virtual_ip == newcomer),
            "the restarted roster must be merged, not treated as a replay"
        );

        actor
            .handle_control(
                peer,
                ControlMessage::new(
                    "10.77.0.2/bbbb-2",
                    peer,
                    self_ip,
                    ControlBody::GoingAway {
                        reason: GoingAwayReason::Shutdown,
                    },
                ),
            )
            .await;
        let peer_left = std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, Event::PeerLeft { peer: left, .. } if left == peer));
        assert!(peer_left, "the restarted GoingAway must close the session");
        assert_eq!(
            actor.intro_stats.replays, 0,
            "no legitimate restart message may be dropped as a replay"
        );
    }

    #[tokio::test]
    async fn no_path_reject_from_the_introducer_fails_the_matching_introduction() {
        let self_ip = ip("10.77.0.1");
        let target = ip("10.77.0.2");
        let introducer = ip("10.77.0.3");
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        actor.introductions.insert(
            target,
            IntroSession::Creator {
                target,
                introducer,
                session_id: "s-nopath".to_string(),
            },
        );
        actor.introduced_by.insert(target, introducer);
        {
            let record = actor
                .sessions
                .records
                .entry(target)
                .or_insert_with(PeerRecord::idle);
            record.state = SessionState::Pairing;
            record.origin = PairingOrigin::Introduced;
            record.introduced_by = Some(introducer);
        }

        // `forward_control` has no path to the target, so the reject's author
        // is the introducer, not the target. Correlation must use the channel
        // and session id, not `message.from`.
        let reject = ControlMessage::new(
            "reject-nopath",
            introducer,
            self_ip,
            ControlBody::PairReject {
                session_id: "s-nopath".to_string(),
                reason: "introducer has no path to the target".to_string(),
            },
        );
        actor.handle_pair_reject(introducer, reject, "no path".to_string());

        assert!(!actor.introductions.contains_key(&target));
        assert_eq!(actor.intro_stats.failed, 1);
        assert_eq!(
            actor.sessions.state(target),
            SessionState::Failed,
            "the creator must not stay stuck in Pairing"
        );

        // A reject for a different session on the same channel is ignored.
        actor.introductions.insert(
            target,
            IntroSession::Creator {
                target,
                introducer,
                session_id: "s-current".to_string(),
            },
        );
        actor.intro_stats.rejected = 0;
        let stale = ControlMessage::new(
            "reject-stale",
            introducer,
            self_ip,
            ControlBody::PairReject {
                session_id: "s-old".to_string(),
                reason: "stale".to_string(),
            },
        );
        actor.handle_pair_reject(introducer, stale, "stale".to_string());
        assert!(actor.introductions.contains_key(&target));
        assert_eq!(actor.intro_stats.rejected, 1);
    }

    #[tokio::test]
    async fn introduced_pairing_failure_fails_the_introduction_and_allows_retry() {
        let target = ip("10.77.0.2");
        let introducer = ip("10.77.0.3");
        let (mut actor, mut events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        actor.introductions.insert(
            target,
            IntroSession::Creator {
                target,
                introducer,
                session_id: "session-failure".to_string(),
            },
        );
        actor.introduced_by.insert(target, introducer);
        actor.intro_attempts.insert(target, 1);
        {
            let record = actor
                .sessions
                .records
                .entry(target)
                .or_insert_with(PeerRecord::idle);
            record.state = SessionState::Pairing;
            record.origin = PairingOrigin::Introduced;
            record.introduced_by = Some(introducer);
            record.pairing_id = 1;
        }

        // Failure is driven by a control message, not by an application-level
        // 120 s pairing step timeout.
        let reject = ControlMessage::new(
            "reject-failure",
            introducer,
            target,
            ControlBody::PairReject {
                session_id: "session-failure".to_string(),
                reason: "test rejection".to_string(),
            },
        );
        actor.handle_pair_reject(introducer, reject, "test rejection".to_string());

        let mut failed = None;
        let mut peer_state = None;
        while let Ok(event) = events.try_recv() {
            match event {
                Event::IntroductionFailed {
                    peer,
                    introducer,
                    session_id,
                    ..
                } => failed = Some((peer, introducer, session_id)),
                Event::PeerState { peer, state } => peer_state = Some((peer, state)),
                _ => {}
            }
        }
        assert_eq!(
            failed,
            Some((target, introducer, "session-failure".to_string())),
            "the failure must surface an IntroductionFailed with its session id"
        );
        assert_eq!(
            peer_state,
            Some((target, SessionState::Failed)),
            "the peer state must be published as Failed to the UI"
        );

        let record = actor.sessions.records.get(&target).expect("record");
        assert_eq!(record.state, SessionState::Failed);
        assert_eq!(record.origin, PairingOrigin::Introduced);
        assert_eq!(record.introduced_by, Some(introducer));
        assert!(!actor.introductions.contains_key(&target));
        assert_eq!(
            actor.intro_attempts.get(&target),
            Some(&1),
            "fail_introduction must not count the attempt a second time"
        );
        assert_eq!(actor.intro_stats.failed, 1);
        assert!(
            actor.intro_next_at.contains_key(&target),
            "a backoff must be scheduled"
        );
        assert!(actor.intro_attempts[&target] < MAX_INTRODUCTIONS);

        // The deterministic creator may retry after the backoff, and the failed
        // introduced session is a retryable state.
        assert!(is_deterministic_creator(actor.config.virtual_ip, target));
        assert!(matches!(record.state, SessionState::Failed));
    }

    #[tokio::test]
    async fn failed_introduced_offer_leaves_no_orphan_peers() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.5"]));
        let dir = unique_dir("offer-no-orphan");
        let path = dir.join("config.toml");
        let b_config = test_config("10.77.0.5", &["10.77.0.1"]);
        seed_config_file(&path, &b_config);
        let b = spawn_node_persistent(&net, b_config, &path);
        manual_pair(&a, &b).await;

        let creator = ip("10.77.0.3");
        let extra = ip("10.77.0.4");
        let roster = vec![creator, extra, a.ip, b.ip];
        let invite = encode_invite_v2("offered-invite", creator, b.ip, &roster);
        let message = ControlMessage::new(
            "offer-no-orphan-1",
            creator,
            b.ip,
            ControlBody::PairOffer {
                session_id: "s-no-orphan".to_string(),
                invite,
                roster,
                creator_id: String::new(),
                target_id: String::new(),
            },
        );
        let sender = net
            .mailboxes
            .lock()
            .expect("mock mailbox lock")
            .get(&(b.ip, a.ip))
            .cloned()
            .expect("B has a control mailbox for A");
        sender.send(message).await.expect("inject offer");
        wait_until("the introduced offer to start", {
            let handle = b.handle.clone();
            move || {
                let handle = handle.clone();
                Box::pin(async move { status_of_handle(&handle).await.introduction.started >= 1 })
            }
        })
        .await;

        // Explicitly fail the introduced session with a control rejection;
        // ticket 031 has no application-level pairing timeout to rely on.
        let reject = ControlMessage::new(
            "reject-no-orphan-1",
            a.ip,
            b.ip,
            ControlBody::PairReject {
                session_id: "s-no-orphan".to_string(),
                reason: "test rejection".to_string(),
            },
        );
        sender.send(reject).await.expect("inject reject");

        wait_until("the introduced offer to fail", {
            let handle = b.handle.clone();
            move || {
                let handle = handle.clone();
                Box::pin(async move { status_of_handle(&handle).await.introduction.failed >= 1 })
            }
        })
        .await;

        let saved = crate::config::load_config(&path).expect("load after failure");
        assert_eq!(saved.peers.len(), 1, "only the manual peer may persist");
        assert_eq!(saved.peers[0].virtual_ip, a.ip);
        let status = status_of(&b).await;
        assert!(
            status.reservations.is_empty(),
            "a failed introduction must not leave a reservation"
        );

        for node in [&a, &b] {
            node.handle.shutdown().await;
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn introduced_pairing_persists_the_roster_only_after_it_connects() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.3", "10.77.0.5"]));
        let dir = unique_dir("offer-persist");
        let path = dir.join("config.toml");
        let b_config = test_config("10.77.0.5", &["10.77.0.1"]);
        seed_config_file(&path, &b_config);
        let b = spawn_node_persistent(&net, b_config, &path);
        // C knows `.4`, but neither A nor B does. The introduced offer is the
        // only way `.4` can reach B, and it must arrive only after success.
        let extra = ip("10.77.0.4");
        let c = spawn_node(
            &net,
            test_config("10.77.0.3", &["10.77.0.1", "10.77.0.5", "10.77.0.4"]),
        );

        // B learns C from A's roster during the manual pairing, but `.4` stays
        // unknown to both A and B until the introduced pairing commits.
        manual_pair(&a, &b).await;
        manual_pair(&a, &c).await;

        // C (`.3`, the smaller address) introduces itself to B through A.
        wait_connected(&b, c.ip).await;
        wait_connected(&c, b.ip).await;

        let saved = wait_for_persisted_peers(&path, 3).await;
        let mut peers: Vec<VirtualIp> = saved.peers.iter().map(|peer| peer.virtual_ip).collect();
        peers.sort();
        assert_eq!(
            peers,
            vec![a.ip, c.ip, extra],
            "B persists the introduced creator and the roster's extra member"
        );
        let status = status_of(&b).await;
        assert!(
            status.peers.iter().any(|peer| peer.peer == extra),
            "the previously unknown roster member is registered after success"
        );
        assert!(status.reservations.is_empty());

        for node in [&a, &b, &c] {
            node.handle.shutdown().await;
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn introducer_without_a_path_rejects_and_the_creator_recovers() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.2"]));
        let b = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1", "10.77.0.3"]));
        manual_pair(&a, &b).await;

        // B asks A to introduce C, but A has no authenticated link to C. The
        // no-path PairReject is authored by A, so B must correlate it by
        // channel + session id and fail the introduction instead of hanging.
        wait_until("B records the failed introduction", {
            let handle = b.handle.clone();
            move || {
                let handle = handle.clone();
                Box::pin(async move {
                    let status = status_of_handle(&handle).await;
                    status.introduction.failed >= 1
                        && !status.peers.iter().any(|peer| {
                            peer.peer == ip("10.77.0.3") && peer.state == SessionState::Pairing
                        })
                })
            }
        })
        .await;

        let status = status_of(&b).await;
        let c_peer = status
            .peers
            .iter()
            .find(|peer| peer.peer == ip("10.77.0.3"))
            .expect("C stays configured");
        assert_eq!(c_peer.state, SessionState::Failed);

        for node in [&a, &b] {
            node.handle.shutdown().await;
        }
    }

    #[tokio::test]
    async fn introduced_pairing_skips_a_connected_peer_and_never_duplicates_it() {
        let net = Arc::new(MockNet::default());
        let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.2"]));
        let b = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1"]));

        manual_pair(&a, &b).await;
        // Give the post-connect roster/evaluation a chance to run.
        tokio::time::sleep(Duration::from_millis(150)).await;

        let status = status_of(&a).await;
        assert_eq!(status.peers.len(), 1, "no duplicate address-book entry");
        assert_eq!(status.peers[0].state, SessionState::Connected);
        assert_eq!(status.peers[0].origin, PairingOrigin::Manual);
        assert_eq!(status.introduction.started, 0);
        assert_eq!(status.introduction.succeeded, 0);

        for node in [&a, &b] {
            node.handle.shutdown().await;
        }
    }

    // ---- Graceful leave notices (ticket 040) ------------------------------

    mod going_away {
        use super::*;
        use crate::introduction::{ControlSendError, ControlStats};

        type SentLog = Arc<std::sync::Mutex<Vec<ControlMessage>>>;

        #[derive(Clone, Copy)]
        enum SendBehavior {
            Ok,
            Fail,
            Hang,
        }

        struct RecordingControl {
            sent: SentLog,
            behavior: SendBehavior,
        }

        impl RecordingControl {
            fn new(behavior: SendBehavior) -> (Arc<Self>, SentLog) {
                let sent: SentLog = Arc::new(std::sync::Mutex::new(Vec::new()));
                (
                    Arc::new(Self {
                        sent: Arc::clone(&sent),
                        behavior,
                    }),
                    sent,
                )
            }
        }

        #[async_trait]
        impl ControlTransport for RecordingControl {
            async fn send_control(&self, message: &ControlMessage) -> Result<(), ControlSendError> {
                match self.behavior {
                    SendBehavior::Ok => {
                        self.sent
                            .lock()
                            .expect("sent log lock")
                            .push(message.clone());
                        Ok(())
                    }
                    SendBehavior::Fail => Err(ControlSendError::Closed),
                    SendBehavior::Hang => {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        Ok(())
                    }
                }
            }

            fn take_incoming(&self) -> Option<mpsc::Receiver<ControlMessage>> {
                None
            }

            fn stats(&self) -> ControlStats {
                ControlStats::default()
            }
        }

        /// Install a connected session plus a recording control channel.
        fn add_connected(actor: &mut Actor, peer: VirtualIp, behavior: SendBehavior) -> SentLog {
            actor.sessions.records.insert(
                peer,
                PeerRecord {
                    state: SessionState::Connected,
                    ..PeerRecord::idle()
                },
            );
            let (control, sent) = RecordingControl::new(behavior);
            actor.controls.insert(peer, control);
            sent
        }

        fn sent_messages(sent: &SentLog) -> Vec<ControlMessage> {
            sent.lock().expect("sent log lock").clone()
        }

        fn assert_single_notice(
            sent: &SentLog,
            from: VirtualIp,
            to: VirtualIp,
            reason: GoingAwayReason,
        ) {
            let messages = sent_messages(sent);
            assert_eq!(
                messages.len(),
                1,
                "expected exactly one notice: {messages:?}"
            );
            assert_eq!(messages[0].from, from);
            assert_eq!(messages[0].to, to);
            assert_eq!(messages[0].body, ControlBody::GoingAway { reason });
        }

        async fn disconnect(actor: &mut Actor, peer: VirtualIp) -> CommandOutcome {
            let (reply, outcome) = oneshot::channel();
            actor.handle_disconnect(peer, reply).await;
            outcome.await.expect("disconnect replies")
        }

        async fn disconnect_all(actor: &mut Actor) -> CommandOutcome {
            let (reply, outcome) = oneshot::channel();
            actor.handle_disconnect_all(reply).await;
            outcome.await.expect("disconnect --all replies")
        }

        #[tokio::test]
        async fn shutdown_notifies_every_connected_peer_with_shutdown() {
            let (mut actor, _events) =
                bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
            let logs: Vec<(VirtualIp, SentLog)> = ["10.77.0.2", "10.77.0.3"]
                .into_iter()
                .map(|address| {
                    let peer = ip(address);
                    let sent = add_connected(&mut actor, peer, SendBehavior::Ok);
                    (peer, sent)
                })
                .collect();

            actor.shutdown_engine().await;

            assert_eq!(actor.engine, EngineState::Stopped);
            for (peer, sent) in logs {
                assert_single_notice(&sent, ip("10.77.0.1"), peer, GoingAwayReason::Shutdown);
            }
            assert!(actor.controls.is_empty());
        }

        #[tokio::test]
        async fn disconnect_notifies_only_that_peer_with_disconnect() {
            let (mut actor, _events) =
                bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
            let target = ip("10.77.0.2");
            let other = ip("10.77.0.3");
            let target_log = add_connected(&mut actor, target, SendBehavior::Ok);
            let other_log = add_connected(&mut actor, other, SendBehavior::Ok);

            let outcome = disconnect(&mut actor, target).await;

            assert!(outcome.error.is_none(), "{:?}", outcome.error);
            assert_single_notice(
                &target_log,
                ip("10.77.0.1"),
                target,
                GoingAwayReason::Disconnect,
            );
            assert!(
                sent_messages(&other_log).is_empty(),
                "a single disconnect must not notify other peers"
            );
            assert_eq!(actor.sessions.state(target), SessionState::Closed);
            assert_eq!(actor.sessions.state(other), SessionState::Connected);
        }

        #[tokio::test]
        async fn disconnect_all_notifies_every_active_peer_with_disconnect() {
            let (mut actor, _events) =
                bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
            let first = ip("10.77.0.2");
            let second = ip("10.77.0.3");
            let first_log = add_connected(&mut actor, first, SendBehavior::Ok);
            let second_log = add_connected(&mut actor, second, SendBehavior::Ok);

            let outcome = disconnect_all(&mut actor).await;

            assert!(outcome.error.is_none(), "{:?}", outcome.error);
            assert_single_notice(
                &first_log,
                ip("10.77.0.1"),
                first,
                GoingAwayReason::Disconnect,
            );
            assert_single_notice(
                &second_log,
                ip("10.77.0.1"),
                second,
                GoingAwayReason::Disconnect,
            );
            assert_eq!(actor.sessions.state(first), SessionState::Closed);
            assert_eq!(actor.sessions.state(second), SessionState::Closed);
        }

        #[tokio::test]
        async fn a_failed_notice_never_blocks_the_disconnect() {
            let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
            let peer = ip("10.77.0.2");
            let sent = add_connected(&mut actor, peer, SendBehavior::Fail);

            let outcome = disconnect(&mut actor, peer).await;

            assert!(
                outcome.error.is_none(),
                "a best-effort notice failure must not fail the disconnect: {:?}",
                outcome.error
            );
            assert_eq!(actor.sessions.state(peer), SessionState::Closed);
            assert!(sent_messages(&sent).is_empty(), "nothing was delivered");
        }

        #[tokio::test]
        async fn a_hanging_notice_is_bounded_and_never_blocks_shutdown() {
            let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
            let peer = ip("10.77.0.2");
            add_connected(&mut actor, peer, SendBehavior::Hang);

            // The per-peer cap is 500 ms; allow generous slack but far below
            // the 60 s the fake channel would otherwise wait.
            tokio::time::timeout(Duration::from_secs(3), actor.shutdown_engine())
                .await
                .expect("shutdown must not wait on a hung control channel");

            assert_eq!(actor.engine, EngineState::Stopped);
            assert_eq!(actor.sessions.state(peer), SessionState::Closed);
        }

        #[tokio::test]
        async fn engine_detected_graceful_close_marks_remote_left() {
            for peer_state_first in [true, false] {
                let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
                let peer = ip("10.77.0.2");
                add_connected(&mut actor, peer, SendBehavior::Ok);

                // The engine classifies SDK close code 0 as a graceful leave
                // and broadcasts the same `PeerLeft` event as a received
                // `GoingAway` (ticket 045). Either event order must converge.
                let closed = Event::PeerState {
                    peer,
                    state: SessionState::Closed,
                };
                let left = Event::PeerLeft {
                    peer,
                    reason: GoingAwayReason::Shutdown,
                };
                if peer_state_first {
                    actor.observe_engine_event(closed);
                    actor.observe_engine_event(left);
                } else {
                    actor.observe_engine_event(left);
                    actor.observe_engine_event(closed);
                }

                assert_eq!(actor.sessions.state(peer), SessionState::Closed);
                assert_eq!(
                    actor
                        .sessions
                        .records
                        .get(&peer)
                        .and_then(|record| record.remote_left),
                    Some(GoingAwayReason::Shutdown),
                    "the close-code fallback must set remote_left"
                );
            }
        }

        #[tokio::test]
        async fn stale_peer_left_does_not_mark_a_reset_session() {
            let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
            let peer = ip("10.77.0.2");
            add_connected(&mut actor, peer, SendBehavior::Ok);
            if let Some(record) = actor.sessions.get_mut(peer) {
                record.state = SessionState::Pairing;
            }

            // A queued broadcast from the previous session must not leak into
            // the freshly reset pairing record.
            actor.observe_engine_event(Event::PeerLeft {
                peer,
                reason: GoingAwayReason::Shutdown,
            });

            assert_eq!(
                actor
                    .sessions
                    .records
                    .get(&peer)
                    .and_then(|record| record.remote_left),
                None
            );
        }

        #[tokio::test]
        async fn received_going_away_closes_the_session_and_marks_the_reason() {
            for reason in [GoingAwayReason::Shutdown, GoingAwayReason::Disconnect] {
                let (mut actor, mut events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
                let peer = ip("10.77.0.2");
                add_connected(&mut actor, peer, SendBehavior::Ok);
                actor.introductions.insert(
                    peer,
                    IntroSession::Target {
                        creator: peer,
                        introducer: ip("10.77.0.3"),
                        session_id: "s-going-away".to_string(),
                    },
                );
                let config_before = actor.config.clone();

                let message = ControlMessage::new(
                    format!("going-away-{}", reason.as_str()),
                    peer,
                    ip("10.77.0.1"),
                    ControlBody::GoingAway { reason },
                );
                actor.handle_control(peer, message).await;

                assert_eq!(
                    actor.sessions.state(peer),
                    SessionState::Closed,
                    "the session must close immediately ({reason:?})"
                );
                assert_eq!(
                    actor
                        .sessions
                        .records
                        .get(&peer)
                        .and_then(|r| r.remote_left),
                    Some(reason)
                );
                assert!(
                    !actor.controls.contains_key(&peer),
                    "the control channel must be removed"
                );
                assert!(
                    !actor.introductions.contains_key(&peer),
                    "introduction state must be cleared"
                );
                assert_eq!(
                    actor.config, config_before,
                    "a leave notice must not rewrite config/address books"
                );
                assert_eq!(actor.intro_stats.rejected, 0);

                // A later SDK reconnect event cannot revive the session.
                actor.observe_engine_event(Event::PeerState {
                    peer,
                    state: SessionState::Reconnecting,
                });
                assert_eq!(actor.sessions.state(peer), SessionState::Closed);
                assert_eq!(
                    actor
                        .sessions
                        .records
                        .get(&peer)
                        .and_then(|r| r.remote_left),
                    Some(reason)
                );

                // The notice is visible on the event stream.
                let mut saw_peer_left = false;
                while let Ok(event) = events.try_recv() {
                    if let Event::PeerLeft {
                        peer: left,
                        reason: left_reason,
                    } = event
                    {
                        saw_peer_left |= left == peer && left_reason == reason;
                    }
                }
                assert!(saw_peer_left, "Event::PeerLeft was not broadcast");

                // A bare invite is usable again without a manual disconnect.
                assert!(ensure_pairing_allowed(actor.sessions.state(peer)).is_ok());
                assert_eq!(
                    actor.resolve_bare_invite().expect("bare invite resolves"),
                    peer
                );
            }
        }

        #[tokio::test]
        async fn going_away_from_a_forwarding_channel_is_rejected() {
            let (mut actor, _events) =
                bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
            let peer = ip("10.77.0.2");
            let introducer = ip("10.77.0.3");
            add_connected(&mut actor, peer, SendBehavior::Ok);

            let message = ControlMessage::new(
                "going-away-forwarded",
                peer,
                ip("10.77.0.1"),
                ControlBody::GoingAway {
                    reason: GoingAwayReason::Shutdown,
                },
            );
            // `channel_from` is the introducer, not the author: never accept.
            actor.handle_control(introducer, message).await;

            assert_eq!(actor.intro_stats.rejected, 1);
            assert_eq!(actor.sessions.state(peer), SessionState::Connected);
            assert_eq!(
                actor
                    .sessions
                    .records
                    .get(&peer)
                    .and_then(|r| r.remote_left),
                None
            );
        }

        #[tokio::test]
        async fn going_away_for_another_recipient_is_rejected_not_forwarded() {
            let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
            let peer = ip("10.77.0.2");
            add_connected(&mut actor, peer, SendBehavior::Ok);

            let message = ControlMessage::new(
                "going-away-other",
                peer,
                ip("10.77.0.3"),
                ControlBody::GoingAway {
                    reason: GoingAwayReason::Shutdown,
                },
            );
            actor.handle_control(peer, message).await;

            assert_eq!(actor.intro_stats.rejected, 1);
            assert_eq!(actor.sessions.state(peer), SessionState::Connected);
            assert!(actor.intro_stats.forwarded == 0);
        }

        #[tokio::test]
        async fn going_away_from_an_unknown_sender_is_rejected() {
            let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
            let unknown = ip("10.77.0.9");
            let message = ControlMessage::new(
                "going-away-unknown",
                unknown,
                ip("10.77.0.1"),
                ControlBody::GoingAway {
                    reason: GoingAwayReason::Shutdown,
                },
            );
            actor.handle_control(unknown, message).await;

            assert_eq!(actor.intro_stats.rejected, 1);
            assert_eq!(actor.sessions.state(unknown), SessionState::Idle);
        }

        async fn wait_for_remote_left(
            handle: &ActorHandle,
            peer: VirtualIp,
            reason: GoingAwayReason,
        ) {
            let handle = handle.clone();
            wait_until("peer is marked as having left", move || {
                let handle = handle.clone();
                Box::pin(async move {
                    status_of_handle(&handle).await.peers.iter().any(|entry| {
                        entry.peer == peer
                            && entry.state == SessionState::Closed
                            && entry.remote_left == Some(reason)
                    })
                })
            })
            .await;
        }

        #[tokio::test]
        async fn a_graceful_stop_is_received_and_closes_the_peer_session() {
            let net = Arc::new(MockNet::default());
            let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.2"]));
            let b = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1"]));
            manual_pair(&a, &b).await;

            // B exits normally; A must close B's session, not reconnect.
            b.handle.shutdown().await;
            wait_for_remote_left(&a.handle, b.ip, GoingAwayReason::Shutdown).await;

            let status = status_of(&a).await;
            let peer = status.peers.iter().find(|p| p.peer == b.ip).unwrap();
            assert!(
                !peer.control_available,
                "the control channel must be gone after the automatic close"
            );

            // Bare invite is immediately usable; no manual disconnect needed.
            let outcome = a.handle.execute(Command::CreateNewInvite).await;
            assert!(outcome.error.is_none(), "{:?}", outcome.error);
            assert!(
                outcome.events.iter().any(|event| matches!(
                    event,
                    Event::PairingPrompt(PairingPrompt::Invite { .. })
                )),
                "a bare invite must generate a fresh INVITE: {:?}",
                outcome.events
            );

            a.handle.shutdown().await;
        }

        #[tokio::test]
        async fn an_explicit_disconnect_is_received_with_the_disconnect_reason() {
            let net = Arc::new(MockNet::default());
            let a = spawn_node(&net, test_config("10.77.0.1", &["10.77.0.2"]));
            let b = spawn_node(&net, test_config("10.77.0.2", &["10.77.0.1"]));
            manual_pair(&a, &b).await;

            let outcome = a.handle.execute(Command::Disconnect { peer: b.ip }).await;
            assert!(outcome.error.is_none(), "{:?}", outcome.error);

            wait_for_remote_left(&b.handle, a.ip, GoingAwayReason::Disconnect).await;

            // The initiating side cleared any marker (local disconnect).
            let status = status_of(&a).await;
            let peer = status.peers.iter().find(|p| p.peer == b.ip).unwrap();
            assert_eq!(peer.state, SessionState::Closed);
            assert_eq!(peer.remote_left, None);

            a.handle.shutdown().await;
            b.handle.shutdown().await;
        }
    }

    // ---- Explicit invite permission enforcement (ticket 22) ----------------

    #[tokio::test]
    async fn closed_invite_permission_refuses_non_creator_but_allows_creator() {
        let creator = member_id(0x01);
        let member = member_id(0x02);
        let directory = seeded_directory(
            "ticket22-invite-permission",
            &[
                (creator, "10.77.0.1", None),
                (member, "10.77.0.2", Some(creator)),
            ],
        );
        directory
            .set_invite_open(creator, false)
            .expect("creator closes invites");
        // A regular member is refused before any pairing state is created.
        let (mut member_actor, _events) = bare_actor(test_config("10.77.0.2", &["10.77.0.1"]));
        member_actor.member_directory = Some(seeded_directory(
            "ticket22-invite-permission-member",
            &[
                (creator, "10.77.0.1", None),
                (member, "10.77.0.2", Some(creator)),
            ],
        ));
        member_actor
            .member_directory
            .as_ref()
            .expect("directory")
            .set_invite_open(creator, false)
            .expect("close invites");
        member_actor.self_member_id = Some(member);
        let refused = run_bare(
            &mut member_actor,
            Command::Pair {
                peer: ip("10.77.0.1"),
                action: PairAction::CreateInvite,
            },
        )
        .await;
        let error = refused.error.expect("non-creator must be refused");
        assert!(
            matches!(error, NetError::Config(ConfigError::Membership(_))),
            "expected membership refusal, got {error:?}"
        );
        assert_eq!(
            member_actor.sessions.state(ip("10.77.0.1")),
            SessionState::Idle,
            "no pairing may start when the invite permission is closed"
        );
        assert!(refused
            .events
            .iter()
            .all(|event| !matches!(event, Event::PairingPrompt(PairingPrompt::Invite { .. }))));

        // The creator may still invite.
        let (mut creator_actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        creator_actor.member_directory = Some(directory);
        creator_actor.self_member_id = Some(creator);
        let (reply, _outcome) = oneshot::channel();
        creator_actor
            .handle_command(
                Command::Pair {
                    peer: ip("10.77.0.2"),
                    action: PairAction::CreateInvite,
                },
                reply,
            )
            .await;
        assert_eq!(
            creator_actor.sessions.state(ip("10.77.0.2")),
            SessionState::Pairing
        );
    }

    #[tokio::test]
    async fn invite_permission_is_not_enforced_without_identity_context() {
        // v0.1 CLI / tests without identity keep the old address-only behavior.
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let (reply, _outcome) = oneshot::channel();
        actor
            .handle_command(
                Command::Pair {
                    peer: ip("10.77.0.2"),
                    action: PairAction::CreateInvite,
                },
                reply,
            )
            .await;
        assert_eq!(actor.sessions.state(ip("10.77.0.2")), SessionState::Pairing);
    }

    #[tokio::test]
    async fn closed_invite_permission_also_blocks_bare_create_new_invite() {
        // The legacy bare `CreateNewInvite` path also reaches
        // `start_connection_invite` and must be refused for a non-creator.
        let creator = member_id(0x01);
        let member = member_id(0x02);
        let dir = unique_dir("ticket22-bare-invite");
        let path = dir.join("config.toml");
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.2"),
            peers: vec![PeerConfig {
                virtual_ip: ip("10.77.0.1"),
                label: None,
            }],
            ..creator_config()
        };
        seed_config_file(&path, &config);
        let (mut actor, _events) = bare_actor_with_path(config, &path);
        actor.member_directory = Some(member_directory(&dir));
        actor
            .member_directory
            .as_ref()
            .expect("directory")
            .register(creator, ip("10.77.0.1"), None, None)
            .expect("creator");
        actor
            .member_directory
            .as_ref()
            .expect("directory")
            .register(member, ip("10.77.0.2"), None, Some(creator))
            .expect("member");
        actor
            .member_directory
            .as_ref()
            .expect("directory")
            .set_invite_open(creator, false)
            .expect("close invites");
        actor.self_member_id = Some(member);

        let outcome = run_bare(&mut actor, Command::CreateNewInvite).await;
        assert!(
            matches!(
                outcome.error,
                Some(NetError::Config(ConfigError::Membership(_)))
            ),
            "{:?}",
            outcome.error
        );
        assert_eq!(actor.sessions.state(ip("10.77.0.1")), SessionState::Idle);
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- Assisted reachability classification (ticket 24) ------------------

    #[tokio::test]
    async fn assisted_reachability_distinguishes_unreachable_manual_and_no_direct_path() {
        let self_id = member_id(0x01);
        let target_id = member_id(0x03);
        let target = ip("10.77.0.3");
        let b = ip("10.77.0.2");
        let b_id = member_id(0x02);

        // 1. The target identity is unknown to the directory: unreachable,
        // distinct from "no common member" and "no direct path", and the
        // explicit invite is refused with its own UI error.
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.3"]));
        actor.member_directory = Some(seeded_directory(
            "ticket24-unreachable",
            &[(self_id, "10.77.0.1", None)],
        ));
        actor.self_member_id = Some(self_id);
        assert_eq!(
            actor.assisted_reachability(target),
            Some(Reachability::Unreachable)
        );
        let refused = run_bare(
            &mut actor,
            Command::Pair {
                peer: target,
                action: PairAction::CreateInvite,
            },
        )
        .await;
        let error = refused.error.expect("unreachable target must be refused");
        assert!(
            matches!(error, NetError::Transport(TransportError::Unreachable)),
            "{error:?}"
        );
        assert_eq!(error.ui().code, "transport.unreachable");
        assert_eq!(actor.sessions.state(target), SessionState::Idle);

        // 2. The target identity is known but no common member is online:
        // manual exchange, and the old manual INVITE path stays available.
        let directory = seeded_directory(
            "ticket24-manual",
            &[
                (self_id, "10.77.0.1", None),
                (target_id, "10.77.0.3", Some(self_id)),
            ],
        );
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.3"]));
        actor.member_directory = Some(directory);
        actor.self_member_id = Some(self_id);
        assert_eq!(
            actor.assisted_reachability(target),
            Some(Reachability::ManualExchange)
        );
        let (reply, _outcome) = oneshot::channel();
        actor
            .handle_command(
                Command::Pair {
                    peer: target,
                    action: PairAction::CreateInvite,
                },
                reply,
            )
            .await;
        assert_eq!(actor.sessions.state(target), SessionState::Pairing);

        // 3. A common member is online and listed by the target: reachable,
        // then no-direct-path once that coordinator was tried and failed.
        let directory = seeded_directory(
            "ticket24-coordinator",
            &[
                (self_id, "10.77.0.1", None),
                (b_id, "10.77.0.2", Some(self_id)),
                (target_id, "10.77.0.3", Some(self_id)),
            ],
        );
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.1", &["10.77.0.2", "10.77.0.3"]));
        actor.member_directory = Some(directory);
        actor.self_member_id = Some(self_id);
        assert_eq!(
            actor.assisted_reachability(target),
            Some(Reachability::ManualExchange),
            "offline target has no common online member"
        );
        let net = Arc::new(MockNet::default());
        actor
            .controls
            .insert(b, MockControlTransport::new(net, ip("10.77.0.1"), b));
        actor.rosters.insert(target, vec![b]);
        assert!(matches!(
            actor.assisted_reachability(target),
            Some(Reachability::Reachable(_))
        ));
        actor
            .intro_tried_introducers
            .entry(target)
            .or_default()
            .insert(b);
        assert_eq!(
            actor.assisted_reachability(target),
            Some(Reachability::NoDirectPath)
        );
    }

    // ---- Persistent ban (ticket 23) ----------------------------------------

    #[tokio::test]
    async fn ban_persists_by_member_id_across_restart_and_is_cleared_only_explicitly() {
        let dir = unique_dir("ticket23-ban-persist");
        let creator = member_id(0x01);
        let peer_id = member_id(0x02);
        let store = MemberStore::new(&dir);
        store
            .register(&network_id(), creator, ip("10.77.0.1"), None, None)
            .expect("creator");
        store
            .register(&network_id(), peer_id, ip("10.77.0.2"), None, Some(creator))
            .expect("peer");
        let peer = ip("10.77.0.2");

        // First run: the ban is written to the member-keyed IntentStore.
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        actor.member_directory = Some(MemberDirectory::new(&dir, &network_id()).expect("dir"));
        actor.self_member_id = Some(creator);
        actor.reload_persistent_bans();
        let outcome = run_bare(
            &mut actor,
            Command::SetConnectionIntent {
                peer,
                intent: ConnectionIntent::Banned,
            },
        )
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert!(actor.is_banned(peer));
        assert_eq!(actor.effective_intent(peer), Some(ConnectionIntent::Banned));
        let persisted = IntentStore::new(&dir);
        assert_eq!(
            persisted.list_banned(&network_id()).expect("list"),
            vec![peer_id.hex()]
        );

        // Restart: a fresh actor reloads the ban and refuses every connection
        // attempt (manual invite included) until the local user lifts it.
        let (mut restarted, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        restarted.member_directory = Some(MemberDirectory::new(&dir, &network_id()).expect("dir"));
        restarted.self_member_id = Some(creator);
        restarted.reload_persistent_bans();
        assert!(restarted.is_banned(peer));
        assert_eq!(
            restarted.effective_intent(peer),
            Some(ConnectionIntent::Banned)
        );
        let refused = run_bare(
            &mut restarted,
            Command::Pair {
                peer,
                action: PairAction::CreateInvite,
            },
        )
        .await;
        let error = refused.error.expect("banned peer must be refused");
        assert!(
            matches!(error, NetError::Config(ConfigError::Membership(_))),
            "{error:?}"
        );
        assert_eq!(restarted.sessions.state(peer), SessionState::Idle);

        // Explicit local clear lifts the persisted ban; another restart no
        // longer refuses the member.
        let cleared = run_bare(&mut restarted, Command::ClearConnectionIntent { peer }).await;
        assert!(cleared.error.is_none(), "{:?}", cleared.error);
        assert!(persisted
            .list_banned(&network_id())
            .expect("list")
            .is_empty());
        let (mut after_clear, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        after_clear.member_directory =
            Some(MemberDirectory::new(&dir, &network_id()).expect("dir"));
        after_clear.self_member_id = Some(creator);
        after_clear.reload_persistent_bans();
        assert!(!after_clear.is_banned(peer));
        assert_eq!(after_clear.effective_intent(peer), None);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn ban_stays_in_memory_without_identity_context() {
        let (mut actor, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        let peer = ip("10.77.0.2");
        let outcome = run_bare(
            &mut actor,
            Command::SetConnectionIntent {
                peer,
                intent: ConnectionIntent::Banned,
            },
        )
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert!(actor.is_banned(peer));
        let (other, _events) = bare_actor(test_config("10.77.0.1", &["10.77.0.2"]));
        assert!(!other.is_banned(peer), "in-memory bans are per run");
    }

    // ---- Target identity verification (ticket 24/15) -----------------------

    #[test]
    fn offer_creator_identity_is_bound_to_the_sdk_invite_certificate() {
        use p2p_sdk::ice_signaling::{IceCandidate, IceCandidateType, IceDescription, IceRole};
        use p2p_sdk::manual_ice_v2::invite_with_certificate;
        use p2p_sdk::peer_pin::PeerCertificatePin;

        let certificate = b"ticket-24-offer-certificate-bytes";
        let description = IceDescription {
            role: IceRole::Controlling,
            ufrag: "Abcd1234".into(),
            password: "abcdefghijklmnopqrstuv012345".into(),
            candidates: vec![IceCandidate {
                address: "127.0.0.1:1234".parse().expect("addr"),
                kind: IceCandidateType::Host,
                priority: 1,
            }],
        };
        let now = now_secs();
        let (_, sdk_invite) =
            invite_with_certificate(now, 600, certificate, &description).expect("invite");
        let claim = MemberId::from_remote_certificate_sha256(
            PeerCertificatePin::from_certificate_der(certificate)
                .expect("pin")
                .fingerprint(),
        )
        .expect("member id");
        let a = ip("10.77.0.1");
        let c = ip("10.77.0.2");
        let self_ip = ip("10.77.0.3");
        let self_id = member_id(0x03);
        let invite = encode_invite_roster(&sdk_invite, a, &[a, c, self_ip]);
        let offer = ValidatedPairOffer {
            creator: a,
            introducer: c,
            session_id: "ticket24-cert".to_string(),
            invite: invite.clone(),
            roster: vec![a, c, self_ip],
            creator_id: claim.hex(),
            target_id: self_id.hex(),
        };
        // The directory knows the creator at its address with the matching id
        // and this node's own identity.
        let directory = seeded_directory(
            "ticket24-cert-ok",
            &[
                (claim, "10.77.0.1", None),
                (self_id, "10.77.0.3", Some(claim)),
            ],
        );
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.3", &["10.77.0.1", "10.77.0.2"]));
        actor.member_directory = Some(directory);
        actor.self_member_id = Some(self_id);
        assert!(
            actor.validate_pair_offer_identity(&offer).is_ok(),
            "{:?}",
            actor.validate_pair_offer_identity(&offer)
        );

        // A different claimed identity does not match the INVITE certificate.
        let other = member_id(0x09);
        let forged = ValidatedPairOffer {
            creator_id: other.hex(),
            ..offer.clone()
        };
        let (mut actor, _events) =
            bare_actor(test_config("10.77.0.3", &["10.77.0.1", "10.77.0.2"]));
        actor.member_directory = Some(seeded_directory(
            "ticket24-cert-forged",
            &[
                (other, "10.77.0.1", None),
                (self_id, "10.77.0.3", Some(other)),
            ],
        ));
        actor.self_member_id = Some(self_id);
        let error = actor
            .validate_pair_offer_identity(&forged)
            .expect_err("mismatched certificate must be rejected");
        assert!(error.contains("invite certificate"), "{error}");
    }
}
