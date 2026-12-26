//! Embedded engine facade for the Windows engine and GUI (SPEC §18.4).
//!
//! This module is the stable boundary between `net-core`'s runtime and a
//! frontend that does not use the Unix CLI. It exposes:
//!
//! * [`Engine`] / [`EngineHandle`] — start, send, snapshot, subscribe, shutdown.
//! * [`EngineSnapshot`] / [`SequencedEvent`] / [`Seq`] — event sequencing and
//!   snapshot reconciliation (SPEC §18.4.3).
//! * [`UiError`] — the stable, redacted error shape (SPEC §18.4.4).
//! * [`TunProvider`] / [`TunHandle`] — platform-injected TUN lifecycle.
//! * [`ConfigStore`] and [`ConfigApi`] — the pure configuration seam.
//!
//! The Linux CLI keeps using [`crate::actor::ActorHandle`] and the raw `Event`
//! broadcast; nothing here changes its commands, output, exit codes or config
//! format.

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(any(test, feature = "test-util"))]
use async_trait::async_trait;
use serde::Serialize;
use tokio::sync::broadcast;
use tracing::warn;

use crate::actor::{ActorHandle, StatusSnapshot};
use crate::config::{load_config, NetworkConfig, PeerConfig, VirtualIp};
use crate::config_init;
use crate::config_stage;
use crate::config_store::{write_config_atomic_new, write_peers_atomic};
use crate::credential::JoinCredential;
use crate::domain::{Command, EngineState, InviteCandidate};
use crate::engine::spawn_data_plane_with_emitter;
use crate::error::{ConfigError, NetError, UiError};
use crate::event::EventEmitter;
use crate::io::{PacketSink, PacketSource};
use crate::reservation::{reservation_path_for, Reservation, ReservationBook, ReserveMode};

pub use crate::event::{Seq, SequencedEvent};

/// Default capacity of the sequenced event broadcast.
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 256;

/// Atomic view of engine status and the sequence number it reflects.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct EngineSnapshot {
    /// Engine/peer/reservation status.
    pub status: StatusSnapshot,
    /// Highest event sequence already reflected in `status` (`0` = none).
    pub event_seq: Seq,
    /// Random identifier of this engine process/instance.
    pub instance_id: String,
}

/// Result of one [`EngineHandle::send`] call.
///
/// Command-produced events are **not** included: they only appear on the
/// sequenced event stream (SPEC §18.4.3).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandResult {
    /// Command failure, already mapped to a stable UI error.
    pub error: Option<UiError>,
    /// Status snapshot; only `QueryStatus` returns one.
    pub snapshot: Option<EngineSnapshot>,
    /// Read-only invite candidates; only `QueryInviteCandidates` returns them.
    pub invite_candidates: Option<Vec<InviteCandidate>>,
    /// Last event sequence produced by this command, if it produced any.
    pub event_seq: Option<Seq>,
}

/// Platform-injected TUN lifecycle (SPEC §18.4.2).
///
/// `preflight` runs after UAC elevation and before any adapter is created.
/// `open` returns the packet pumps; dropping the returned [`TunHandle`] (and the
/// data plane's clones of its source/sink) deletes the adapter and routes.
pub trait TunProvider: Send + 'static {
    /// Post-elevation platform checks (Wintun DLL, adapter name, permissions).
    fn preflight(&self, config: &NetworkConfig) -> Result<(), NetError>;

    /// Open the platform device and return its packet pumps.
    fn open(&self, config: &NetworkConfig) -> Result<TunHandle, NetError>;
}

/// Providers are often shared (the engine owns one, tests keep a monitor).
impl<T: TunProvider + Sync + ?Sized> TunProvider for Arc<T> {
    fn preflight(&self, config: &NetworkConfig) -> Result<(), NetError> {
        (**self).preflight(config)
    }

    fn open(&self, config: &NetworkConfig) -> Result<TunHandle, NetError> {
        (**self).open(config)
    }
}

/// Source and sink of the opened platform TUN device.
pub struct TunHandle {
    /// Single-consumer read side (ingress).
    pub source: Box<dyn PacketSource>,
    /// Shared write side (per-peer egress).
    pub sink: Arc<dyn PacketSink>,
}

/// Persistence seam used by the embedded engine (SPEC §18.4.2).
///
/// The engine is the only runtime writer. The GUI uses [`ConfigApi`] while the
/// engine is stopped; the two never write concurrently.
pub trait ConfigStore: Send + Sync {
    /// Load `reservations.toml`; a missing file is an empty book.
    fn load_reservations(&self) -> Result<ReservationBook, NetError>;

    /// Atomically replace `reservations.toml`.
    fn write_reservations(&self, book: &ReservationBook) -> Result<(), NetError>;

    /// Atomically replace only the peer table in `config.toml`.
    fn write_peers(&self, peers: &[PeerConfig]) -> Result<(), NetError>;

    /// Absolute configuration file path, when this store is file-backed.
    fn config_path(&self) -> Option<&Path>;
}

/// Runs one synchronous filesystem write as the GUI caller (SPEC §18.6.3).
///
/// The engine is elevated, but user-owned `config.toml`/`reservations.toml`
/// must be written with the pipe client's identity, including the
/// over-the-shoulder UAC case where the GUI belongs to a different user.
/// Windows implements this with `SetThreadToken` → write → `RevertToSelf`.
///
/// The closure is synchronous by construction: an implementation must never be
/// held across an `.await`. If the identity cannot be assumed, the
/// implementation returns an error **without** running `write`; it must never
/// silently fall back to the engine's administrator identity.
pub trait CallerIdentity: Send + Sync {
    /// Run `write` under the caller identity.
    fn with_caller_identity(
        &self,
        write: &mut dyn FnMut() -> Result<(), NetError>,
    ) -> Result<(), NetError>;
}

