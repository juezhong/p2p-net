//! Serializing engine actor (SPEC §6.2, §6.4 and §9).
//!
//! One task owns the [`DataPlaneHandle`] and the per-peer session table. It
//! consumes [`Command`]s serially, broadcasts [`Event`]s and never blocks on
//! slow SDK work: pairing creation, transport connection and DATAGRAM link
//! creation run in child tasks and report back through an internal channel.
//!
//! The actor enforces the v0.1 pairing rules: one pairing per peer at a time
//! (a new request supersedes the previous one), a 120 s step timeout and a
//! `Connected` session only after the link reports a usable DATAGRAM size.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, Instant};
use tracing::{debug, info, warn};

use crate::config::{NetworkConfig, VirtualIp};
use crate::config_store::{write_config_atomic, Owner};
use crate::control::{ControlHandler, ControlRequest, ControlResponse};
use crate::domain::{Command, EngineState, Event, PairAction, PairingPrompt, SessionState};
use crate::engine::DataPlaneHandle;
use crate::error::{NetError, PairingError};
use crate::link::LinkStats;
use crate::pairing::{decode_envelope, Pairing};
use crate::roster;
use crate::sdk_link::{transport_tuning, QuicDatagramLink};
use crate::util::catch_panic;

/// Default pairing step timeout (SPEC §9.1).
pub const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);
/// Capacity of the actor command channel.
const COMMAND_CHANNEL_CAPACITY: usize = 32;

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
}

/// Point-in-time snapshot returned by `QueryStatus` (SPEC §6.2, §10.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    /// Whole-engine state.
    pub engine: EngineState,
    /// One entry per configured peer, in configuration order.
    pub peers: Vec<PeerStatus>,
    /// Data-plane-wide count of packets with no known destination.
    pub drop_unknown_destination: u64,
    /// Data-plane-wide count of malformed packets (SPEC §5.3).
    #[serde(default)]
    pub drop_invalid: u64,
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
}

impl CommandOutcome {
    fn success(events: Vec<Event>) -> Self {
        Self {
            events,
            error: None,
            status: None,
        }
    }

    fn failure(error: NetError) -> Self {
        Self {
            events: Vec::new(),
            error: Some(error),
            status: None,
        }
    }
}

/// Cloneable control surface for the running actor.
#[derive(Clone)]
pub struct ActorHandle {
    commands: mpsc::Sender<ActorMessage>,
    events: broadcast::Sender<Event>,
}

impl ActorHandle {
    /// Spawn the actor with the production pairing timeout.
    pub fn spawn(
        config: NetworkConfig,
        data_plane: DataPlaneHandle,
        events: broadcast::Sender<Event>,
    ) -> Self {
        Self::spawn_with_timeout(config, data_plane, events, PAIRING_TIMEOUT)
    }

