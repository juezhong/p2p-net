//! Data-plane engine: TUN ingress routing and one egress task per peer
//! (SPEC §5.2, §5.3, §6.3.1, §6.4).
//!
//! [`spawn_data_plane`] starts a single ingress task that reads complete IPv4
//! packets from a [`PacketSource`] and routes them, by destination address,
//! into a bounded drop-oldest queue per peer. Each peer owns its
//! `Box<dyn PacketLink>` in its own task, so `recv` can take `&mut self`;
//! that task alternates between draining the queue into `try_send` and
//! forwarding `recv` results to the shared [`PacketSink`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::{broadcast, watch, Notify};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, sleep_until, Instant, MissedTickBehavior};
use tracing::{info, warn};

use crate::config::{NetworkConfig, VirtualIp, MIN_MTU};
use crate::domain::{Event, GoingAwayReason, SessionState};
use crate::error::{NetError, TransportError, TunError};
use crate::event::EventEmitter;
use crate::io::{PacketSink, PacketSource};
use crate::link::{effective_mtu, LinkError, LinkState, LinkStats, PacketLink, SendError};
use crate::packet::{build_icmp_frag_needed, parse_ipv4, Ipv4Header};
use crate::util::{catch_panic, lock};

/// Per-peer egress queue capacity (SPEC §5.2).
pub const PEER_QUEUE_CAPACITY: usize = 256;
/// How often per-peer statistics are broadcast.
const STATS_INTERVAL: Duration = Duration::from_secs(1);
/// How long packets are buffered while a link is reconnecting (SPEC §9.4).
const RECONNECT_BUFFER: Duration = Duration::from_millis(50);

/// Whether the ingress path may buffer a packet for a peer whose link is not
/// currently usable (SPEC §6.3, §9.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReconnectPhase {
    /// The link is connected (or still being established): packets may queue.
    Accepting,
    /// The link is reconnecting and packets are buffered until `deadline`.
    Buffering { deadline: Instant },
    /// The 50 ms buffer expired while reconnecting: drop packets immediately.
    Expired,
}

impl ReconnectPhase {
    fn initial(state: LinkState) -> Self {
        match state {
            LinkState::Reconnecting { .. } => Self::Buffering {
                deadline: Instant::now() + RECONNECT_BUFFER,
            },
            _ => Self::Accepting,
        }
    }
}

/// Handle to a running data plane.
pub struct DataPlaneHandle {
    inner: Arc<DataPlaneShared>,
    ingress: Mutex<Option<JoinHandle<()>>>,
}

struct DataPlaneShared {
    config: NetworkConfig,
    sink: Arc<dyn PacketSink>,
    events: EventEmitter,
    peers: Mutex<HashMap<VirtualIp, PeerRuntime>>,
    /// Addresses that belong to the address book (configured peers, active
    /// reservations, and every peer that ever entered the data plane).
    ///
    /// Used only to explain a drop: a packet to one of these addresses while
    /// no runtime exists is a peer-offline drop, not an unknown address.
    known_addresses: Mutex<HashSet<VirtualIp>>,
    stop: watch::Sender<bool>,
    /// Data-plane-wide counter: the destination is not in the address book.
    drop_unknown_address: AtomicU64,
    /// Data-plane-wide counter: a known peer address has no active session.
    drop_peer_offline: AtomicU64,
    /// Data-plane-wide counter: an invalid packet has no peer to charge.
    drop_invalid: AtomicU64,
}

struct PeerRuntime {
    queue: Arc<PacketQueue>,
    signal: Arc<Notify>,
    stop: watch::Sender<bool>,
    alive: Arc<AtomicBool>,
    stats: Arc<Mutex<LinkStats>>,
    max_packet_size: Arc<AtomicUsize>,
    reconnect: Arc<Mutex<ReconnectPhase>>,
    join: JoinHandle<()>,
}

/// Bounded FIFO that drops its oldest element when full.
#[derive(Debug)]
struct PacketQueue {
    packets: Mutex<VecDeque<Bytes>>,
    capacity: usize,
}

impl PacketQueue {
    fn new(capacity: usize) -> Self {
        Self {
            packets: Mutex::new(VecDeque::with_capacity(capacity)),
            capacity,
        }
    }

    /// Enqueue `packet`, dropping the oldest when the queue is full.
    /// Returns `true` when an old packet was dropped.
    fn push(&self, packet: Bytes) -> bool {
        let mut packets = lock(&self.packets);
        let dropped = if packets.len() >= self.capacity {
            packets.pop_front();
            true
        } else {
            false
        };
        packets.push_back(packet);
        dropped
    }

    fn pop(&self) -> Option<Bytes> {
        lock(&self.packets).pop_front()
    }

    /// Drop every queued packet and return how many were discarded.
    fn clear_count(&self) -> usize {
        let mut packets = lock(&self.packets);
        let dropped = packets.len();
        packets.clear();
        dropped
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.packets).len()
    }
}

impl DataPlaneHandle {
    /// Attach (or replace) the link for `peer`.
    pub fn add_peer(&self, peer: VirtualIp, link: Box<dyn PacketLink>) {
        self.remember_address(peer);
        let initial_state = *link.subscribe_state().borrow();
        let link_stats = link.stats();
        let max_packet_size = link.max_packet_size();
        let generation = generation_of(initial_state);
        let effective_mtu = effective_mtu(self.inner.config.mtu, max_packet_size);

        let stats = Arc::new(Mutex::new(LinkStats {
            generation,
            effective_mtu,
            rtt_ms: link_stats.rtt_ms,
            ..LinkStats::default()
        }));
        let queue = Arc::new(PacketQueue::new(PEER_QUEUE_CAPACITY));
        let signal = Arc::new(Notify::new());
        let (stop, stop_rx) = watch::channel(false);
        let alive = Arc::new(AtomicBool::new(true));
        let max_packet_size_shared = Arc::new(AtomicUsize::new(max_packet_size));
        let reconnect = Arc::new(Mutex::new(ReconnectPhase::initial(initial_state)));

        let context = PeerContext {
            peer,
            queue: Arc::clone(&queue),
            signal: Arc::clone(&signal),
            stop: stop_rx,
            global_stop: self.inner.stop.subscribe(),
            stats: Arc::clone(&stats),
            max_packet_size: Arc::clone(&max_packet_size_shared),
            reconnect: Arc::clone(&reconnect),
            alive: Arc::clone(&alive),
            sink: Arc::clone(&self.inner.sink),
            events: self.inner.events.clone(),
            config_mtu: self.inner.config.mtu,
        };
        let global_stop = self.inner.stop.clone();
        let join = tokio::spawn(peer_task(link, context, global_stop));

        let runtime = PeerRuntime {
            queue,
            signal,
            stop,
            alive,
            stats,
            max_packet_size: max_packet_size_shared,
            reconnect,
            join,
        };
        let previous = lock(&self.inner.peers).insert(peer, runtime);
        if let Some(previous) = previous {
            previous.alive.store(false, Ordering::Release);
            let _ = previous.stop.send(true);
        }
    }

    /// Stop the task for `peer`, if any. The link is shut down by that task.
    pub fn remove_peer(&self, peer: VirtualIp) {
        let runtime = lock(&self.inner.peers).remove(&peer);
        if let Some(runtime) = runtime {
            runtime.alive.store(false, Ordering::Release);
            let _ = runtime.stop.send(true);
        }
    }

    /// Snapshot the current counters for `peer`.
    pub fn stats(&self, peer: VirtualIp) -> Option<LinkStats> {
        let peers = lock(&self.inner.peers);
        peers.get(&peer).map(|runtime| *lock(&runtime.stats))
    }

    /// Total packets dropped because the destination is not in the address
    /// book (configured peers, known reservations and previously seen peers).
    ///
    /// Unknown addresses have no peer, so this counter is data-plane-wide
    /// rather than part of any one [`LinkStats`].
    pub fn drop_unknown_address(&self) -> u64 {
        self.inner.drop_unknown_address.load(Ordering::Relaxed)
    }