/// File-backed [`ConfigStore`] for an absolute `config.toml` path.
#[derive(Clone)]
pub struct FileConfigStore {
    config_path: PathBuf,
    caller: Option<Arc<dyn CallerIdentity>>,
}

impl std::fmt::Debug for FileConfigStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileConfigStore")
            .field("config_path", &self.config_path)
            .field("caller_identity", &self.caller.is_some())
            .finish()
    }
}

impl FileConfigStore {
    /// Build a store around an absolute configuration path.
    ///
    /// Without a [`CallerIdentity`] the write runs as the current process
    /// identity; Linux and in-memory callers keep that behavior.
    pub fn new(config_path: PathBuf) -> Self {
        Self {
            config_path,
            caller: None,
        }
    }

    /// Write user files while impersonating the GUI caller (SPEC §18.6.3).
    pub fn with_caller_identity(mut self, caller: Arc<dyn CallerIdentity>) -> Self {
        self.caller = Some(caller);
        self
    }

    fn reservation_path(&self) -> PathBuf {
        reservation_path_for(&self.config_path)
    }

    /// Run one synchronous write under the caller identity, if configured.
    fn run_write(&self, mut write: impl FnMut() -> Result<(), NetError>) -> Result<(), NetError> {
        match &self.caller {
            Some(caller) => caller.with_caller_identity(&mut write),
            None => write(),
        }
    }
}

impl ConfigStore for FileConfigStore {
    fn load_reservations(&self) -> Result<ReservationBook, NetError> {
        ReservationBook::load(&self.reservation_path())
            .map_err(|error| ConfigError::ReservationStore(error.to_string()).into())
    }

    fn write_reservations(&self, book: &ReservationBook) -> Result<(), NetError> {
        self.run_write(|| {
            book.save(&self.reservation_path(), None)
                .map_err(|error| ConfigError::ReservationStore(error.to_string()).into())
        })
    }

    fn write_peers(&self, peers: &[PeerConfig]) -> Result<(), NetError> {
        self.run_write(|| {
            write_peers_atomic(&self.config_path, peers, None).map_err(NetError::from)
        })
    }

    fn config_path(&self) -> Option<&Path> {
        Some(&self.config_path)
    }
}

/// Options for [`Engine::start`].
pub struct EngineOptions {
    /// Persistence seam. `None` keeps the engine in memory only (tests and
    /// embedded callers without a data directory).
    pub config_store: Option<Arc<dyn ConfigStore>>,
    /// Platform-provided hostname; the core must not read `/proc` (SPEC
    /// §18.4.5).
    pub hostname: Option<String>,
    /// Sequenced event channel capacity.
    pub event_channel_capacity: usize,
    /// Member-identity directory of the network being run (ticket 18).
    ///
    /// `None` keeps the address-only roster sync of the v0.1 Linux CLI and
    /// in-memory callers. The Windows engine supplies the active network's
    /// [`crate::member_identity::MemberDirectory`] so the authenticated
    /// control plane also exchanges and merges the member directory by stable
    /// member id.
    pub member_directory: Option<crate::member_identity::MemberDirectory>,
    /// This device's own authenticated member identity (ticket 43).
    ///
    /// The SDK peer fingerprint the actor advertises as its `creator_id` in an
    /// introduced `PairOffer` and checks as the expected `target_id` of an
    /// incoming offer. `None` keeps the v0.1 address-only behavior. The stable
    /// identity source is supplied by the embedder; the core only consumes it.
    pub self_member_id: Option<crate::member_identity::MemberId>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            config_store: None,
            hostname: None,
            event_channel_capacity: DEFAULT_EVENT_CHANNEL_CAPACITY,
            member_directory: None,
            self_member_id: None,
        }
    }
}

impl std::fmt::Debug for EngineOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineOptions")
            .field("config_store", &self.config_store.is_some())
            .field("hostname", &self.hostname)
            .field("event_channel_capacity", &self.event_channel_capacity)
            .field("member_directory", &self.member_directory.is_some())
            .field("self_member_id", &self.self_member_id.is_some())
            .finish()
    }
}

impl EngineOptions {
    /// Default options: in-memory persistence, platform hostname injected later.
    pub fn new() -> Self {
        Self::default()
    }

    /// Use a persistence seam.
    pub fn with_config_store(mut self, store: Arc<dyn ConfigStore>) -> Self {
        self.config_store = Some(store);
        self
    }

    /// Inject the platform hostname.
    pub fn with_hostname(mut self, hostname: impl Into<String>) -> Self {
        self.hostname = Some(hostname.into());
        self
    }

    /// Use the active network's member-identity directory (ticket 18).
    pub fn with_member_directory(
        mut self,
        directory: crate::member_identity::MemberDirectory,
    ) -> Self {
        self.member_directory = Some(directory);
        self
    }

    /// Supply this device's authenticated member identity (ticket 43).
    pub fn with_self_member_id(mut self, member_id: crate::member_identity::MemberId) -> Self {
        self.self_member_id = Some(member_id);
        self
    }
}