    /// Spawn the actor with an explicit pairing timeout (tests use this).
    pub fn spawn_with_timeout(
        config: NetworkConfig,
        data_plane: DataPlaneHandle,
        events: broadcast::Sender<Event>,
        pairing_timeout: Duration,
    ) -> Self {
        Self::spawn_inner(config, data_plane, events, pairing_timeout, None, None)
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
            PAIRING_TIMEOUT,
            Some(config_path),
            owner,
        )
    }

    fn spawn_inner(
        config: NetworkConfig,
        data_plane: DataPlaneHandle,
        events: broadcast::Sender<Event>,
        pairing_timeout: Duration,
        config_path: Option<PathBuf>,
        owner: Option<Owner>,
    ) -> Self {
        let (commands, command_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (feedback_tx, feedback_rx) = mpsc::unbounded_channel();
        let engine_events = events.subscribe();
        let stop = data_plane.stop_sender();
        let task_events = events.clone();
        let actor = Actor {
            config,
            config_path,
            owner,
            data_plane: Some(data_plane),
            events: events.clone(),
            commands: command_rx,
            feedback_rx,
            feedback_tx,
            engine_events,
            engine: EngineState::Starting,
            sessions: SessionTable::new(),
            pairing_timeout,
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
            return CommandOutcome::failure(NetError::Internal(
                "engine actor is not running".to_string(),
            ));
        }
        match response.await {
            Ok(outcome) => outcome,
            Err(_) => CommandOutcome::failure(NetError::Internal(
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
}

#[async_trait]
impl ControlHandler for ActorHandle {
    async fn handle(&self, request: ControlRequest) -> ControlResponse {
        let outcome = self.execute(request.command).await;
        ControlResponse {
            ok: outcome.error.is_none(),
            events: outcome.events,
            error: outcome.error,
            status: outcome.status,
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
}

/// Which pairing text a child task is producing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    Invite,
    Reply,
}

enum Feedback {
    PairingCreated {
        peer: VirtualIp,
        pairing_id: u64,
        kind: PromptKind,
        result: Result<(Box<Pairing>, String), NetError>,
    },
    Connected {
        peer: VirtualIp,
        pairing_id: u64,
        result: Result<QuicDatagramLink, NetError>,
    },
}

struct PeerRecord {
    state: SessionState,
    pairing_id: u64,
    pairing: Option<Pairing>,
    job: Option<JoinHandle<()>>,
    deadline: Option<Instant>,
    /// When this peer's pairing flow started, for `duration_ms` audit logs.
    started_at: Option<Instant>,
    pending: Option<oneshot::Sender<CommandOutcome>>,
}

impl PeerRecord {
    fn idle() -> Self {
        Self {
            state: SessionState::Idle,
            pairing_id: 0,
            pairing: None,
            job: None,
            deadline: None,
            started_at: None,
            pending: None,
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

    fn earliest_deadline(&self) -> Option<Instant> {
        self.records
            .values()
            .filter_map(|record| record.deadline)
            .min()
    }

    /// Start a pairing session, replacing any previous one for `peer`.
    fn start_pairing(
        &mut self,
        peer: VirtualIp,
        deadline: Instant,
    ) -> Result<(u64, Option<PeerRecord>), NetError> {
        ensure_pairing_allowed(self.state(peer))?;
        let pairing_id = self.next_pairing_id;
        self.next_pairing_id += 1;
        let previous = self.records.insert(
            peer,
            PeerRecord {
                state: SessionState::Pairing,
                pairing_id,
                pairing: None,
                job: None,
                deadline: Some(deadline),
                started_at: Some(Instant::now()),
                pending: None,
            },
        );
        Ok((pairing_id, previous))
    }
}

/// A configured peer may always start a new pairing; an active session must be
/// disconnected first.
fn ensure_pairing_allowed(state: SessionState) -> Result<(), NetError> {
    match state {
        SessionState::Idle
        | SessionState::Pairing
        | SessionState::Failed
        | SessionState::Closed => Ok(()),
        SessionState::Connecting | SessionState::Connected | SessionState::Reconnecting => Err(
            NetError::Internal("peer already has an active session; disconnect first".to_string()),
        ),
    }
}

/// `Disconnect` clears any session that still owns a link or a terminal
/// failure: a `Failed` peer must be disconnectable to reach `Closed`
/// (SPEC §6.4). `Idle` has nothing to disconnect.
fn ensure_disconnectable(state: SessionState) -> Result<(), NetError> {
    match state {
        SessionState::Connecting
        | SessionState::Connected
        | SessionState::Reconnecting
        | SessionState::Failed => Ok(()),
        _ => Err(NetError::Internal("peer is not connected".to_string())),
    }
}

/// Outcome of a deadline that expired while in `state`.
///
/// Pairing steps return to `Idle` (SPEC §9.1); only the connect phase is a
/// terminal failure (SPEC §6.4).
fn timed_out_state(state: SessionState) -> SessionState {
    match state {
        SessionState::Pairing => SessionState::Idle,
        _ => SessionState::Failed,
    }
}

/// Emit the command error and answer the requester with the same failure.
fn fail_command(
    events: &broadcast::Sender<Event>,
    error: NetError,
    reply: oneshot::Sender<CommandOutcome>,
) {
    let _ = events.send(Event::Error(error.clone()));
    let _ = reply.send(CommandOutcome::failure(error));
}

fn ensure_configured(config: &NetworkConfig, peer: VirtualIp) -> Result<(), NetError> {
    if config.peers.iter().any(|entry| entry.virtual_ip == peer) {
        Ok(())
    } else {
        Err(NetError::Internal(format!(
            "peer {peer} is not present in the configuration"
        )))
    }
}

struct Actor {
    config: NetworkConfig,
    /// Writable configuration path; `None` keeps registration in memory only.
    config_path: Option<PathBuf>,
    /// `sudo` caller ownership restored on every write.
    owner: Option<Owner>,
    data_plane: Option<DataPlaneHandle>,
    events: broadcast::Sender<Event>,
    commands: mpsc::Receiver<ActorMessage>,
    feedback_rx: mpsc::UnboundedReceiver<Feedback>,
    feedback_tx: mpsc::UnboundedSender<Feedback>,
    engine_events: broadcast::Receiver<Event>,
    engine: EngineState,
    sessions: SessionTable,
    pairing_timeout: Duration,
}

impl Actor {
    async fn run(mut self) {
        self.engine = EngineState::Running;
        info!(
            event = "engine_started",
            category = "engine",
            "engine actor started"
        );
        let _ = self.events.send(Event::EngineState(EngineState::Running));

        loop {
            let deadline = self.sessions.earliest_deadline();
            let timer = async {
                match deadline {
                    Some(deadline) => sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                biased;
                _ = timer => self.expire_deadlines(),
                message = self.commands.recv() => match message {
                    Some(ActorMessage::Execute { command, reply }) => {
                        self.handle_command(command, reply).await;
                    }
                    Some(ActorMessage::Shutdown { reply }) => {
                        self.shutdown_engine().await;
                        let _ = reply.send(());
                        return;
                    }
                    None => {
                        self.shutdown_engine().await;
                        return;
                    }
                },
                feedback = self.feedback_rx.recv() => {
                    if let Some(feedback) = feedback {
                        self.handle_feedback(feedback);
                    }
                }
                event = self.engine_events.recv() => match event {
                    Ok(event) => self.observe_engine_event(event),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {}
                },
            }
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
            Command::Pair { peer, action } => self.handle_pair(peer, action, reply),
            Command::CancelPairing { peer } => self.handle_cancel_pairing(peer, reply),
            Command::Disconnect { peer } => self.handle_disconnect(peer, reply),
            Command::DisconnectAll => self.handle_disconnect_all(reply),
            Command::QueryStatus => {
                let status = self.status();
                let _ = reply.send(CommandOutcome {
                    status: Some(status),
                    ..CommandOutcome::default()
                });
            }
        }
    }

    fn handle_pair(
        &mut self,
        peer: VirtualIp,
        action: PairAction,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        // Ticket 020: creating an invite for an unknown peer registers it in
        // the address book (and persists that) before any INVITE exists;
        // joining an invite registers the creator and merges its roster.
        match action {
            PairAction::CreateInvite => {
                if let Err(error) = self.register_peer_and_persist(peer) {
                    return fail_command(&self.events, error, reply);
                }
                let assigned = peer;
                let book = roster::address_book(&self.config);
                self.start_pairing(
                    peer,
                    PromptKind::Invite,
                    None,
                    Some((assigned, book)),
                    reply,
                )
            }
            PairAction::JoinInvite { invite } => {
                let candidates = match self.merge_invite_roster(&invite, peer) {
                    Ok(candidates) => candidates,
                    Err(error) => return fail_command(&self.events, error, reply),
                };
                if let Err(error) = self.merge_peers_and_persist(&candidates) {
                    return fail_command(&self.events, error, reply);
                }
                self.start_pairing(peer, PromptKind::Reply, Some(invite), None, reply)
            }
            PairAction::SubmitReply { reply: text } => {
                if let Err(error) = ensure_configured(&self.config, peer) {
                    return fail_command(&self.events, error, reply);
                }
                self.submit_reply(peer, text, reply)
            }
            PairAction::Confirm { accept } => {
                if let Err(error) = ensure_configured(&self.config, peer) {
                    return fail_command(&self.events, error, reply);
                }
                self.confirm_pairing(peer, accept, reply)
            }
        }
    }

    /// Decode and validate a joining INVITE, returning the peers to register.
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
        if let Some(assigned) = envelope.assigned_ip {
            if assigned != self.config.virtual_ip {
                return Err(PairingError::InvalidText(format!(
                    "invite assigns {assigned}, but this node is configured as {}",
                    self.config.virtual_ip
                ))
                .into());
            }
        }
        Ok(envelope.roster.unwrap_or_else(|| vec![envelope.ip]))
    }

    /// Register one peer in memory and persist it atomically.
    fn register_peer_and_persist(&mut self, peer: VirtualIp) -> Result<(), NetError> {
        self.merge_peers_and_persist(&[peer])
    }

    /// Merge peers into the address book, then persist the new book.
    ///
    /// The merge happens on a clone, so a validation or write failure leaves
    /// the in-memory address book untouched (rollback).
    fn merge_peers_and_persist(&mut self, peers: &[VirtualIp]) -> Result<(), NetError> {
        let mut next = self.config.clone();
        roster::merge_peers(&mut next, peers)?;
        if next == self.config {
            return Ok(());
        }
        if let Some(path) = self.config_path.as_deref() {
            write_config_atomic(path, &next, self.owner)?;
        }
        self.config = next;
        Ok(())
    }

    fn start_pairing(
        &mut self,
        peer: VirtualIp,
        kind: PromptKind,
        invite: Option<String>,
        assignment: Option<(VirtualIp, Vec<VirtualIp>)>,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        let deadline = Instant::now() + self.pairing_timeout;
        let (pairing_id, previous) = match self.sessions.start_pairing(peer, deadline) {
            Ok(started) => started,
            Err(error) => {
                return fail_command(&self.events, error, reply);
            }
        };
        if let Some(record) = self.sessions.get_mut(peer) {
            record.pending = Some(reply);
        }
        if let Some(mut previous) = previous {
            previous.abort_job();
            previous.resolve(CommandOutcome::failure(NetError::Internal(
                "pairing superseded by a new request".to_string(),
            )));
        }
        info!(
            peer = %peer,
            event = "pairing_started",
            category = "pairing",
            "pairing flow started"
        );
        let _ = self.events.send(Event::PeerState {
            peer,
            state: SessionState::Pairing,
        });

        let feedback = self.feedback_tx.clone();
        let self_ip = self.config.virtual_ip;
        let job = tokio::spawn(async move {
            let result = match (kind, invite, assignment) {
                // Ticket 020: the creator's INVITE carries the address
                // assigned to this peer plus the full address book.
                (PromptKind::Invite, _, Some((assigned, book))) => {
                    Pairing::create_assigning(peer, self_ip, assigned, book).await
                }
                (PromptKind::Invite, _, None) => Pairing::create(peer, self_ip).await,
                (PromptKind::Reply, Some(invite), _) => Pairing::join(&invite, peer, self_ip).await,
                (PromptKind::Reply, None, _) => {
                    Err(NetError::Internal("missing invite text".to_string()))
                }
            }
            .map(|(pairing, text)| (Box::new(pairing), text));
            let _ = feedback.send(Feedback::PairingCreated {
                peer,
                pairing_id,
                kind,
                result,
            });
        });
        if let Some(record) = self.sessions.get_mut(peer) {
            record.job = Some(job);
        }
    }

    fn submit_reply(
        &mut self,
        peer: VirtualIp,
        text: String,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        let result = {
            let Some(record) = self.sessions.get_mut(peer) else {
                let error = NetError::Internal("no pairing in progress".to_string());
                return fail_command(&self.events, error, reply);
            };
            if record.state != SessionState::Pairing {
                let error = NetError::Internal("no pairing in progress".to_string());
                return fail_command(&self.events, error, reply);
            }
            let Some(pairing) = record.pairing.as_mut() else {
                let error = NetError::Internal("pairing text is not ready yet".to_string());
                return fail_command(&self.events, error, reply);
            };
            match pairing.submit_reply(&text) {
                Ok(()) => {
                    record.deadline = Some(Instant::now() + self.pairing_timeout);
                    Ok(pairing.comparison_code().map(str::to_owned))
                }
                Err(error) => Err(error),
            }
        };

        match result {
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

    fn confirm_pairing(
        &mut self,
        peer: VirtualIp,
        accept: bool,
        reply: oneshot::Sender<CommandOutcome>,
    ) {
        let idle_event = Event::PeerState {
            peer,
            state: SessionState::Idle,
        };
        {
            let Some(record) = self.sessions.get_mut(peer) else {
                let error = NetError::Internal("no pairing in progress".to_string());
                return fail_command(&self.events, error, reply);
            };
            if record.state != SessionState::Pairing {
                let error = NetError::Internal("no pairing in progress".to_string());
                return fail_command(&self.events, error, reply);
            }
            if !accept {
                info!(
                    peer = %peer,
                    event = "pairing_rejected",
                    category = "pairing",
                    "operator rejected the comparison code"
                );
                record.abort_job();
                record.resolve(CommandOutcome::failure(NetError::Internal(
                    "pairing rejected".to_string(),
                )));
                record.pairing = None;
                record.deadline = None;
                record.state = SessionState::Idle;
                let _ = self.events.send(idle_event.clone());
                let _ = reply.send(CommandOutcome::success(vec![idle_event]));
                return;
            }
            let Some(mut pairing) = record.pairing.take() else {
                let error = NetError::Internal("pairing text is not ready yet".to_string());
                return fail_command(&self.events, error, reply);
            };
            if pairing.comparison_code().is_none() {
                record.pairing = Some(pairing);
                let error = NetError::Internal("comparison code is not ready yet".to_string());
                return fail_command(&self.events, error, reply);
            }
            if let Err(error) = pairing.confirm() {
                record.state = SessionState::Failed;
                record.deadline = None;
                let _ = self.events.send(Event::PeerState {
                    peer,
                    state: SessionState::Failed,
                });
                return fail_command(&self.events, error, reply);
            }

            info!(
                peer = %peer,
                event = "pairing_confirmed",
                category = "pairing",
                "comparison code accepted; connecting transport"
            );
            record.abort_job();
            record.state = SessionState::Connecting;
            record.deadline = Some(Instant::now() + self.pairing_timeout);
            record.pending = Some(reply);
            let pairing_id = record.pairing_id;
            let _ = self.events.send(Event::PeerState {
                peer,
                state: SessionState::Connecting,
            });

            let feedback = self.feedback_tx.clone();
            let tuning = transport_tuning();
            let job = tokio::spawn(async move {
                let result = async {
                    let transport = pairing.connect(tuning.clone()).await?;
                    // The SDK worker keeps its own `Arc`; the actor only needs
                    // the link and never stores an SDK type (SPEC §4.2).
                    QuicDatagramLink::new(&transport, &tuning).await
                }
                .await;
                let _ = feedback.send(Feedback::Connected {
                    peer,
                    pairing_id,
                    result,
                });
            });
            if let Some(record) = self.sessions.get_mut(peer) {
                record.job = Some(job);
            }
        }
    }

    fn handle_cancel_pairing(&mut self, peer: VirtualIp, reply: oneshot::Sender<CommandOutcome>) {
        let idle_event = Event::PeerState {
            peer,
            state: SessionState::Idle,
        };
        let Some(record) = self.sessions.get_mut(peer) else {
            let _ = reply.send(CommandOutcome::default());
            return;
        };
        if record.state != SessionState::Pairing {
            let error = NetError::Internal("no pairing in progress".to_string());
            return fail_command(&self.events, error, reply);
        }
        record.abort_job();
        record.resolve(CommandOutcome::failure(NetError::Internal(
            "pairing cancelled".to_string(),
        )));
        record.pairing = None;
        record.deadline = None;
        record.state = SessionState::Idle;
        let _ = self.events.send(idle_event.clone());
        let _ = reply.send(CommandOutcome::success(vec![idle_event]));
    }

    fn handle_disconnect(&mut self, peer: VirtualIp, reply: oneshot::Sender<CommandOutcome>) {
        if let Err(error) = ensure_disconnectable(self.sessions.state(peer)) {
            return fail_command(&self.events, error, reply);
        }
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

    fn handle_disconnect_all(&mut self, reply: oneshot::Sender<CommandOutcome>) {
        let peers: Vec<VirtualIp> = self
            .sessions
            .records
            .iter()
            .filter(|(_, record)| ensure_disconnectable(record.state).is_ok())
            .map(|(peer, _)| *peer)
            .collect();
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
        if let Some(mut record) = self.sessions.records.remove(&peer) {
            record.abort_job();
            record.resolve(CommandOutcome::failure(NetError::Internal(
                "session closed".to_string(),
            )));
        }
        if let Some(plane) = self.data_plane.as_ref() {
            plane.remove_peer(peer);
        }
        let mut record = PeerRecord::idle();
        record.state = SessionState::Closed;
        self.sessions.records.insert(peer, record);
    }

    fn handle_feedback(&mut self, feedback: Feedback) {
        match feedback {
            Feedback::PairingCreated {
                peer,
                pairing_id,
                kind,
                result,
            } => {
                let current = self.sessions.records.get(&peer).is_some_and(|record| {
                    record.pairing_id == pairing_id && record.state == SessionState::Pairing
                });
                if !current {
                    return;
                }
                match result {
                    Ok((pairing, text)) => {
                        debug!(
                            peer = %peer,
                            event = "pairing_text_ready",
                            category = "pairing",
                            "pairing text is ready (text is never logged)"
                        );
                        let code = pairing.comparison_code().map(str::to_owned);
                        let mut events = Vec::new();
                        let prompt = match kind {
                            PromptKind::Invite => PairingPrompt::Invite { peer, text },
                            PromptKind::Reply => PairingPrompt::Reply { peer, text },
                        };
                        let prompt_event = Event::PairingPrompt(prompt);
                        events.push(prompt_event.clone());
                        let _ = self.events.send(prompt_event);
                        if let Some(code) = code {
                            let event =
                                Event::PairingPrompt(PairingPrompt::ComparisonCode { peer, code });
                            events.push(event.clone());
                            let _ = self.events.send(event);
                        }
                        if let Some(record) = self.sessions.get_mut(peer) {
                            record.pairing = Some(*pairing);
                            record.job = None;
                            record.deadline = Some(Instant::now() + self.pairing_timeout);
                            record.resolve(CommandOutcome::success(events));
                        }
                    }
                    Err(error) => {
                        let duration_ms = self.sessions.elapsed_ms(peer).unwrap_or(0);
                        warn!(
                            peer = %peer,
                            event = "pairing_failed",
                            category = error.category(),
                            duration_ms,
                            error = %error,
                            "pairing failed"
                        );
                        let _ = self.events.send(Event::Error(error.clone()));
                        let _ = self.events.send(Event::PeerState {
                            peer,
                            state: SessionState::Failed,
                        });
                        if let Some(record) = self.sessions.get_mut(peer) {
                            record.abort_job();
                            record.pairing = None;
                            record.job = None;
                            record.deadline = None;
                            record.state = SessionState::Failed;
                            record.resolve(CommandOutcome::failure(error));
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
                match result {
                    Ok(link) => {
                        if let Some(plane) = self.data_plane.as_ref() {
                            plane.add_peer(peer, Box::new(link));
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
                            "peer connected"
                        );
                        if let Some(record) = self.sessions.get_mut(peer) {
                            record.state = SessionState::Connected;
                            record.job = None;
                            record.deadline = None;
                            // The engine independently broadcasts `Connected`;
                            // include it here so the requesting CLI can report
                            // the completed transition.
                            record.resolve(CommandOutcome::success(vec![Event::PeerState {
                                peer,
                                state: SessionState::Connected,
                            }]));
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
                        let _ = self.events.send(Event::Error(error.clone()));
                        let _ = self.events.send(Event::PeerState {
                            peer,
                            state: SessionState::Failed,
                        });
                        if let Some(record) = self.sessions.get_mut(peer) {
                            record.state = SessionState::Failed;
                            record.job = None;
                            record.deadline = None;
                            record.resolve(CommandOutcome::failure(error));
                        }
                    }
                }
            }
        }
    }

    fn observe_engine_event(&mut self, event: Event) {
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
        if matches!(state, SessionState::Closed | SessionState::Failed) {
            record.deadline = None;
        }
        if state == SessionState::Closed {
            if let Some(plane) = self.data_plane.as_ref() {
                plane.remove_peer(peer);
            }
        }
    }

    fn expire_deadlines(&mut self) {
        let now = Instant::now();
        let expired: Vec<VirtualIp> = self
            .sessions
            .records
            .iter()
            .filter(|(_, record)| record.deadline.is_some_and(|deadline| deadline <= now))
            .map(|(peer, _)| *peer)
            .collect();

        for peer in expired {
            let Some(record) = self.sessions.records.get_mut(&peer) else {
                continue;
            };
            let previous_state = record.state;
            let duration_ms = record
                .started_at
                .map(|started| started.elapsed().as_millis() as u64)
                .unwrap_or(0);
            record.abort_job();
            record.pairing = None;
            record.deadline = None;
            // A pairing step (INVITE/REPLY/confirm wait) returns to `Idle`
            // (SPEC §9.1); a hung connect phase is a terminal failure (§6.4).
            record.state = timed_out_state(previous_state);
            let error = NetError::Pairing(PairingError::Timeout);
            record.resolve(CommandOutcome::failure(error.clone()));
            let state = record.state;
            if state == SessionState::Idle {
                if let Some(plane) = self.data_plane.as_ref() {
                    plane.remove_peer(peer);
                }
            }
            if previous_state == SessionState::Pairing {
                warn!(
                    peer = %peer,
                    event = "pairing_timeout",
                    category = "pairing",
                    duration_ms,
                    error = %error,
                    "pairing step timed out"
                );
            } else {
                warn!(
                    peer = %peer,
                    event = "connection_timeout",
                    category = "session",
                    duration_ms,
                    error = %error,
                    "transport establishment timed out"
                );
            }
            let _ = self.events.send(Event::Error(error));
            let _ = self.events.send(Event::PeerState { peer, state });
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
                PeerStatus {
                    peer,
                    state,
                    generation,
                    rtt_ms,
                    stats: stats.unwrap_or_default(),
                }
            })
            .collect();
        StatusSnapshot {
            engine: self.engine,
            peers,
            drop_unknown_destination: self
                .data_plane
                .as_ref()
                .map(DataPlaneHandle::drop_unknown_destination)
                .unwrap_or(0),
            drop_invalid: self
                .data_plane
                .as_ref()
                .map(DataPlaneHandle::drop_invalid)
                .unwrap_or(0),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PeerConfig;
    use crate::engine::spawn_data_plane;
    use crate::io_mock::MockIo;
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

    #[tokio::test]
    async fn create_invite_registers_an_unknown_peer_and_persists_it() {
        let dir = unique_dir("create-persist");
        let path = dir.join("config.toml");
        let handle = persistent_fixture(creator_config(), &path);

        let command_handle = handle.clone();
        let invite_task = tokio::spawn(async move {
            command_handle
                .execute(Command::Pair {
                    peer: ip("10.77.0.2"),
                    action: PairAction::CreateInvite,
                })
                .await
        });

        let saved = wait_for_persisted_peers(&path, 1).await;
        assert_eq!(saved.virtual_ip, ip("10.77.0.1"));
        assert_eq!(saved.peers[0].virtual_ip, ip("10.77.0.2"));

        let status = handle.execute(Command::QueryStatus).await;
        let snapshot = status.status.expect("status snapshot");
        assert!(snapshot
            .peers
            .iter()
            .any(|peer| peer.peer == ip("10.77.0.2")));

        handle.shutdown().await;
        let _ = invite_task.await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn create_invite_writeback_failure_rolls_back_and_reports() {
        let dir = unique_dir("create-fail");
        // A regular file where the config directory should be makes the
        // atomic write fail without touching any other node's data.
        let blocker = dir.join("blocked");
        std::fs::write(&blocker, b"not a directory").expect("blocker file");
        let path = blocker.join("config.toml");
        let handle = persistent_fixture(creator_config(), &path);
        let mut events = handle.subscribe();

        let outcome = handle
            .execute(Command::Pair {
                peer: ip("10.77.0.2"),
                action: PairAction::CreateInvite,
            })
            .await;

        assert!(
            matches!(outcome.error, Some(NetError::Config(_))),
            "write failure must surface as a config error: {:?}",
            outcome.error
        );
        assert!(outcome.events.is_empty(), "no INVITE may be produced");
        // No invite prompt escaped while the write failed.
        while let Ok(event) = events.try_recv() {
            assert!(
                !matches!(event, Event::PairingPrompt(PairingPrompt::Invite { .. })),
                "a failed write must not generate an INVITE"
            );
        }
        let status = handle.execute(Command::QueryStatus).await;
        assert!(
            status.status.expect("status").peers.is_empty(),
            "memory must roll back"
        );
        assert!(!path.exists());

        handle.shutdown().await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn join_invite_merges_the_roster_and_persists_peers() {
        use crate::pairing::encode_invite_v2;

        let dir = unique_dir("join-merge");
        let path = dir.join("config.toml");
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.4"),
            peers: Vec::new(),
            ..creator_config()
        };
        let handle = persistent_fixture(config, &path);
        let invite = encode_invite_v2(
            "sdk-invite",
            ip("10.77.0.1"),
            ip("10.77.0.4"),
            &[ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.4")],
        );

        let command_handle = handle.clone();
        let join_task = tokio::spawn(async move {
            command_handle
                .execute(Command::Pair {
                    peer: ip("10.77.0.1"),
                    action: PairAction::JoinInvite { invite },
                })
                .await
        });

        let saved = wait_for_persisted_peers(&path, 2).await;
        let peers: Vec<VirtualIp> = saved.peers.iter().map(|peer| peer.virtual_ip).collect();
        assert_eq!(peers, vec![ip("10.77.0.1"), ip("10.77.0.2")]);

        let status = handle.execute(Command::QueryStatus).await;
        let snapshot = status.status.expect("status");
        assert_eq!(snapshot.peers.len(), 2);

        handle.shutdown().await;
        let _ = join_task.await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn join_invite_over_the_peer_limit_is_rejected() {
        use crate::pairing::encode_invite_v2;

        let dir = unique_dir("join-limit");
        let path = dir.join("config.toml");
        let config = NetworkConfig {
            virtual_ip: ip("10.77.0.20"),
            peers: Vec::new(),
            ..creator_config()
        };
        let handle = persistent_fixture(config, &path);
        let roster: Vec<VirtualIp> = (1..=10)
            .map(|last| ip(&format!("10.77.0.{last}")))
            .collect();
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
        assert!(!path.exists(), "a rejected merge must not write");
        let status = handle.execute(Command::QueryStatus).await;
        assert!(status.status.expect("status").peers.is_empty());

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
        assert_eq!(status.drop_unknown_destination, 0);
        assert_eq!(status.drop_invalid, 0);

        let json = serde_json::to_string(&status).expect("snapshot is serializable");
        let decoded: StatusSnapshot = serde_json::from_str(&json).expect("snapshot roundtrips");
        assert_eq!(decoded, status);
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn pairing_steps_with_an_unknown_peer_are_rejected() {
        // Ticket 020 lets `CreateInvite`/`JoinInvite` register a new peer, but
        // later steps must still target a registered peer.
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
            Some(NetError::Internal(message)) => {
                assert!(
                    message.contains("not present"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected an unknown-peer rejection, got {other:?}"),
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
            Some(NetError::Internal(message)) => {
                assert!(
                    message.contains("not connected"),
                    "unexpected message: {message}"
                );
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
        let deadline = Instant::now() + Duration::from_secs(1);
        let (first, previous) = table.start_pairing(peer, deadline).unwrap();
        assert!(previous.is_none());
        let (second, previous) = table.start_pairing(peer, deadline).unwrap();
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

    #[test]
    fn pairing_steps_time_out_to_idle_and_connect_to_failed() {
        assert_eq!(timed_out_state(SessionState::Pairing), SessionState::Idle);
        assert_eq!(
            timed_out_state(SessionState::Connecting),
            SessionState::Failed
        );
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
}