    /// Total packets dropped because a known peer address has no active
    /// session (idle, pairing, closed or failed).
    ///
    /// These drops have no live link to charge, so the counter is
    /// data-plane-wide rather than part of any one [`LinkStats`].
    pub fn drop_peer_offline(&self) -> u64 {
        self.inner.drop_peer_offline.load(Ordering::Relaxed)
    }

    /// Add `peer` to the address book used for drop classification.
    ///
    /// The actor calls this for configured peers, active reservations and
    /// roster members so a packet to a known-but-offline address is reported
    /// as a peer-offline drop rather than an unknown address.
    pub fn remember_address(&self, peer: VirtualIp) {
        lock(&self.inner.known_addresses).insert(peer);
    }

    /// Total packets dropped because they were not valid IPv4.
    ///
    /// Invalid packets have no peer to charge, so this counter is
    /// data-plane-wide rather than part of any one [`LinkStats`].
    pub fn drop_invalid(&self) -> u64 {
        self.inner.drop_invalid.load(Ordering::Relaxed)
    }

    /// A cheap handle that can signal the data plane to stop.
    pub fn stop_sender(&self) -> watch::Sender<bool> {
        self.inner.stop.clone()
    }

    /// Stop ingress and every peer task, then wait for them to finish.
    pub async fn shutdown(self) {
        self.inner.stop.send_replace(true);

        let runtimes: Vec<PeerRuntime> = {
            let mut peers = lock(&self.inner.peers);
            peers.drain().map(|(_, runtime)| runtime).collect()
        };
        for runtime in runtimes {
            runtime.alive.store(false, Ordering::Release);
            let _ = runtime.stop.send(true);
            let _ = runtime.join.await;
        }

        let ingress = self
            .ingress
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(join) = ingress {
            let _ = join.await;
        }
    }
}

/// Start the data plane. The returned handle is the only control surface; the
/// ingress task keeps running until [`DataPlaneHandle::shutdown`] or a fatal
/// TUN failure.
///
/// The raw event sender keeps the Linux CLI's event channel unchanged. The
/// embedded engine uses [`spawn_data_plane_with_emitter`] so data-plane events
/// also receive sequence numbers (SPEC §18.4.3).
pub fn spawn_data_plane(
    config: &NetworkConfig,
    source: Box<dyn PacketSource>,
    sink: Arc<dyn PacketSink>,
    events: broadcast::Sender<Event>,
) -> DataPlaneHandle {
    spawn_data_plane_with_emitter(config, source, sink, EventEmitter::raw(events))
}

/// Start the data plane with a pre-built emitter (raw plus optional sequenced
/// channel).
pub(crate) fn spawn_data_plane_with_emitter(
    config: &NetworkConfig,
    source: Box<dyn PacketSource>,
    sink: Arc<dyn PacketSink>,
    events: EventEmitter,
) -> DataPlaneHandle {
    let (stop, _stop_rx) = watch::channel(false);
    let known_addresses = config.peers.iter().map(|peer| peer.virtual_ip).collect();
    let shared = Arc::new(DataPlaneShared {
        config: config.clone(),
        sink,
        events,
        peers: Mutex::new(HashMap::new()),
        known_addresses: Mutex::new(known_addresses),
        stop,
        drop_unknown_address: AtomicU64::new(0),
        drop_peer_offline: AtomicU64::new(0),
        drop_invalid: AtomicU64::new(0),
    });

    let ingress_shared = Arc::clone(&shared);
    let join = tokio::spawn(async move {
        if let Err(message) = catch_panic(ingress_loop(source, Arc::clone(&ingress_shared))).await {
            // A panic must stop the data plane and surface a fatal error so
            // `run` can clean up and exit 7 (SPEC §10.5).
            let _ = ingress_shared
                .events
                .send(Event::Error(NetError::fatal_panic(format!(
                    "ingress task panicked: {message}"
                ))));
            ingress_shared.stop.send_replace(true);
        }
    });
    DataPlaneHandle {
        inner: shared,
        ingress: Mutex::new(Some(join)),
    }
}

async fn ingress_loop(mut source: Box<dyn PacketSource>, shared: Arc<DataPlaneShared>) {
    let mut stop = shared.stop.subscribe();
    loop {
        if *stop.borrow() {
            break;
        }
        let read = tokio::select! {
            _ = stop.changed() => break,
            read = source.read_packet() => read,
        };
        match read {
            Ok(packet) => route_ingress(&shared, packet),
            Err(err) => {
                // A failing TUN read is as fatal as a failing write.
                let _ = shared
                    .events
                    .send(Event::Error(NetError::Tun(TunError::Io(err.to_string()))));
                shared.stop.send_replace(true);
                break;
            }
        }
    }
}

fn increment_drop(counter: &AtomicU64) {
    let current = counter.load(Ordering::Relaxed);
    counter.store(current.saturating_add(1), Ordering::Relaxed);
}

fn add_count(counter: &mut u64, amount: u64) {
    *counter = counter.saturating_add(amount);
}

fn route_ingress(shared: &DataPlaneShared, packet: Bytes) {
    let header = match parse_ipv4(&packet) {
        Ok(header) => header,
        Err(_) => {
            // SPEC §5.3: malformed packets are a counted drop. They have no
            // destination, so the counter is data-plane-wide.
            increment_drop(&shared.drop_invalid);
            return;
        }
    };
    let destination = match VirtualIp::new(header.destination) {
        Ok(destination) => destination,
        Err(_) => {
            increment_drop(&shared.drop_unknown_address);
            return;
        }
    };

    let peers = lock(&shared.peers);
    let Some(runtime) = peers.get(&destination) else {
        drop(peers);
        if lock(&shared.known_addresses).contains(&destination) {
            increment_drop(&shared.drop_peer_offline);
        } else {
            increment_drop(&shared.drop_unknown_address);
        }
        return;
    };
    if !runtime.alive.load(Ordering::Acquire) {
        drop(peers);
        increment_drop(&shared.drop_peer_offline);
        return;
    }

    // While reconnecting, the link has no usable size. Buffer for at most
    // 50 ms, then drop; this check must precede the MTU guard (SPEC §9.4).
    let now = Instant::now();
    let mut phase = lock(&runtime.reconnect);
    let gate = match *phase {
        ReconnectPhase::Accepting => None,
        ReconnectPhase::Buffering { deadline } if now < deadline => Some(false),
        ReconnectPhase::Buffering { .. } | ReconnectPhase::Expired => {
            *phase = ReconnectPhase::Expired;
            Some(true)
        }
    };
    drop(phase);
    match gate {
        Some(true) => {
            let dropped = runtime.queue.clear_count() as u64 + 1;
            add_count(&mut lock(&runtime.stats).drop_reconnecting, dropped);
            return;
        }
        Some(false) => {
            if runtime.queue.push(packet) {
                add_count(&mut lock(&runtime.stats).drop_queue_full, 1);
            }
            runtime.signal.notify_one();
            return;
        }
        None => {}
    }

    let effective = effective_mtu(
        shared.config.mtu,
        runtime.max_packet_size.load(Ordering::Relaxed),
    );
    if packet.len() > usize::from(effective) {
        {
            let mut stats = lock(&runtime.stats);
            add_count(&mut stats.drop_too_large, 1);
            stats.effective_mtu = effective;
        }
        reply_icmp_frag_needed(shared, &packet, &header, effective);
        return;
    }

    if runtime.queue.push(packet) {
        add_count(&mut lock(&runtime.stats).drop_queue_full, 1);
    }
    runtime.signal.notify_one();
}

/// Whether `source` belongs to this node's virtual /24.
fn is_in_virtual_subnet(shared: &DataPlaneShared, source: std::net::Ipv4Addr) -> bool {
    source.octets()[..3] == shared.config.virtual_ip.get().octets()[..3]
}