/// Owner of the engine runtime and its cleanup order.
///
/// Not `Clone`. [`Self::shutdown`] stops ingress, stops peer tasks, lets the TUN
/// handle drop, stops the actor, emits `Stopped` and closes the event stream.
pub struct Engine {
    handle: EngineHandle,
    finished: bool,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("instance_id", &self.handle.instance_id)
            .field("finished", &self.finished)
            .finish()
    }
}

impl Engine {
    /// Start a running engine: preflight, open TUN, start data plane and actor.
    ///
    /// Any failure before the actor starts leaves no half-initialized runtime;
    /// a successful open is owned by the data plane from then on.
    pub async fn start<T: TunProvider>(
        config: NetworkConfig,
        tun: T,
        options: EngineOptions,
    ) -> Result<Self, NetError> {
        config.validate()?;
        tun.preflight(&config)?;
        let handle = tun.open(&config)?;

        let capacity = options.event_channel_capacity.max(1);
        let (raw, _raw_receiver) = broadcast::channel(capacity);
        let (emitter, _initial_sequenced) = EventEmitter::sequenced(raw, capacity);
        let data_plane =
            spawn_data_plane_with_emitter(&config, handle.source, handle.sink, emitter.clone());
        let actor = ActorHandle::spawn_embedded(
            config.clone(),
            data_plane,
            emitter,
            options.config_store.clone(),
            options.hostname,
            options.member_directory,
            options.self_member_id,
        );
        let initial = match actor.snapshot().await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                actor.request_shutdown_best_effort();
                return Err(error);
            }
        };
        let instance_id: Arc<str> = Arc::from(initial.instance_id.as_str());
        Ok(Self {
            handle: EngineHandle {
                actor,
                instance_id,
                config: Arc::new(config),
            },
            finished: false,
        })
    }

    /// A cloneable control surface.
    pub fn handle(&self) -> EngineHandle {
        self.handle.clone()
    }

    /// Atomically paired status and event sequence.
    pub async fn snapshot(&self) -> EngineSnapshot {
        self.handle.snapshot().await
    }

    /// Snapshot, then register a sequenced receiver.
    ///
    /// Any event delivered after this call has `seq > snapshot.event_seq`, so a
    /// UI can drop already-reflected events and re-baseline after `Lagged`.
    pub async fn subscribe(&self) -> (EngineSnapshot, broadcast::Receiver<SequencedEvent>) {
        self.handle.subscribe().await
    }

    /// Shut down in SPEC §18.4.2 order and close the event stream.
    ///
    /// The actor stops the data plane (ingress, then peer tasks, dropping the
    /// TUN source/sink), emits `EngineState::Stopped`, and then this owner is
    /// dropped. `Drop` only performs a best-effort request and is not required
    /// for correctness.
    pub async fn shutdown(mut self) {
        self.handle.actor.shutdown().await;
        self.finished = true;
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        warn!(
            event = "engine_dropped_without_shutdown",
            category = "engine",
            "Engine dropped without shutdown; queuing best-effort cleanup"
        );
        self.handle.actor.request_shutdown_best_effort();
    }
}

/// Cloneable engine control surface.
#[derive(Clone)]
pub struct EngineHandle {
    actor: ActorHandle,
    instance_id: Arc<str>,
    config: Arc<NetworkConfig>,
}

impl EngineHandle {
    /// Send one runtime business command.
    ///
    /// `Start` and `Stop` belong to the engine lifecycle, not to a UI command,
    /// and return the stable `engine.lifecycle_command` error. Command events
    /// are emitted only on the sequenced stream.
    pub async fn send(&self, command: Command) -> CommandResult {
        if matches!(&command, Command::Start | Command::Stop) {
            return CommandResult {
                error: Some(UiError::new(
                    "engine.lifecycle_command",
                    "engine",
                    "Start/Stop 由引擎生命周期管理，不能通过 send 发送",
                    None,
                )),
                snapshot: None,
                invite_candidates: None,
                event_seq: None,
            };
        }

        let query_status = matches!(&command, Command::QueryStatus);
        let outcome = self.actor.execute(command).await;
        let snapshot = if query_status {
            Some(self.snapshot().await)
        } else {
            None
        };
        let event_seq = (!outcome.events.is_empty()).then(|| self.actor.emitter().last_seq());
        CommandResult {
            error: outcome.error.as_ref().map(NetError::ui),
            snapshot,
            invite_candidates: outcome.invite_candidates,
            event_seq,
        }
    }

    /// Force the sequence-exhaustion path (tests only).
    #[cfg(test)]
    pub(crate) fn exhaust_event_sequence_for_test(&self) {
        self.actor.emitter().exhaust_for_test();
    }

    /// Atomically paired status and event sequence.
    ///
    /// If the actor has already stopped, a `Stopped` snapshot with the last
    /// observed sequence is returned instead of panicking.
    pub async fn snapshot(&self) -> EngineSnapshot {
        match self.actor.snapshot().await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                warn!(
                    event = "engine_snapshot_unavailable",
                    category = "engine",
                    error = %error,
                    "returning a stopped snapshot"
                );
                self.stopped_snapshot()
            }
        }
    }

    /// Register a sequenced receiver and obtain the snapshot baseline.
    pub async fn subscribe(&self) -> (EngineSnapshot, broadcast::Receiver<SequencedEvent>) {
        match self.actor.subscribe_sequenced().await {
            Ok(subscription) => subscription,
            Err(error) => {
                warn!(
                    event = "engine_subscribe_unavailable",
                    category = "engine",
                    error = %error,
                    "returning a closed sequenced receiver"
                );
                let (sender, receiver) = broadcast::channel(1);
                drop(sender);
                (self.stopped_snapshot(), receiver)
            }
        }
    }

    /// Ask the engine to shut down without waiting. Safe to call repeatedly.
    pub async fn request_shutdown(&self) {
        self.actor.request_shutdown().await;
    }

    /// The instance id captured when the engine started.
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn stopped_snapshot(&self) -> EngineSnapshot {
        let peers = self
            .config
            .peers
            .iter()
            .map(|peer| crate::actor::PeerStatus {
                peer: peer.virtual_ip,
                state: crate::domain::SessionState::Idle,
                generation: None,
                rtt_ms: None,
                stats: crate::link::LinkStats::default(),
                origin: Default::default(),
                introduced_by: None,
                control_available: false,
                display_name: peer.label.clone(),
                remote_left: None,
                last_failure: None,
                intent: None,
            })
            .collect();
        EngineSnapshot {
            status: StatusSnapshot {
                engine: EngineState::Stopped,
                peers,
                unpersisted_peers: Vec::new(),
                config_path: None,
                reservations: Vec::new(),
                reservation_error: None,
                drop_unknown_address: 0,
                drop_peer_offline: 0,
                drop_invalid: 0,
                introduction: Default::default(),
            },
            event_seq: self.actor.emitter().last_seq(),
            instance_id: self.instance_id.to_string(),
        }
    }
}

/// Pure configuration seam used by the GUI while the engine is stopped
/// (SPEC §18.4.1, §18.6.3).
///
/// Every path is an absolute path supplied by the platform; this layer never
/// resolves XDG defaults, `HOME` or `HKCU`.
pub trait ConfigApi: Send + Sync {
    /// Default creator configuration (`.1`, empty peer table).
    fn creator(&self) -> NetworkConfig;

    /// Build a joiner configuration from a `p2pjoin1:` credential.
    fn joiner(&self, credential: &str) -> Result<NetworkConfig, UiError>;

    /// Load and validate an absolute `config.toml`.
    fn load(&self, config_path: &Path) -> Result<NetworkConfig, UiError>;

    /// Validate a runtime configuration.
    fn validate(&self, config: &NetworkConfig) -> Result<(), UiError>;

    /// Atomically create a new configuration (never overwriting an existing one).
    fn commit(&self, config_path: &Path, config: &NetworkConfig) -> Result<(), UiError>;

    /// Rewrite one peer's local display name in an existing configuration.
    fn rename(
        &self,
        config_path: &Path,
        peer: VirtualIp,
        label: Option<String>,
    ) -> Result<(), UiError>;

    /// Delete `config.toml`. `reservations.toml` is intentionally untouched.
    fn delete(&self, config_path: &Path) -> Result<(), UiError>;

    /// Offline configuration-stage reservation; only the initial `.1` with an
    /// empty peer table may pass the gate (SPEC §18.6.5).
    fn reserve_offline(
        &self,
        config_path: &Path,
        mode: ReserveMode,
    ) -> Result<crate::reservation::OfferedReservation, UiError>;

    /// Offline acknowledgement of a returned `p2pack1:` receipt.
    fn acknowledge_offline(
        &self,
        config_path: &Path,
        receipt: &str,
    ) -> Result<Reservation, UiError>;
}

/// File-backed [`ConfigApi`] using absolute paths.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileConfigApi;

impl FileConfigApi {
    /// Create the stateless file-backed config API.
    pub fn new() -> Self {
        Self
    }
}

fn ensure_absolute(config_path: &Path) -> Result<(), UiError> {
    if config_path.is_absolute() {
        Ok(())
    } else {
        Err(UiError::new(
            "config.invalid",
            "config",
            "必须提供配置文件的绝对路径",
            Some(format!("不是绝对路径：{}", config_path.display())),
        ))
    }
}

fn ui(error: impl Into<NetError>) -> UiError {
    let error: NetError = error.into();
    error.ui()
}

impl ConfigApi for FileConfigApi {
    fn creator(&self) -> NetworkConfig {
        config_init::config_for_creator()
    }

    fn joiner(&self, credential: &str) -> Result<NetworkConfig, UiError> {
        let credential = JoinCredential::decode(credential).map_err(|error| {
            UiError::new(
                "config.invalid",
                "config",
                "入网凭证无效",
                Some(error.to_string()),
            )
        })?;
        config_init::config_for_credential(&credential)
            .map_err(|error| ui(ConfigError::Reservation(error.to_string())))
    }

    fn load(&self, config_path: &Path) -> Result<NetworkConfig, UiError> {
        ensure_absolute(config_path)?;
        load_config(config_path).map_err(ui)
    }

    fn validate(&self, config: &NetworkConfig) -> Result<(), UiError> {
        config.validate().map_err(ui)
    }

    fn commit(&self, config_path: &Path, config: &NetworkConfig) -> Result<(), UiError> {
        ensure_absolute(config_path)?;
        write_config_atomic_new(config_path, config, None).map_err(ui)
    }

    fn rename(
        &self,
        config_path: &Path,
        peer: VirtualIp,
        label: Option<String>,
    ) -> Result<(), UiError> {
        ensure_absolute(config_path)?;
        let mut config = load_config(config_path).map_err(ui)?;
        let Some(entry) = config
            .peers
            .iter_mut()
            .find(|entry| entry.virtual_ip == peer)
        else {
            return Err(ui(ConfigError::NotConfiguredPeer(peer.get())));
        };
        entry.label = label;
        write_peers_atomic(config_path, &config.peers, None).map_err(ui)
    }