/// Send an ICMPv4 fragmentation-needed error for an oversized DF packet that
/// originated inside the virtual subnet (SPEC §5.2). The write runs in its own
/// task so a slow TUN sink never blocks the ingress read loop.
fn reply_icmp_frag_needed(
    shared: &DataPlaneShared,
    packet: &[u8],
    header: &Ipv4Header,
    effective_mtu: u16,
) {
    if !header.dont_fragment || !is_in_virtual_subnet(shared, header.source) {
        return;
    }
    let Some(icmp) = build_icmp_frag_needed(packet, shared.config.virtual_ip.get(), effective_mtu)
    else {
        return;
    };

    let sink = Arc::clone(&shared.sink);
    let events = shared.events.clone();
    let stop = shared.stop.clone();
    tokio::spawn(async move {
        if let Err(err) = sink.write_packet(&icmp).await {
            // A failing TUN write is fatal, exactly like a failing ingress read.
            let _ = events.send(Event::Error(NetError::Tun(TunError::Io(err.to_string()))));
            stop.send_replace(true);
        }
    });
}

struct PeerContext {
    peer: VirtualIp,
    queue: Arc<PacketQueue>,
    /// Coalescing wake-up for queued packets (never an unbounded queue).
    signal: Arc<Notify>,
    stop: watch::Receiver<bool>,
    global_stop: watch::Receiver<bool>,
    stats: Arc<Mutex<LinkStats>>,
    max_packet_size: Arc<AtomicUsize>,
    reconnect: Arc<Mutex<ReconnectPhase>>,
    alive: Arc<AtomicBool>,
    sink: Arc<dyn PacketSink>,
    events: EventEmitter,
    config_mtu: u16,
}

enum Wake {
    Stop,
    Signal,
    Received(Result<Bytes, LinkError>),
    State(Result<(), watch::error::RecvError>),
    ReconnectDeadline,
    Tick,
}

/// Run one peer task, containing a panic so the engine can stop cleanly.
async fn peer_task(
    link: Box<dyn PacketLink>,
    context: PeerContext,
    global_stop: watch::Sender<bool>,
) {
    let peer = context.peer;
    let alive = Arc::clone(&context.alive);
    let events = context.events.clone();
    let stop = global_stop.clone();
    if let Err(message) = catch_panic(peer_loop(link, context, global_stop)).await {
        alive.store(false, Ordering::Release);
        let _ = events.send(Event::Error(NetError::fatal_panic(format!(
            "peer {peer} task panicked: {message}"
        ))));
        stop.send_replace(true);
    }
}