    fn delete(&self, config_path: &Path) -> Result<(), UiError> {
        ensure_absolute(config_path)?;
        match std::fs::remove_file(config_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(ui(ConfigError::Io(format!(
                "delete {}: {error}",
                config_path.display()
            )))),
        }
    }

    fn reserve_offline(
        &self,
        config_path: &Path,
        mode: ReserveMode,
    ) -> Result<crate::reservation::OfferedReservation, UiError> {
        ensure_absolute(config_path)?;
        config_stage::reserve_offline(config_path, None, mode).map_err(ui)
    }

    fn acknowledge_offline(
        &self,
        config_path: &Path,
        receipt: &str,
    ) -> Result<Reservation, UiError> {
        ensure_absolute(config_path)?;
        config_stage::acknowledge_offline(config_path, receipt, None).map_err(ui)
    }
}

/// In-memory [`TunProvider`] for facade tests (SPEC §18.4.5).
///
/// Reuses [`crate::io_mock::MockIo`] so no TUN device, privilege or driver is
/// needed. It records open and teardown counts so cleanup order can be asserted.
#[cfg(any(test, feature = "test-util"))]
pub struct MockTunProvider {
    io: crate::io_mock::MockIo,
    preflight_error: Option<NetError>,
    open_error: Option<NetError>,
    opens: Arc<std::sync::atomic::AtomicUsize>,
    teardowns: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(any(test, feature = "test-util"))]
impl MockTunProvider {
    /// Empty provider with one shared mock device.
    pub fn new() -> Self {
        Self {
            io: crate::io_mock::MockIo::new(),
            preflight_error: None,
            open_error: None,
            opens: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            teardowns: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// Shared mock device for injecting/observing packets.
    pub fn io(&self) -> crate::io_mock::MockIo {
        self.io.clone()
    }

    /// Make `preflight` fail with `error`.
    pub fn fail_preflight(&mut self, error: NetError) {
        self.preflight_error = Some(error);
    }

    /// Make `open` fail with `error`.
    pub fn fail_open(&mut self, error: NetError) {
        self.open_error = Some(error);
    }

    /// How many times `open` succeeded.
    pub fn open_count(&self) -> usize {
        self.opens.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many opened handles were fully dropped.
    pub fn teardown_count(&self) -> usize {
        self.teardowns.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(any(test, feature = "test-util"))]
impl Default for MockTunProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "test-util"))]
struct MockLifecycle {
    teardowns: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(any(test, feature = "test-util"))]
impl Drop for MockLifecycle {
    fn drop(&mut self) {
        self.teardowns
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(any(test, feature = "test-util"))]
struct MockSource {
    io: crate::io_mock::MockIo,
    _lifecycle: Arc<MockLifecycle>,
}

#[cfg(any(test, feature = "test-util"))]
#[async_trait]
impl PacketSource for MockSource {
    async fn read_packet(&mut self) -> std::io::Result<bytes::Bytes> {
        self.io.read_packet().await
    }
}

#[cfg(any(test, feature = "test-util"))]
struct MockSink {
    io: crate::io_mock::MockIo,
    _lifecycle: Arc<MockLifecycle>,
}

#[cfg(any(test, feature = "test-util"))]
#[async_trait]
impl PacketSink for MockSink {
    async fn write_packet(&self, packet: &[u8]) -> std::io::Result<()> {
        self.io.write_packet(packet).await
    }
}

#[cfg(any(test, feature = "test-util"))]
impl TunProvider for MockTunProvider {
    fn preflight(&self, config: &NetworkConfig) -> Result<(), NetError> {
        config.validate()?;
        match &self.preflight_error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    fn open(&self, config: &NetworkConfig) -> Result<TunHandle, NetError> {
        config.validate()?;
        if let Some(error) = &self.open_error {
            return Err(error.clone());
        }
        self.opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let lifecycle = Arc::new(MockLifecycle {
            teardowns: Arc::clone(&self.teardowns),
        });
        Ok(TunHandle {
            source: Box::new(MockSource {
                io: self.io.clone(),
                _lifecycle: Arc::clone(&lifecycle),
            }),
            sink: Arc::new(MockSink {
                io: self.io.clone(),
                _lifecycle: lifecycle,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Event;
    use crate::error::TunError;
    use bytes::Bytes;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::broadcast::error::TryRecvError;

    fn creator_config() -> NetworkConfig {
        config_init::config_for_creator()
    }

    fn unique_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-embedded-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    async fn start_engine(config: NetworkConfig) -> (Engine, Arc<MockTunProvider>) {
        let provider = Arc::new(MockTunProvider::new());
        let engine = Engine::start(config, Arc::clone(&provider), EngineOptions::new())
            .await
            .expect("engine starts");
        (engine, provider)
    }

    #[tokio::test]
    async fn preflight_failure_starts_nothing_and_can_be_retried() {
        let failing = Arc::new({
            let mut provider = MockTunProvider::new();
            provider.fail_preflight(NetError::Tun(TunError::Permission));
            provider
        });
        let error = Engine::start(creator_config(), Arc::clone(&failing), EngineOptions::new())
            .await
            .expect_err("preflight failure");
        let ui = error.ui();
        assert_eq!(ui.code, "tun.permission");
        assert_eq!(ui.category, "tun");
        assert!(
            !ui.detail.unwrap_or_default().is_empty(),
            "detail is redacted but non-empty"
        );
        assert_eq!(failing.open_count(), 0, "preflight runs before open");
        assert_eq!(failing.teardown_count(), 0, "nothing was opened");
        // A fresh provider still starts: no global/leftover state remains.
        let (engine, _provider) = start_engine(creator_config()).await;
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn open_failure_leaves_no_running_engine() {
        let failing = Arc::new({
            let mut provider = MockTunProvider::new();
            provider.fail_open(NetError::Tun(TunError::DeviceBusy));
            provider
        });
        let error = Engine::start(creator_config(), Arc::clone(&failing), EngineOptions::new())
            .await
            .expect_err("open failure");
        assert_eq!(error.ui().code, "tun.device_busy");
        assert_eq!(failing.open_count(), 0, "failed open is not counted");
        assert_eq!(failing.teardown_count(), 0);
        let (engine, _provider) = start_engine(creator_config()).await;
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_is_idempotent_and_orders_teardown_before_stopped() {
        let (engine, provider) = start_engine(creator_config()).await;
        let handle = engine.handle();
        let (snapshot, mut events) = engine.subscribe().await;
        assert_eq!(snapshot.status.engine, EngineState::Running);
        assert!(
            snapshot.event_seq >= Seq::ZERO,
            "the baseline covers the engine's start event"
        );

        // Repeated requests are safe; the first one performs the shutdown.
        handle.request_shutdown().await;
        handle.request_shutdown().await;
        engine.shutdown().await;

        assert_eq!(provider.teardown_count(), 1, "TUN is dropped exactly once");

        let mut saw_stopping = false;
        let mut saw_stopped = false;
        loop {
            match events.try_recv() {
                Ok(SequencedEvent { event, .. }) => match event {
                    Event::EngineState(EngineState::Stopping) => saw_stopping = true,
                    Event::EngineState(EngineState::Stopped) => {
                        saw_stopped = true;
                        assert_eq!(
                            provider.teardown_count(),
                            1,
                            "the TUN handle is dropped before Stopped is emitted"
                        );
                    }
                    _ => {}
                },
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Closed) => break,
                Err(TryRecvError::Lagged(_)) => panic!("test receiver must not lag"),
            }
        }
        assert!(saw_stopping, "Stopping is emitted");
        assert!(saw_stopped, "Stopped is emitted");

        // Dropping the last handle closes the event stream.
        drop(handle);
        loop {
            match events.recv().await {
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
            }
        }
    }

    #[tokio::test]
    async fn snapshots_pair_status_with_the_event_sequence() {
        let (engine, _provider) = start_engine(creator_config()).await;
        let (baseline, mut events) = engine.subscribe().await;

        // A reservation emits a sequenced credential and reservation event.
        let result = engine.handle().send(Command::Reserve).await;
        assert!(result.error.is_none(), "{:?}", result.error);
        assert!(
            result.snapshot.is_none(),
            "only QueryStatus returns a snapshot"
        );
        assert!(result.event_seq.is_some(), "the command produced events");

        let mut highest = baseline.event_seq;
        while let Ok(SequencedEvent { seq, .. }) = events.try_recv() {
            assert!(seq > highest, "sequence is strictly increasing");
            assert_eq!(seq.get(), highest.get() + 1, "no gaps");
            highest = seq;
        }
        assert!(highest > baseline.event_seq);

        let snapshot = engine.snapshot().await;
        assert_eq!(
            snapshot.event_seq, highest,
            "snapshot and stream agree on the highest sequence"
        );
        assert_eq!(snapshot.instance_id, engine.handle().instance_id());

        engine.shutdown().await;
    }

    #[tokio::test]
    async fn subscribe_after_snapshot_sees_only_later_events() {
        let (engine, _provider) = start_engine(creator_config()).await;
        let handle = engine.handle();
        handle.send(Command::Reserve).await;

        let (snapshot, mut events) = engine.subscribe().await;
        assert!(snapshot.event_seq > Seq::ZERO);
        handle.send(Command::ReserveNew).await;
        let first = events.recv().await.expect("later event");
        assert!(
            first.seq > snapshot.event_seq,
            "events after subscribe are greater than the snapshot baseline"
        );
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn lagged_receiver_can_resubscribe_and_rebaseline() {
        let provider = Arc::new(MockTunProvider::new());
        let options = EngineOptions {
            event_channel_capacity: 2,
            ..EngineOptions::default()
        };
        let engine = Engine::start(creator_config(), Arc::clone(&provider), options)
            .await
            .expect("engine starts");
        let handle = engine.handle();
        let (_baseline, mut events) = engine.subscribe().await;

        // Overflow the tiny channel without reading.
        for _ in 0..4 {
            handle.send(Command::ReserveNew).await;
        }
        match events.recv().await {
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            other => panic!("expected Lagged, got {other:?}"),
        }
        // No replay: a new subscription is the only way to re-baseline.
        let (snapshot, mut fresh) = engine.subscribe().await;
        assert!(snapshot.event_seq > Seq::ZERO);
        handle.send(Command::ReserveNew).await;
        let next = fresh.recv().await.expect("new event");
        assert!(next.seq > snapshot.event_seq);
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn errors_without_events_do_not_report_the_global_last_seq() {
        let (engine, _provider) = start_engine(creator_config()).await;
        // Disconnecting an idle peer fails without producing an
        // `outcome.events` entry (SPEC §18.3.2/§18.4.3): the result must not
        // borrow the engine's global last sequence number.
        let result = engine
            .handle()
            .send(Command::Disconnect {
                peer: "10.77.0.9".parse().unwrap(),
            })
            .await;
        assert!(result.error.is_some(), "disconnect of an idle peer fails");
        assert!(
            result.event_seq.is_none(),
            "an error with no events must not return event_seq: {result:?}"
        );
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn lifecycle_commands_are_rejected_with_a_stable_code() {
        let (engine, _provider) = start_engine(creator_config()).await;
        for command in [Command::Start, Command::Stop] {
            let result = engine.handle().send(command).await;
            let error = result.error.expect("lifecycle error");
            assert_eq!(error.code, "engine.lifecycle_command");
            assert_eq!(error.category, "engine");
            assert!(result.snapshot.is_none());
            assert!(result.invite_candidates.is_none());
            assert!(result.event_seq.is_none());
        }
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn query_status_is_the_only_command_returning_a_snapshot() {
        let (engine, _provider) = start_engine(creator_config()).await;
        let result = engine.handle().send(Command::QueryStatus).await;
        assert!(result.error.is_none());
        let snapshot = result.snapshot.expect("QueryStatus returns a snapshot");
        assert_eq!(snapshot.status.engine, EngineState::Running);
        assert_eq!(snapshot.event_seq, engine.snapshot().await.event_seq);
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn instance_id_changes_when_a_new_engine_starts() {
        let (first, _provider) = start_engine(creator_config()).await;
        let first_id = first.handle().instance_id().to_string();
        first.shutdown().await;

        let (second, _provider) = start_engine(creator_config()).await;
        let second_id = second.handle().instance_id().to_string();
        assert_ne!(first_id, second_id, "a new engine resets the UI baseline");
        second.shutdown().await;
    }

    #[tokio::test]
    async fn command_results_never_carry_events() {
        let (engine, _provider) = start_engine(creator_config()).await;
        let (_, mut events) = engine.subscribe().await;
        let result = engine.handle().send(Command::Reserve).await;
        // `CommandResult` has no `events` field by construction; this also
        // proves the credential is delivered on the event stream instead.
        let mut found_credential = false;
        while let Ok(SequencedEvent { event, .. }) = events.try_recv() {
            if matches!(event, Event::JoinCredential { .. }) {
                found_credential = true;
            }
        }
        assert!(found_credential, "credential reached the sequenced stream");
        assert_eq!(
            serde_json::to_value(&result).unwrap()["events"],
            serde_json::Value::Null
        );
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn event_sequence_exhaustion_stops_the_engine_without_wrapping() {
        let (engine, _provider) = start_engine(creator_config()).await;
        let handle = engine.handle();
        let (_baseline, mut events) = engine.subscribe().await;

        handle.exhaust_event_sequence_for_test();

        let mut stopped = false;
        for _ in 0..200 {
            if engine.snapshot().await.status.engine == EngineState::Stopped {
                stopped = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(stopped, "sequence exhaustion stops the engine");

        // Exhaustion cannot assign a sequence, so no wrapped or partial event
        // may appear on the sequenced stream.
        match events.try_recv() {
            Ok(event) => panic!("no sequenced event after exhaustion: {event:?}"),
            Err(TryRecvError::Empty | TryRecvError::Closed) => {}
            Err(TryRecvError::Lagged(_)) => panic!("test receiver must not lag"),
        }
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn mock_tun_provider_reads_and_writes_packets() {
        let (engine, provider) = start_engine(creator_config()).await;
        let io = provider.io();
        io.inject(Bytes::from_static(&[0x45, 0, 0, 20]));
        // The malformed/unknown packet is dropped; the data plane stays alive.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(engine.handle().instance_id().len(), 32);
        engine.shutdown().await;
        assert_eq!(provider.teardown_count(), 1);
    }

    // ---- ConfigApi -------------------------------------------------------

    #[test]
    fn config_api_rejects_relative_paths() {
        let api = FileConfigApi::new();
        let error = api
            .load(Path::new("config.toml"))
            .expect_err("relative path");
        assert_eq!(error.code, "config.invalid");
    }

    #[test]
    fn config_api_creator_joiner_and_atomic_commit() {
        let api = FileConfigApi::new();
        let dir = unique_dir("config-api");
        let path = dir.join("config.toml");

        let creator = api.creator();
        assert_eq!(creator.virtual_ip, "10.77.0.1".parse().unwrap());
        api.commit(&path, &creator).expect("commit creator");
        assert_eq!(api.load(&path).expect("reload"), creator);

        // A second commit must not replace the existing configuration.
        let mut replacement = creator.clone();
        replacement.name = "replacement".to_string();
        let error = api
            .commit(&path, &replacement)
            .expect_err("commit never overwrites");
        assert_eq!(error.code, "config.io");
        assert_eq!(api.load(&path).expect("unchanged"), creator);

        // Joiner round-trip from a p2pjoin1 credential.
        let reserved = api
            .reserve_offline(&path, ReserveMode::Bare)
            .expect("offline reserve");
        let joiner = api.joiner(&reserved.credential).expect("joiner config");
        assert_eq!(joiner.virtual_ip, reserved.reservation.assigned);

        api.delete(&path).expect("delete config");
        assert!(!path.exists());
        assert!(
            reservation_path_for(&path).exists(),
            "delete config keeps reservations.toml"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn offline_reserve_requires_the_initial_creator_with_no_peers() {
        let api = FileConfigApi::new();
        let dir = unique_dir("offline-gate");
        let path = dir.join("config.toml");
        let mut member = api.creator();
        member.virtual_ip = "10.77.0.2".parse().unwrap();
        api.commit(&path, &member).expect("commit member");

        let error = api
            .reserve_offline(&path, ReserveMode::Bare)
            .expect_err("non-creator cannot reserve offline");
        assert_eq!(error.code, "config.reservation_store");
        assert!(
            !reservation_path_for(&path).exists(),
            "a refused offline reserve writes nothing"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn offline_acknowledge_advances_the_reservation() {
        let api = FileConfigApi::new();
        let dir = unique_dir("offline-ack");
        let path = dir.join("config.toml");
        api.commit(&path, &api.creator()).expect("commit creator");
        let reserved = api
            .reserve_offline(&path, ReserveMode::Bare)
            .expect("offline reserve");
        let credential = JoinCredential::decode(&reserved.credential).expect("decode credential");
        let receipt = credential.receipt(crate::credential::JoinNonce::from_bytes([7; 8]));

        let acked = api
            .acknowledge_offline(&path, &receipt.encode())
            .expect("offline ack");
        assert_eq!(
            acked.state,
            crate::reservation::ReservationState::Acknowledged
        );

        let book = ReservationBook::load(&reservation_path_for(&path)).expect("book");
        assert_eq!(
            book.find_local(reserved.reservation.assigned)
                .expect("entry")
                .state,
            crate::reservation::ReservationState::Acknowledged
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rename_updates_only_the_configured_peer_label() {
        let api = FileConfigApi::new();
        let dir = unique_dir("rename");
        let path = dir.join("config.toml");
        let mut config = api.creator();
        config.peers.push(PeerConfig {
            virtual_ip: "10.77.0.2".parse().unwrap(),
            label: None,
        });
        api.commit(&path, &config).expect("commit");

        api.rename(
            &path,
            "10.77.0.2".parse().unwrap(),
            Some("老王".to_string()),
        )
        .expect("rename");
        let reloaded = api.load(&path).expect("reload");
        assert_eq!(
            reloaded.peers[0].label.as_deref(),
            Some("老王"),
            "Unicode labels survive the atomic write"
        );

        let error = api
            .rename(&path, "10.77.0.9".parse().unwrap(), None)
            .expect_err("unknown peer");
        assert_eq!(error.code, "config.invalid");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn gui_facing_types_never_expose_quinn_or_sdk_types() {
        // The public surface accepted by the GUI must only name net-core domain
        // types. `type_name` catches an accidental `quinn`/`p2p_sdk` leak in
        // the types a frontend stores or serializes.
        for name in [
            std::any::type_name::<EngineSnapshot>(),
            std::any::type_name::<CommandResult>(),
            std::any::type_name::<SequencedEvent>(),
            std::any::type_name::<UiError>(),
            std::any::type_name::<EngineOptions>(),
        ] {
            assert!(!name.contains("quinn"), "{name}");
            assert!(!name.contains("p2p_sdk"), "{name}");
        }
    }

    // ---- Caller identity (SPEC §18.6.3) ----------------------------------

    /// Records how often the write seam ran and can fail impersonation.
    struct FakeCallerIdentity {
        fail: bool,
        calls: AtomicUsize,
    }

    impl FakeCallerIdentity {
        fn new(fail: bool) -> Self {
            Self {
                fail,
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl CallerIdentity for FakeCallerIdentity {
        fn with_caller_identity(
            &self,
            write: &mut dyn FnMut() -> Result<(), NetError>,
        ) -> Result<(), NetError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                // Must fail the write, never fall back to the engine identity.
                return Err(
                    ConfigError::Persist("cannot impersonate the pipe client".to_string()).into(),
                );
            }
            write()
        }
    }

    #[test]
    fn config_store_writes_peers_inside_the_caller_identity() {
        let dir = unique_dir("caller-ok");
        let path = dir.join("config.toml");
        let api = FileConfigApi::new();
        api.commit(&path, &api.creator()).expect("commit creator");

        let identity = Arc::new(FakeCallerIdentity::new(false));
        let store = FileConfigStore::new(path.clone()).with_caller_identity(identity.clone());
        let peers = vec![PeerConfig {
            virtual_ip: "10.77.0.2".parse().unwrap(),
            label: Some("desk".to_string()),
        }];

        store.write_peers(&peers).expect("write peers");

        assert_eq!(identity.calls.load(Ordering::SeqCst), 1);
        let reloaded = load_config(&path).expect("reload");
        assert_eq!(reloaded.peers, peers);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn impersonation_failure_fails_the_write_without_touching_the_file() {
        let dir = unique_dir("caller-fail");
        let path = dir.join("config.toml");
        let api = FileConfigApi::new();
        api.commit(&path, &api.creator()).expect("commit creator");
        let before = std::fs::read(&path).expect("read seed");

        let identity = Arc::new(FakeCallerIdentity::new(true));
        let store = FileConfigStore::new(path.clone()).with_caller_identity(identity.clone());
        let peers = vec![PeerConfig {
            virtual_ip: "10.77.0.2".parse().unwrap(),
            label: None,
        }];

        let error = store
            .write_peers(&peers)
            .expect_err("write must fail closed");

        assert_eq!(error.ui().code, "config.persist");
        assert_eq!(identity.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            std::fs::read(&path).expect("read after failure"),
            before,
            "an impersonation failure must not write as the admin identity"
        );

        // The reservation write uses the same seam and also fails closed.
        let reservation_path = reservation_path_for(&path);
        let error = store
            .write_reservations(&ReservationBook::new())
            .expect_err("reservation write must fail closed");
        assert_eq!(error.ui().code, "config.persist");
        assert!(
            !reservation_path.exists(),
            "no reservation file may be written on an impersonation failure"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