async fn peer_loop(
    mut link: Box<dyn PacketLink>,
    mut context: PeerContext,
    global_stop: watch::Sender<bool>,
) {
    let mut state_rx = link.subscribe_state();
    let mut last_state = *state_rx.borrow_and_update();
    let mut last_session = SessionState::Idle;
    let mut failed = apply_state(link.as_ref(), &context, last_state, &mut last_session);

    let mut ticker = interval_at(Instant::now() + STATS_INTERVAL, STATS_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    while !failed && !matches!(last_state, LinkState::Closed | LinkState::RemoteLeft { .. }) {
        if *context.stop.borrow() || *context.global_stop.borrow() {
            break;
        }

        let reconnect_deadline = match *lock(&context.reconnect) {
            ReconnectPhase::Buffering { deadline } => Some(deadline),
            _ => None,
        };
        let reconnect_timer = async {
            match reconnect_deadline {
                Some(deadline) => sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };

        // `biased` makes a pending state change win over queued send signals,
        // so a reconnect is applied before any drain is attempted.
        let wake = tokio::select! {
            biased;
            _ = context.stop.changed() => Wake::Stop,
            _ = context.global_stop.changed() => Wake::Stop,
            changed = state_rx.changed() => Wake::State(changed),
            _ = context.signal.notified() => Wake::Signal,
            received = link.recv() => Wake::Received(received),
            _ = reconnect_timer => Wake::ReconnectDeadline,
            _ = ticker.tick() => Wake::Tick,
        };

        match wake {
            Wake::Stop => break,
            // Never hand packets to a link that is not connected: they stay
            // buffered until the reconnect deadline (SPEC §9.4).
            Wake::Signal => {
                if matches!(last_state, LinkState::Connected { .. }) {
                    drain_send_queue(link.as_ref(), &context);
                }
            }
            Wake::Received(Ok(packet)) => {
                if !handle_received(packet, &context, &global_stop).await {
                    break;
                }
            }
            Wake::Received(Err(LinkError::Closed)) => break,
            Wake::Received(Err(LinkError::Transport(message))) => {
                warn!(
                    peer = %context.peer,
                    event = "link_error",
                    category = "transport",
                    error = %message,
                    "peer link reported a transport error"
                );
                send_event(
                    &context.events,
                    Event::Error(NetError::Internal(format!(
                        "link transport error: {message}"
                    ))),
                );
                break;
            }
            Wake::State(Ok(())) => {
                let new_state = *state_rx.borrow_and_update();
                failed = apply_state(link.as_ref(), &context, new_state, &mut last_session);
                last_state = new_state;
                if !failed && matches!(last_state, LinkState::Connected { .. }) {
                    drain_send_queue(link.as_ref(), &context);
                }
            }
            Wake::State(Err(_)) => break,
            Wake::ReconnectDeadline => expire_reconnect_buffer(&context),
            Wake::Tick => {
                refresh_max_packet_size(
                    link.as_ref(),
                    &context.max_packet_size,
                    &context.stats,
                    context.config_mtu,
                );
                if let Some(error) =
                    mtu_guard_error(last_state, link.max_packet_size(), context.config_mtu)
                {
                    fail_peer(&context, error, &mut last_session);
                    failed = true;
                    break;
                }
                broadcast_stats(&context);
            }
        }
    }

    link.shutdown().await;
    context.alive.store(false, Ordering::Release);
    if !failed && last_session != SessionState::Closed {
        send_event(
            &context.events,
            Event::PeerState {
                peer: context.peer,
                state: SessionState::Closed,
            },
        );
    }
}

/// Drain the queue into non-blocking sends. The `link.recv` future from the
/// previous `select!` has been dropped by the time this runs.
fn drain_send_queue(link: &dyn PacketLink, context: &PeerContext) {
    for _ in 0..PEER_QUEUE_CAPACITY {
        let Some(packet) = context.queue.pop() else {
            return;
        };
        let len = packet.len();
        match link.try_send(packet) {
            Ok(()) => {
                let mut stats = lock(&context.stats);
                add_count(&mut stats.sent_packets, 1);
                add_count(&mut stats.sent_bytes, len as u64);
            }
            Err(SendError::TooLarge) => add_count(&mut lock(&context.stats).drop_too_large, 1),
            Err(SendError::Full) => add_count(&mut lock(&context.stats).drop_queue_full, 1),
            Err(SendError::Closed | SendError::Unsupported) => {
                add_count(&mut lock(&context.stats).drop_reconnecting, 1);
            }
        }
    }
}

/// Returns `false` when the sink failed and the data plane must stop.
async fn handle_received(
    packet: Bytes,
    context: &PeerContext,
    global_stop: &watch::Sender<bool>,
) -> bool {
    let effective = effective_mtu(
        context.config_mtu,
        context.max_packet_size.load(Ordering::Relaxed),
    );
    if packet.len() > usize::from(effective) {
        add_count(&mut lock(&context.stats).drop_too_large, 1);
        return true;
    }
    if parse_ipv4(&packet).is_err() {
        // SPEC §5.3: malformed packets received from a peer are counted.
        add_count(&mut lock(&context.stats).drop_invalid, 1);
        return true;
    }

    match context.sink.write_packet(&packet).await {
        Ok(()) => {
            let mut stats = lock(&context.stats);
            add_count(&mut stats.received_packets, 1);
            add_count(&mut stats.received_bytes, packet.len() as u64);
            true
        }
        Err(err) => {
            let _ = context
                .events
                .send(Event::Error(NetError::Tun(TunError::Io(err.to_string()))));
            global_stop.send_replace(true);
            false
        }
    }
}

/// Apply one link-state transition. Returns `true` when the peer failed
/// fatally and its task must stop.
fn apply_state(
    link: &dyn PacketLink,
    context: &PeerContext,
    new_state: LinkState,
    last_session: &mut SessionState,
) -> bool {
    let generation = generation_of(new_state);
    let max_packet_size = link.max_packet_size();
    context
        .max_packet_size
        .store(max_packet_size, Ordering::Relaxed);
    let effective = effective_mtu(context.config_mtu, max_packet_size);

    // `AuthenticationFailed`/`Stopped` is terminal (SPEC §6.4, §9.4): emit
    // exactly one error and stop this peer task.
    if matches!(new_state, LinkState::Failed { .. }) {
        fail_peer(
            context,
            NetError::Transport(TransportError::LinkClosed),
            last_session,
        );
        return true;
    }

    // Ticket 050: the bootstrap was lost and the local terminal window expired
    // while still reconnecting. This is terminal, but it is NOT a graceful
    // leave: report the specific reason so the CLI can ask for a manual
    // re-pair instead of claiming the peer left (SPEC §9.4).
    if matches!(new_state, LinkState::ReconnectExhausted { .. }) {
        fail_peer(
            context,
            NetError::Transport(TransportError::ReconnectExhausted),
            last_session,
        );
        return true;
    }

    // A deliberate remote application close (`GoingAway` lost or not yet
    // processed) is a graceful leave, not a path failure: close the session
    // and stop, never enter `Reconnecting` (ticket 045, SPEC §9.4).
    if let LinkState::RemoteLeft { generation } = new_state {
        info!(
            peer = %context.peer,
            session_generation = generation,
            event = "peer_left",
            category = "peer",
            "peer closed the authenticated link gracefully; closing the session"
        );
        *last_session = SessionState::Closed;
        send_event(
            &context.events,
            Event::PeerLeft {
                peer: context.peer,
                reason: GoingAwayReason::RemoteClosed,
            },
        );
        send_event(
            &context.events,
            Event::PeerState {
                peer: context.peer,
                state: SessionState::Closed,
            },
        );
        return false;
    }

    if let Some(error) = mtu_guard_error(new_state, max_packet_size, context.config_mtu) {
        lock(&context.stats).effective_mtu = effective;
        fail_peer(context, error, last_session);
        return true;
    }

    let session = session_state(new_state);
    if session != *last_session {
        let generation = generation_of(new_state);
        if generation == 0 {
            info!(
                peer = %context.peer,
                event = "link_state",
                category = "peer",
                state = ?session,
                "peer link state changed"
            );
        } else {
            info!(
                peer = %context.peer,
                session_generation = generation,
                event = "link_state",
                category = "peer",
                state = ?session,
                "peer link state changed"
            );
        }
        send_event(
            &context.events,
            Event::PeerState {
                peer: context.peer,
                state: session,
            },
        );
        *last_session = session;
    }

    match new_state {
        LinkState::Reconnecting { .. } => {
            *lock(&context.reconnect) = ReconnectPhase::Buffering {
                deadline: Instant::now() + RECONNECT_BUFFER,
            };
            lock(&context.stats).effective_mtu = effective;
        }
        LinkState::Connected { .. } => {
            let expired = {
                let mut phase = lock(&context.reconnect);
                let expired = matches!(
                    *phase,
                    ReconnectPhase::Buffering { deadline } if Instant::now() >= deadline
                );
                *phase = ReconnectPhase::Accepting;
                expired
            };
            let link_rtt = link.stats().rtt_ms;
            let mut stats = lock(&context.stats);
            if generation != stats.generation {
                // A rebuilt connection starts a fresh statistics window. The
                // send queue is deliberately *not* cleared: packets younger
                // than 50 ms are sent on the new generation (SPEC §9.4).
                *stats = LinkStats {
                    generation,
                    effective_mtu: effective,
                    rtt_ms: link_rtt,
                    ..LinkStats::default()
                };
            } else {
                stats.effective_mtu = effective;
                stats.rtt_ms = link_rtt;
            }
            if expired {
                let dropped = context.queue.clear_count() as u64;
                add_count(&mut stats.drop_reconnecting, dropped);
            }
        }
        _ => {
            lock(&context.stats).effective_mtu = effective;
        }
    }

    false
}

/// Why a `Connected` generation cannot carry IPv4 packets (SPEC §5.4, §5.5).
fn mtu_guard_error(state: LinkState, max_packet_size: usize, config_mtu: u16) -> Option<NetError> {
    if !matches!(state, LinkState::Connected { .. }) {
        return None;
    }
    if max_packet_size == 0 {
        return Some(NetError::Transport(TransportError::DatagramUnsupported));
    }
    if effective_mtu(config_mtu, max_packet_size) < MIN_MTU {
        return Some(NetError::Transport(TransportError::MtuTooSmall));
    }
    None
}

/// Emit the terminal `Failed` transition and its error.
fn fail_peer(context: &PeerContext, error: NetError, last_session: &mut SessionState) {
    *last_session = SessionState::Failed;
    send_event(
        &context.events,
        Event::PeerState {
            peer: context.peer,
            state: SessionState::Failed,
        },
    );
    // Only reconnect exhaustion gets the specific terminal reason: it is the
    // one failure whose actionable next step ("the peer may have restarted;
    // pair again") differs from the generic `Failed` text. `Event::Error`
    // remains the generic log/stream event for every terminal failure
    // (ticket 050).
    if matches!(
        &error,
        NetError::Transport(TransportError::ReconnectExhausted)
    ) {
        send_event(
            &context.events,
            Event::PeerFailure {
                peer: context.peer,
                error: error.clone(),
            },
        );
    }
    send_event(&context.events, Event::Error(error));
}

/// Drop buffered packets once the 50 ms reconnecting window expired.
fn expire_reconnect_buffer(context: &PeerContext) {
    let expired = {
        let mut phase = lock(&context.reconnect);
        match *phase {
            ReconnectPhase::Buffering { deadline } if Instant::now() >= deadline => {
                *phase = ReconnectPhase::Expired;
                true
            }
            _ => false,
        }
    };
    if expired {
        let dropped = context.queue.clear_count() as u64;
        if dropped > 0 {
            add_count(&mut lock(&context.stats).drop_reconnecting, dropped);
        }
    }
}

fn refresh_max_packet_size(
    link: &dyn PacketLink,
    max_packet_size: &AtomicUsize,
    stats: &Mutex<LinkStats>,
    config_mtu: u16,
) {
    let max = link.max_packet_size();
    max_packet_size.store(max, Ordering::Relaxed);
    let link_stats = link.stats();
    let mut stats = lock(stats);
    stats.effective_mtu = effective_mtu(config_mtu, max);
    stats.rtt_ms = link_stats.rtt_ms;
}

fn broadcast_stats(context: &PeerContext) {
    let stats = {
        let stats = lock(&context.stats);
        *stats
    };
    send_event(
        &context.events,
        Event::LinkStats {
            peer: context.peer,
            stats,
        },
    );
}

fn session_state(state: LinkState) -> SessionState {
    match state {
        LinkState::Connecting => SessionState::Connecting,
        LinkState::Connected { .. } => SessionState::Connected,
        LinkState::Reconnecting { .. } => SessionState::Reconnecting,
        LinkState::Failed { .. } | LinkState::ReconnectExhausted { .. } => SessionState::Failed,
        LinkState::RemoteLeft { .. } => SessionState::Closed,
        LinkState::Closed => SessionState::Closed,
    }
}

fn generation_of(state: LinkState) -> u64 {
    match state {
        LinkState::Connected { generation }
        | LinkState::Reconnecting { generation }
        | LinkState::Failed { generation }
        | LinkState::ReconnectExhausted { generation }
        | LinkState::RemoteLeft { generation } => generation,
        LinkState::Connecting | LinkState::Closed => 0,
    }
}

fn send_event(events: &EventEmitter, event: Event) {
    events.send(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io_mock::MockIo;
    use crate::mock_link::{MockLink, MOCK_RTT_MS};

    const LOCAL: &str = "10.77.0.1";
    const PEER: &str = "10.77.0.2";

    fn vip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid virtual ip")
    }

    fn config(local: &str, mtu: u16, peers: &[&str]) -> NetworkConfig {
        NetworkConfig {
            name: "test".to_string(),
            virtual_ip: vip(local),
            prefix_len: 24,
            mtu,
            tun_name: "p2pnet0".to_string(),
            peers: peers
                .iter()
                .map(|peer| crate::config::PeerConfig {
                    virtual_ip: vip(peer),
                    label: None,
                })
                .collect(),
        }
    }

    fn ipv4_packet(source: VirtualIp, destination: VirtualIp, payload_len: usize) -> Bytes {
        let total_len = 20 + payload_len;
        let mut packet = vec![0u8; total_len];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
        packet[8] = 64;
        packet[9] = 17;
        packet[12..16].copy_from_slice(&source.get().octets());
        packet[16..20].copy_from_slice(&destination.get().octets());
        Bytes::from(packet)
    }

    fn df_ipv4_packet(source: VirtualIp, destination: VirtualIp, payload_len: usize) -> Bytes {
        let mut packet = ipv4_packet(source, destination, payload_len).to_vec();
        packet[6..8].copy_from_slice(&0x4000u16.to_be_bytes());
        Bytes::from(packet)
    }

    fn plane(config: &NetworkConfig, io: &MockIo) -> (DataPlaneHandle, broadcast::Receiver<Event>) {
        let (events, receiver) = broadcast::channel(64);
        let handle = spawn_data_plane(config, Box::new(io.clone()), Arc::new(io.clone()), events);
        (handle, receiver)
    }

    async fn wait_for<F>(mut predicate: F)
    where
        F: FnMut() -> bool,
    {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !predicate() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("condition was not reached in time");
    }

    async fn wait_written(io: &MockIo, count: usize) -> Vec<Bytes> {
        wait_for(|| io.written_len() >= count).await;
        io.written()
    }

    /// Yield until `predicate` holds, without depending on wall-clock time
    /// (used by the paused-time reconnect tests).
    async fn yield_until<F>(mut predicate: F)
    where
        F: FnMut() -> bool,
    {
        for _ in 0..10_000 {
            if predicate() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("condition was not reached");
    }

    /// Wait until a `PeerState` event for `target` arrives, ignoring others.
    async fn wait_for_state(rx: &mut broadcast::Receiver<Event>, target: SessionState) {
        yield_until(|| {
            while let Ok(event) = rx.try_recv() {
                if matches!(
                    event,
                    Event::PeerState { state, .. } if state == target
                ) {
                    return true;
                }
            }
            false
        })
        .await;
    }

    #[test]
    fn queue_keeps_256_packets_and_drops_the_oldest_on_the_257th() {
        let queue = PacketQueue::new(PEER_QUEUE_CAPACITY);
        for index in 0..PEER_QUEUE_CAPACITY {
            assert!(!queue.push(Bytes::from(vec![index as u8])), "no drop yet");
        }
        assert_eq!(queue.len(), 256);

        assert!(queue.push(Bytes::from_static(&[0xff])), "oldest is dropped");
        assert_eq!(queue.len(), 256);
        assert_eq!(queue.pop().unwrap(), Bytes::from_static(&[1]));
    }

    #[test]
    fn effective_mtu_is_the_minimum() {
        assert_eq!(effective_mtu(1160, 1200), 1160);
        assert_eq!(effective_mtu(1000, 900), 900);
        assert_eq!(effective_mtu(1160, usize::MAX), 1160);
        assert_eq!(effective_mtu(576, 0), 0);
    }

    #[test]
    fn link_states_map_to_session_states() {
        assert_eq!(
            session_state(LinkState::Connecting),
            SessionState::Connecting
        );
        assert_eq!(
            session_state(LinkState::Connected { generation: 7 }),
            SessionState::Connected
        );
        assert_eq!(
            session_state(LinkState::Reconnecting { generation: 7 }),
            SessionState::Reconnecting
        );
        assert_eq!(
            session_state(LinkState::Failed { generation: 7 }),
            SessionState::Failed
        );
        // Ticket 050: window exhaustion is terminal like `Failed`.
        assert_eq!(
            session_state(LinkState::ReconnectExhausted { generation: 7 }),
            SessionState::Failed
        );
        assert_eq!(session_state(LinkState::Closed), SessionState::Closed);
        assert_eq!(generation_of(LinkState::Connected { generation: 7 }), 7);
        assert_eq!(generation_of(LinkState::Failed { generation: 7 }), 7);
        assert_eq!(
            generation_of(LinkState::ReconnectExhausted { generation: 7 }),
            7
        );
        assert_eq!(generation_of(LinkState::Closed), 0);
    }

    #[tokio::test]
    async fn two_planes_forward_packets_both_ways() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let config_2 = config(PEER, 1160, &[LOCAL]);
        let io_1 = MockIo::new();
        let io_2 = MockIo::new();
        let (plane_1, mut events_1) = plane(&config_1, &io_1);
        let (plane_2, _events_2) = plane(&config_2, &io_2);
        let (link_1, link_2, _controls_1, _controls_2) = MockLink::pair(1160);
        plane_1.add_peer(peer, Box::new(link_1));
        plane_2.add_peer(local, Box::new(link_2));

        io_1.inject(ipv4_packet(local, peer, 30));
        let written_2 = wait_written(&io_2, 1).await;
        assert_eq!(written_2[0].len(), 50);
        assert_eq!(plane_1.stats(peer).unwrap().sent_packets, 1);
        assert_eq!(plane_2.stats(local).unwrap().received_packets, 1);
        assert_eq!(plane_1.drop_unknown_address(), 0);
        assert_eq!(plane_1.drop_peer_offline(), 0);
        assert_eq!(plane_2.drop_unknown_address(), 0);
        assert_eq!(plane_2.drop_peer_offline(), 0);

        io_2.inject(ipv4_packet(peer, local, 10));
        let written_1 = wait_written(&io_1, 1).await;
        assert_eq!(written_1[0].len(), 30);

        // The periodic statistics broadcast uses the same counters.
        let stats = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match events_1.recv().await {
                    Ok(Event::LinkStats { peer: seen, stats })
                        if seen == peer && stats.sent_packets >= 1 =>
                    {
                        break stats
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("periodic statistics were not broadcast");
        assert_eq!(stats.effective_mtu, 1160);

        plane_1.shutdown().await;
        plane_2.shutdown().await;
    }

    #[tokio::test]
    async fn a_remembered_address_without_a_runtime_counts_peer_offline() {
        let config_1 = config(LOCAL, 1160, &[]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        // The actor remembers active reservations and validated roster members
        // that have not connected yet.
        plane.remember_address(vip("10.77.0.6"));

        io.inject(ipv4_packet(vip(LOCAL), vip("10.77.0.6"), 10));
        wait_for(|| plane.drop_peer_offline() >= 1).await;
        assert_eq!(
            plane.drop_unknown_address(),
            0,
            "a remembered address is known even without a session"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn unknown_address_is_dropped_but_not_counted_as_peer_offline() {
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(vip(PEER), Box::new(link));

        // 10.77.0.3 is a valid /24 host address but is not in the address book
        // and has no configured peer.
        io.inject(ipv4_packet(vip(LOCAL), vip("10.77.0.3"), 10));
        wait_for(|| plane.drop_unknown_address() >= 1).await;
        assert_eq!(
            plane.drop_peer_offline(),
            0,
            "an address outside the address book is not a peer-offline drop"
        );

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(io.written().is_empty());
        assert_eq!(plane.stats(vip(PEER)).unwrap().sent_packets, 0);
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn configured_peer_without_a_session_counts_peer_offline() {
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);

        // The peer is configured but has no runtime yet (Idle/pairing/closed).
        io.inject(ipv4_packet(vip(LOCAL), vip(PEER), 10));
        wait_for(|| plane.drop_peer_offline() >= 1).await;
        assert_eq!(
            plane.drop_unknown_address(),
            0,
            "a configured peer address must not be reported as unknown"
        );

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(io.written().is_empty());
        assert!(
            plane.stats(vip(PEER)).is_none(),
            "no link exists to charge per-peer counters"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn a_removed_peer_remains_known_and_counts_peer_offline() {
        let config_1 = config(LOCAL, 1160, &[]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(vip("10.77.0.5"), Box::new(link));
        plane.remove_peer(vip("10.77.0.5"));

        io.inject(ipv4_packet(vip(LOCAL), vip("10.77.0.5"), 10));
        wait_for(|| plane.drop_peer_offline() >= 1).await;
        assert_eq!(
            plane.drop_unknown_address(),
            0,
            "an address that entered the data plane stays known after removal"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn packet_over_the_effective_mtu_is_dropped() {
        let config_1 = config(LOCAL, 1000, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(600);
        plane.add_peer(vip(PEER), Box::new(link));

        io.inject(ipv4_packet(vip(LOCAL), vip(PEER), 600));
        wait_for(|| plane.stats(vip(PEER)).unwrap().drop_too_large == 1).await;
        assert_eq!(plane.stats(vip(PEER)).unwrap().effective_mtu, 600);

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(plane.stats(vip(PEER)).unwrap().sent_packets, 0);
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn oversized_df_packet_from_the_subnet_gets_icmp_frag_needed() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let source = vip("10.77.0.5");
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(600);
        plane.add_peer(peer, Box::new(link));

        let original = df_ipv4_packet(source, peer, 600);
        io.inject(original.clone());
        let written = wait_written(&io, 1).await;
        assert_eq!(plane.stats(peer).unwrap().drop_too_large, 1);

        let icmp = &written[0];
        assert_eq!(icmp[0] >> 4, 4, "ICMP reply is IPv4");
        assert_eq!(icmp[9], 1, "ICMP reply protocol");
        assert_eq!(&icmp[12..16], &local.get().octets(), "ICMP source is us");
        assert_eq!(
            &icmp[16..20],
            &source.get().octets(),
            "ICMP destination is the original source"
        );
        let message = &icmp[20..];
        assert_eq!(message[0], 3);
        assert_eq!(message[1], 4);
        assert_eq!(
            u16::from_be_bytes([message[6], message[7]]),
            600,
            "next-hop MTU is the effective MTU"
        );
        assert_eq!(&message[8..28], &original[..20], "original IP header");
        assert_eq!(&message[28..36], &original[20..28], "first 8 payload bytes");
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn oversized_df_packet_from_outside_the_subnet_gets_no_icmp() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(600);
        plane.add_peer(peer, Box::new(link));

        io.inject(df_ipv4_packet(vip("10.88.0.5"), peer, 600));
        wait_for(|| plane.stats(peer).unwrap().drop_too_large == 1).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            io.written().is_empty(),
            "a foreign source must not get an ICMP reply"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn oversized_packet_without_df_gets_no_icmp() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(600);
        plane.add_peer(peer, Box::new(link));

        io.inject(ipv4_packet(local, peer, 600));
        wait_for(|| plane.stats(peer).unwrap().drop_too_large == 1).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(io.written().is_empty(), "DF=0 must not get an ICMP reply");
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn generation_change_resets_statistics() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let config_2 = config(PEER, 1160, &[LOCAL]);
        let io_1 = MockIo::new();
        let io_2 = MockIo::new();
        let (plane_1, mut events_1) = plane(&config_1, &io_1);
        let (plane_2, _events_2) = plane(&config_2, &io_2);
        let (link_1, link_2, controls_1, _controls_2) = MockLink::pair(1160);
        plane_1.add_peer(peer, Box::new(link_1));
        plane_2.add_peer(local, Box::new(link_2));

        io_1.inject(ipv4_packet(local, peer, 10));
        wait_written(&io_2, 1).await;
        wait_for(|| plane_1.stats(peer).unwrap().sent_packets == 1).await;

        controls_1.disconnect();
        // Wait until the disconnect transition has been observed, so the
        // reconnect cannot be coalesced into the same watch update.
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if matches!(
                    events_1.recv().await,
                    Ok(Event::PeerState {
                        state: SessionState::Reconnecting,
                        ..
                    })
                ) {
                    break;
                }
            }
        })
        .await
        .expect("Reconnecting event was not broadcast");

        controls_1.reconnect();
        wait_for(|| plane_1.stats(peer).unwrap().generation == 2).await;
        let stats = plane_1.stats(peer).unwrap();
        assert_eq!(stats.generation, 2);
        assert_eq!(stats.sent_packets, 0, "statistics window was reset");

        io_1.inject(ipv4_packet(local, peer, 10));
        wait_written(&io_2, 2).await;
        wait_for(|| plane_1.stats(peer).unwrap().sent_packets == 1).await;

        plane_1.shutdown().await;
        plane_2.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn reconnecting_buffers_packets_until_reconnect() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let io_1 = MockIo::new();
        let io_2 = MockIo::new();
        let (plane_1, mut events_1) = plane(&config(LOCAL, 1160, &[PEER]), &io_1);
        let (plane_2, _events_2) = plane(&config(PEER, 1160, &[LOCAL]), &io_2);
        let (link_1, link_2, controls_1, _controls_2) = MockLink::pair(1160);
        plane_1.add_peer(peer, Box::new(link_1));
        plane_2.add_peer(local, Box::new(link_2));

        controls_1.disconnect();
        wait_for_state(&mut events_1, SessionState::Reconnecting).await;

        io_1.inject(ipv4_packet(local, peer, 10));
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }

        // Reconnect well before the 50 ms deadline: the buffered packet is sent.
        controls_1.reconnect();
        wait_for_state(&mut events_1, SessionState::Connected).await;
        yield_until(|| io_2.written_len() >= 1).await;
        assert_eq!(io_2.written()[0].len(), 30);
        assert_eq!(plane_1.stats(peer).unwrap().drop_reconnecting, 0);

        plane_1.shutdown().await;
        plane_2.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn reconnecting_drops_buffered_packets_after_the_deadline() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let io_1 = MockIo::new();
        let io_2 = MockIo::new();
        let (plane_1, mut events_1) = plane(&config(LOCAL, 1160, &[PEER]), &io_1);
        let (plane_2, _events_2) = plane(&config(PEER, 1160, &[LOCAL]), &io_2);
        let (link_1, link_2, controls_1, _controls_2) = MockLink::pair(1160);
        plane_1.add_peer(peer, Box::new(link_1));
        plane_2.add_peer(local, Box::new(link_2));

        controls_1.disconnect();
        wait_for_state(&mut events_1, SessionState::Reconnecting).await;
        io_1.inject(ipv4_packet(local, peer, 10));
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }

        tokio::time::advance(Duration::from_millis(60)).await;
        yield_until(|| plane_1.stats(peer).unwrap().drop_reconnecting == 1).await;

        controls_1.reconnect();
        wait_for_state(&mut events_1, SessionState::Connected).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(
            io_2.written().is_empty(),
            "packets buffered past the deadline must be dropped"
        );
        // A new generation starts a fresh statistics window.
        assert_eq!(plane_1.stats(peer).unwrap().drop_reconnecting, 0);

        plane_1.shutdown().await;
        plane_2.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn reconnecting_drops_packets_that_arrive_after_the_deadline() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let io_1 = MockIo::new();
        let io_2 = MockIo::new();
        let (plane_1, mut events_1) = plane(&config(LOCAL, 1160, &[PEER]), &io_1);
        let (plane_2, _events_2) = plane(&config(PEER, 1160, &[LOCAL]), &io_2);
        let (link_1, link_2, controls_1, _controls_2) = MockLink::pair(1160);
        plane_1.add_peer(peer, Box::new(link_1));
        plane_2.add_peer(local, Box::new(link_2));

        controls_1.disconnect();
        wait_for_state(&mut events_1, SessionState::Reconnecting).await;
        tokio::time::advance(Duration::from_millis(60)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }

        io_1.inject(ipv4_packet(local, peer, 10));
        yield_until(|| plane_1.stats(peer).unwrap().drop_reconnecting == 1).await;
        assert_eq!(
            plane_1.drop_unknown_address(),
            0,
            "a reconnect-buffer drop is neither unknown-address nor offline"
        );
        assert_eq!(plane_1.drop_peer_offline(), 0);

        controls_1.reconnect();
        wait_for_state(&mut events_1, SessionState::Connected).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(
            io_2.written().is_empty(),
            "late reconnecting packets must be dropped, not sent"
        );

        plane_1.shutdown().await;
        plane_2.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn packet_buffered_just_before_the_deadline_survives() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let io_1 = MockIo::new();
        let io_2 = MockIo::new();
        let (plane_1, mut events_1) = plane(&config(LOCAL, 1160, &[PEER]), &io_1);
        let (plane_2, _events_2) = plane(&config(PEER, 1160, &[LOCAL]), &io_2);
        let (link_1, link_2, controls_1, _controls_2) = MockLink::pair(1160);
        plane_1.add_peer(peer, Box::new(link_1));
        plane_2.add_peer(local, Box::new(link_2));

        controls_1.disconnect();
        wait_for_state(&mut events_1, SessionState::Reconnecting).await;
        io_1.inject(ipv4_packet(local, peer, 10));
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }

        // One millisecond before the 50 ms deadline the packet is still valid.
        tokio::time::advance(Duration::from_millis(49)).await;
        controls_1.reconnect();
        wait_for_state(&mut events_1, SessionState::Connected).await;
        yield_until(|| io_2.written_len() >= 1).await;
        assert_eq!(io_2.written()[0].len(), 30);
        assert_eq!(plane_1.stats(peer).unwrap().drop_reconnecting, 0);

        plane_1.shutdown().await;
        plane_2.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn packet_buffered_exactly_at_the_deadline_is_dropped() {
        let local = vip(LOCAL);
        let peer = vip(PEER);
        let io_1 = MockIo::new();
        let io_2 = MockIo::new();
        let (plane_1, mut events_1) = plane(&config(LOCAL, 1160, &[PEER]), &io_1);
        let (plane_2, _events_2) = plane(&config(PEER, 1160, &[LOCAL]), &io_2);
        let (link_1, link_2, controls_1, _controls_2) = MockLink::pair(1160);
        plane_1.add_peer(peer, Box::new(link_1));
        plane_2.add_peer(local, Box::new(link_2));

        controls_1.disconnect();
        wait_for_state(&mut events_1, SessionState::Reconnecting).await;
        io_1.inject(ipv4_packet(local, peer, 10));
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }

        // Exactly at the deadline the buffer is flushed and counted.
        tokio::time::advance(Duration::from_millis(50)).await;
        yield_until(|| plane_1.stats(peer).unwrap().drop_reconnecting == 1).await;

        controls_1.reconnect();
        wait_for_state(&mut events_1, SessionState::Connected).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(
            io_2.written().is_empty(),
            "a packet at the deadline must not be sent"
        );

        plane_1.shutdown().await;
        plane_2.shutdown().await;
    }

    /// Wait for the `Failed` state event and the error that follows it.
    async fn wait_for_failure(events: &mut broadcast::Receiver<Event>) -> NetError {
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut saw_failed = false;
            loop {
                match events.recv().await.expect("event stream stays open") {
                    Event::PeerState {
                        state: SessionState::Failed,
                        ..
                    } => saw_failed = true,
                    Event::Error(error) => {
                        assert!(saw_failed, "Failed must be emitted before the error");
                        return error;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("failure events were not broadcast")
    }

    /// Drain queued broadcast events and collect `PeerFailure` reasons.
    ///
    /// Stops at the currently queued events; a `PeerFailure` is always sent
    /// before the terminal `Error`, so draining after [`wait_for_failure`]
    /// observes the whole terminal sequence.
    fn drain_peer_failures(events: &mut broadcast::Receiver<Event>) -> Vec<NetError> {
        let mut failures = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let Event::PeerFailure { error, .. } = event {
                failures.push(error);
            }
        }
        failures
    }

    async fn wait_for_task_exit(plane: &DataPlaneHandle, peer: VirtualIp) {
        wait_for(|| {
            !plane
                .inner
                .peers
                .lock()
                .unwrap()
                .get(&peer)
                .map(|runtime| runtime.alive.load(Ordering::Acquire))
                .unwrap_or(true)
        })
        .await;
    }

    #[tokio::test]
    async fn connected_link_below_minimum_mtu_fails_the_peer() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        // Shrink the link below 576 and publish a new connected generation.
        controls.set_max_packet_size(500);
        controls.reconnect();

        assert_eq!(
            wait_for_failure(&mut events).await,
            NetError::Transport(TransportError::MtuTooSmall)
        );
        wait_for_task_exit(&plane, peer).await;
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn connected_link_without_datagram_support_fails_the_peer() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        controls.set_max_packet_size(0);
        controls.reconnect();

        assert_eq!(
            wait_for_failure(&mut events).await,
            NetError::Transport(TransportError::DatagramUnsupported)
        );
        wait_for_task_exit(&plane, peer).await;
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn link_connected_at_startup_below_minimum_mtu_fails_immediately() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(500);
        plane.add_peer(peer, Box::new(link));

        assert_eq!(
            wait_for_failure(&mut events).await,
            NetError::Transport(TransportError::MtuTooSmall)
        );
        wait_for_task_exit(&plane, peer).await;
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn remote_code_zero_close_closes_the_session_without_reconnecting() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        controls.remote_left();

        let (left, closed) = tokio::time::timeout(Duration::from_secs(2), async {
            let mut left = None;
            let mut closed = false;
            while left.is_none() || !closed {
                match events.recv().await.expect("event stream stays open") {
                    Event::PeerLeft { peer: seen, reason } if seen == peer => left = Some(reason),
                    Event::PeerState {
                        peer: seen,
                        state: SessionState::Closed,
                    } if seen == peer => closed = true,
                    Event::PeerState {
                        peer: seen,
                        state: SessionState::Reconnecting,
                    } if seen == peer => panic!("a graceful leave must not reconnect"),
                    _ => {}
                }
            }
            (left, closed)
        })
        .await
        .expect("graceful-close events were not broadcast");

        // A bare code-0 close is the fallback when `GoingAway` was lost, so the
        // exact shutdown/disconnect reason is unknown.
        assert_eq!(left, Some(GoingAwayReason::RemoteClosed));
        assert!(closed);
        wait_for_task_exit(&plane, peer).await;
        assert_eq!(
            plane.stats(peer).unwrap().drop_reconnecting,
            0,
            "a graceful leave must not drop packets on a reconnecting path"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn path_loss_without_a_graceful_close_still_reconnects() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        controls.disconnect();
        wait_for_state(&mut events, SessionState::Reconnecting).await;

        while let Ok(event) = events.try_recv() {
            assert!(
                !matches!(event, Event::PeerLeft { .. }),
                "a path failure must keep the reconnecting semantics"
            );
        }
        assert_eq!(
            plane.stats(peer).unwrap().effective_mtu,
            1160,
            "reconnecting keeps the peer attached"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn close_makes_the_peer_task_exit() {
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(vip(PEER), Box::new(link));

        controls.close();
        wait_for(|| {
            !plane
                .inner
                .peers
                .lock()
                .unwrap()
                .get(&vip(PEER))
                .map(|runtime| runtime.alive.load(Ordering::Acquire))
                .unwrap_or(true)
        })
        .await;

        let closed = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if matches!(
                    events.recv().await,
                    Ok(Event::PeerState {
                        state: SessionState::Closed,
                        ..
                    })
                ) {
                    break;
                }
            }
        })
        .await;
        assert!(closed.is_ok(), "Closed event was not broadcast");

        plane.shutdown().await;
    }

    #[tokio::test]
    async fn link_failure_maps_to_failed_with_exactly_one_error() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        controls.fail();
        assert_eq!(
            wait_for_failure(&mut events).await,
            NetError::Transport(TransportError::LinkClosed)
        );
        wait_for_task_exit(&plane, peer).await;

        // No second `Failed`/`LinkClosed` pair may be emitted.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut errors = 0;
        while let Ok(event) = events.try_recv() {
            if matches!(
                event,
                Event::Error(NetError::Transport(TransportError::LinkClosed))
            ) {
                errors += 1;
            }
        }
        assert_eq!(errors, 0, "a duplicate fatal error was broadcast");
        plane.shutdown().await;
    }

    /// Ticket 050 review: only reconnect exhaustion has an actionable
    /// "pair again" reason; the generic terminal failures stay `Error`-only.
    #[tokio::test]
    async fn link_closed_failure_does_not_broadcast_peer_failure() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        controls.fail();
        assert_eq!(
            wait_for_failure(&mut events).await,
            NetError::Transport(TransportError::LinkClosed)
        );
        wait_for_task_exit(&plane, peer).await;
        assert!(
            drain_peer_failures(&mut events).is_empty(),
            "a generic link failure must not populate `last_failure`"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn mtu_failure_does_not_broadcast_peer_failure() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        controls.set_max_packet_size(500);
        controls.reconnect();
        assert_eq!(
            wait_for_failure(&mut events).await,
            NetError::Transport(TransportError::MtuTooSmall)
        );
        wait_for_task_exit(&plane, peer).await;
        assert!(
            drain_peer_failures(&mut events).is_empty(),
            "an MTU failure must not populate `last_failure`"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn reconnect_exhaustion_maps_to_failed_with_specific_error() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        controls.exhaust_reconnect_window();
        let error = wait_for_failure(&mut events).await;
        assert_eq!(
            error,
            NetError::Transport(TransportError::ReconnectExhausted)
        );
        assert!(
            error.to_string().contains("重新配对"),
            "the actionable text must tell the user to pair again: {error}"
        );
        wait_for_task_exit(&plane, peer).await;
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn reconnect_exhaustion_broadcasts_peer_failure_not_peer_left() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (link, _peer_link, controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        controls.exhaust_reconnect_window();
        let mut saw_failure = None;
        let mut saw_peer_left = false;
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match events.recv().await.expect("event stream stays open") {
                    Event::PeerFailure {
                        peer: failed,
                        error,
                    } => {
                        assert_eq!(failed, peer);
                        saw_failure = Some(error);
                    }
                    Event::PeerLeft { .. } => saw_peer_left = true,
                    Event::Error(_) if saw_failure.is_some() => break,
                    _ => {}
                }
            }
        })
        .await
        .expect("terminal failure events were not broadcast");
        assert_eq!(
            saw_failure,
            Some(NetError::Transport(TransportError::ReconnectExhausted))
        );
        assert!(
            !saw_peer_left,
            "window exhaustion must not fabricate a PeerLeft"
        );
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn repeated_peer_cancellation_releases_link_receivers() {
        let peer = vip(PEER);
        let io = MockIo::new();
        let (plane, _events) = plane(&config(LOCAL, 1160, &[PEER]), &io);
        for _ in 0..64 {
            let (link, remote, _local_control, _remote_control) = MockLink::pair(1160);
            plane.add_peer(peer, Box::new(link));
            plane.remove_peer(peer);
            assert!(plane.stats(peer).is_none());
            yield_until(|| matches!(remote.try_send(Bytes::new()), Err(SendError::Closed))).await;
        }
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn packet_counters_saturate_without_stopping_delivery() {
        let peer = vip(PEER);
        let io = MockIo::new();
        let (plane, _events) = plane(&config(LOCAL, 1160, &[PEER]), &io);
        let (link, mut remote, _local_control, _remote_control) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));
        plane.inner.drop_invalid.store(u64::MAX, Ordering::Relaxed);
        {
            let peers = lock(&plane.inner.peers);
            let mut stats = lock(&peers[&peer].stats);
            stats.sent_packets = u64::MAX;
            stats.received_bytes = u64::MAX - 1;
        }
        io.inject(Bytes::from_static(&[0; 10]));
        io.inject(ipv4_packet(vip(LOCAL), peer, 30));
        tokio::time::timeout(Duration::from_secs(2), remote.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(plane.drop_invalid(), u64::MAX);
        remote.try_send(ipv4_packet(peer, vip(LOCAL), 30)).unwrap();
        wait_written(&io, 1).await;
        let stats = plane.stats(peer).unwrap();
        assert_eq!(stats.sent_packets, u64::MAX);
        assert_eq!(stats.received_bytes, u64::MAX);
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn invalid_ingress_packet_is_counted() {
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);

        io.inject(Bytes::from_static(&[0u8; 10]));
        wait_for(|| plane.drop_invalid() == 1).await;
        assert!(io.written().is_empty());
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn invalid_received_packet_is_counted_per_peer() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, controls_2) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        // `controls_2.push` feeds the attached link's receive path.
        controls_2.push(Bytes::from_static(&[0u8; 10]));
        wait_for(|| plane.stats(peer).unwrap().drop_invalid == 1).await;
        assert!(io.written().is_empty());
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn mock_link_rtt_flows_into_per_peer_stats() {
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(peer, Box::new(link));

        assert_eq!(plane.stats(peer).unwrap().rtt_ms, Some(MOCK_RTT_MS));
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn panicking_peer_task_emits_a_fatal_error_and_stops() {
        struct PanicLink {
            state: watch::Receiver<LinkState>,
        }

        #[async_trait::async_trait]
        impl PacketLink for PanicLink {
            fn max_packet_size(&self) -> usize {
                1160
            }
            fn try_send(&self, _packet: Bytes) -> Result<(), SendError> {
                Ok(())
            }
            async fn recv(&mut self) -> Result<Bytes, LinkError> {
                panic!("synthetic peer task panic");
            }
            fn subscribe_state(&self) -> watch::Receiver<LinkState> {
                self.state.clone()
            }
            fn stats(&self) -> LinkStats {
                LinkStats::default()
            }
            async fn shutdown(&self) {}
        }

        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, mut events) = plane(&config_1, &io);
        let (_tx, state) = watch::channel(LinkState::Connected { generation: 1 });
        plane.add_peer(peer, Box::new(PanicLink { state }));

        let error = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match events.recv().await.expect("event stream stays open") {
                    Event::Error(error) if error.is_fatal_panic() => break error,
                    _ => {}
                }
            }
        })
        .await
        .expect("fatal panic event was not broadcast");
        assert_eq!(error.exit_code(), 7);
        plane.shutdown().await;
    }

    #[tokio::test]
    async fn sink_failure_is_fatal() {
        struct FailingSink;

        #[async_trait::async_trait]
        impl PacketSink for FailingSink {
            async fn write_packet(&self, _packet: &[u8]) -> std::io::Result<()> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed",
                ))
            }
        }

        let local = vip(LOCAL);
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (events, mut receiver) = broadcast::channel(64);
        let handle = spawn_data_plane(
            &config_1,
            Box::new(io.clone()),
            Arc::new(FailingSink),
            events,
        );
        let (link, _peer_link, _controls_1, controls_2) = MockLink::pair(1160);
        handle.add_peer(peer, Box::new(link));

        // `controls_2.push` feeds the attached link's receive path, so the
        // peer task tries to write the packet to the failing sink.
        controls_2.push(ipv4_packet(peer, local, 10));

        let error = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(Event::Error(NetError::Tun(_))) = receiver.recv().await {
                    break;
                }
            }
        })
        .await;
        assert!(error.is_ok(), "fatal TUN error was not broadcast");
        handle.shutdown().await;
    }

    #[tokio::test]
    async fn icmp_write_failure_is_fatal() {
        struct FailingSink;

        #[async_trait::async_trait]
        impl PacketSink for FailingSink {
            async fn write_packet(&self, _packet: &[u8]) -> std::io::Result<()> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "closed",
                ))
            }
        }

        let local = vip(LOCAL);
        let peer = vip(PEER);
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (events, mut receiver) = broadcast::channel(64);
        let handle = spawn_data_plane(
            &config_1,
            Box::new(io.clone()),
            Arc::new(FailingSink),
            events,
        );
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(600);
        handle.add_peer(peer, Box::new(link));

        // The oversized local DF packet triggers an ICMP reply, whose write to
        // the failing sink must stop the data plane.
        io.inject(df_ipv4_packet(local, peer, 600));

        let error = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(Event::Error(NetError::Tun(_))) = receiver.recv().await {
                    break;
                }
            }
        })
        .await;
        assert!(error.is_ok(), "fatal ICMP write error was not broadcast");
        handle.shutdown().await;
    }
}
