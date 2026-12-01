//! Data-plane engine: TUN ingress routing and one egress task per peer
//! (SPEC §5.2, §5.3, §6.3.1, §6.4).
//!
//! [`spawn_data_plane`] starts a single ingress task that reads complete IPv4
//! packets from a [`PacketSource`] and routes them, by destination address,
//! into a bounded drop-oldest queue per peer. Each peer owns its
//! `Box<dyn PacketLink>` in its own task, so `recv` can take `&mut self`;
//! that task alternates between draining the queue into `try_send` and
//! forwarding `recv` results to the shared [`PacketSink`].

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, Instant, MissedTickBehavior};

use crate::config::{NetworkConfig, VirtualIp};
use crate::domain::{Event, SessionState};
use crate::error::{NetError, TunError};
use crate::io::{PacketSink, PacketSource};
use crate::link::{LinkError, LinkState, LinkStats, PacketLink, SendError};
use crate::packet::parse_ipv4;

/// Per-peer egress queue capacity (SPEC §5.2).
pub const PEER_QUEUE_CAPACITY: usize = 256;
/// How often per-peer statistics are broadcast.
const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// Handle to a running data plane.
pub struct DataPlaneHandle {
    inner: Arc<DataPlaneShared>,
    ingress: Mutex<Option<JoinHandle<()>>>,
}

struct DataPlaneShared {
    config: NetworkConfig,
    sink: Arc<dyn PacketSink>,
    events: broadcast::Sender<Event>,
    peers: Mutex<HashMap<VirtualIp, PeerRuntime>>,
    stop: watch::Sender<bool>,
    /// Data-plane-wide counter: an unknown destination has no peer to charge.
    drop_unknown_destination: AtomicU64,
}

struct PeerRuntime {
    queue: Arc<PacketQueue>,
    signal: mpsc::UnboundedSender<()>,
    stop: watch::Sender<bool>,
    alive: Arc<AtomicBool>,
    stats: Arc<Mutex<LinkStats>>,
    max_packet_size: Arc<AtomicUsize>,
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

    fn clear(&self) {
        lock(&self.packets).clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.packets).len()
    }
}

impl DataPlaneHandle {
    /// Attach (or replace) the link for `peer`.
    pub fn add_peer(&self, peer: VirtualIp, link: Box<dyn PacketLink>) {
        let initial_state = *link.subscribe_state().borrow();
        let max_packet_size = link.max_packet_size();
        let generation = generation_of(initial_state);
        let effective_mtu = effective_mtu(self.inner.config.mtu, max_packet_size);

        let stats = Arc::new(Mutex::new(LinkStats {
            generation,
            effective_mtu,
            ..LinkStats::default()
        }));
        let queue = Arc::new(PacketQueue::new(PEER_QUEUE_CAPACITY));
        let (signal, signal_rx) = mpsc::unbounded_channel();
        let (stop, stop_rx) = watch::channel(false);
        let alive = Arc::new(AtomicBool::new(true));
        let max_packet_size_shared = Arc::new(AtomicUsize::new(max_packet_size));

        let context = PeerContext {
            peer,
            queue: Arc::clone(&queue),
            signal: signal_rx,
            stop: stop_rx,
            global_stop: self.inner.stop.subscribe(),
            stats: Arc::clone(&stats),
            max_packet_size: Arc::clone(&max_packet_size_shared),
            alive: Arc::clone(&alive),
            sink: Arc::clone(&self.inner.sink),
            events: self.inner.events.clone(),
            config_mtu: self.inner.config.mtu,
        };
        let global_stop = self.inner.stop.clone();
        let join = tokio::spawn(peer_loop(link, context, global_stop));

        let runtime = PeerRuntime {
            queue,
            signal,
            stop,
            alive,
            stats,
            max_packet_size: max_packet_size_shared,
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

    /// Total packets dropped because no peer matched the destination.
    ///
    /// Unknown destinations have no peer, so this counter is data-plane-wide
    /// rather than part of any one [`LinkStats`].
    pub fn drop_unknown_destination(&self) -> u64 {
        self.inner.drop_unknown_destination.load(Ordering::Relaxed)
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
pub fn spawn_data_plane(
    config: &NetworkConfig,
    source: Box<dyn PacketSource>,
    sink: Arc<dyn PacketSink>,
    events: broadcast::Sender<Event>,
) -> DataPlaneHandle {
    let (stop, _stop_rx) = watch::channel(false);
    let shared = Arc::new(DataPlaneShared {
        config: config.clone(),
        sink,
        events,
        peers: Mutex::new(HashMap::new()),
        stop,
        drop_unknown_destination: AtomicU64::new(0),
    });

    let ingress_shared = Arc::clone(&shared);
    let join = tokio::spawn(ingress_loop(source, ingress_shared));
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

fn route_ingress(shared: &DataPlaneShared, packet: Bytes) {
    let header = match parse_ipv4(&packet) {
        Ok(header) => header,
        Err(_) => return,
    };
    let destination = match VirtualIp::new(header.destination) {
        Ok(destination) => destination,
        Err(_) => {
            shared
                .drop_unknown_destination
                .fetch_add(1, Ordering::Relaxed);
            return;
        }
    };

    let peers = lock(&shared.peers);
    let Some(runtime) = peers.get(&destination) else {
        drop(peers);
        shared
            .drop_unknown_destination
            .fetch_add(1, Ordering::Relaxed);
        return;
    };
    if !runtime.alive.load(Ordering::Acquire) {
        drop(peers);
        shared
            .drop_unknown_destination
            .fetch_add(1, Ordering::Relaxed);
        return;
    }

    let effective = effective_mtu(
        shared.config.mtu,
        runtime.max_packet_size.load(Ordering::Relaxed),
    );
    if packet.len() > usize::from(effective) {
        let mut stats = lock(&runtime.stats);
        stats.drop_too_large += 1;
        stats.effective_mtu = effective;
        return;
    }

    if runtime.queue.push(packet) {
        lock(&runtime.stats).drop_queue_full += 1;
    }
    let _ = runtime.signal.send(());
}

struct PeerContext {
    peer: VirtualIp,
    queue: Arc<PacketQueue>,
    signal: mpsc::UnboundedReceiver<()>,
    stop: watch::Receiver<bool>,
    global_stop: watch::Receiver<bool>,
    stats: Arc<Mutex<LinkStats>>,
    max_packet_size: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
    sink: Arc<dyn PacketSink>,
    events: broadcast::Sender<Event>,
    config_mtu: u16,
}

enum Wake {
    Stop,
    Signal,
    Received(Result<Bytes, LinkError>),
    State(Result<(), watch::error::RecvError>),
    Tick,
}

async fn peer_loop(
    mut link: Box<dyn PacketLink>,
    mut context: PeerContext,
    global_stop: watch::Sender<bool>,
) {
    let mut state_rx = link.subscribe_state();
    let mut last_state = *state_rx.borrow_and_update();
    let mut last_session = session_state(last_state);
    send_event(
        &context.events,
        Event::PeerState {
            peer: context.peer,
            state: last_session,
        },
    );
    refresh_max_packet_size(
        link.as_ref(),
        &context.max_packet_size,
        &context.stats,
        context.config_mtu,
    );

    let mut ticker = interval_at(Instant::now() + STATS_INTERVAL, STATS_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        if *context.stop.borrow() || *context.global_stop.borrow() {
            break;
        }

        let wake = tokio::select! {
            _ = context.stop.changed() => Wake::Stop,
            _ = context.global_stop.changed() => Wake::Stop,
            _ = context.signal.recv() => Wake::Signal,
            received = link.recv() => Wake::Received(received),
            changed = state_rx.changed() => Wake::State(changed),
            _ = ticker.tick() => Wake::Tick,
        };

        match wake {
            Wake::Stop => break,
            Wake::Signal => drain_send_queue(link.as_ref(), &context),
            Wake::Received(Ok(packet)) => {
                if !handle_received(packet, &context, &global_stop).await {
                    break;
                }
            }
            Wake::Received(Err(LinkError::Closed)) => break,
            Wake::Received(Err(LinkError::Transport(message))) => {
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
                apply_state(link.as_ref(), &context, new_state, &mut last_session);
                last_state = new_state;
                if matches!(last_state, LinkState::Closed) {
                    break;
                }
            }
            Wake::State(Err(_)) => break,
            Wake::Tick => {
                refresh_max_packet_size(
                    link.as_ref(),
                    &context.max_packet_size,
                    &context.stats,
                    context.config_mtu,
                );
                broadcast_stats(&context);
            }
        }
    }

    link.shutdown().await;
    context.alive.store(false, Ordering::Release);
    if last_session != SessionState::Closed {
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
                stats.sent_packets += 1;
                stats.sent_bytes += len as u64;
            }
            Err(SendError::TooLarge) => lock(&context.stats).drop_too_large += 1,
            Err(SendError::Full) => lock(&context.stats).drop_queue_full += 1,
            Err(SendError::Closed | SendError::Unsupported) => {
                lock(&context.stats).drop_reconnecting += 1;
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
        lock(&context.stats).drop_too_large += 1;
        return true;
    }
    if parse_ipv4(&packet).is_err() {
        return true;
    }

    match context.sink.write_packet(&packet).await {
        Ok(()) => {
            let mut stats = lock(&context.stats);
            stats.received_packets += 1;
            stats.received_bytes += packet.len() as u64;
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

fn apply_state(
    link: &dyn PacketLink,
    context: &PeerContext,
    new_state: LinkState,
    last_session: &mut SessionState,
) {
    let session = session_state(new_state);
    if session != *last_session {
        send_event(
            &context.events,
            Event::PeerState {
                peer: context.peer,
                state: session,
            },
        );
        *last_session = session;
    }

    let generation = generation_of(new_state);
    let max_packet_size = link.max_packet_size();
    context
        .max_packet_size
        .store(max_packet_size, Ordering::Relaxed);
    let effective = effective_mtu(context.config_mtu, max_packet_size);

    let mut stats = lock(&context.stats);
    if generation != stats.generation {
        // A rebuilt connection starts a fresh queue and statistics window.
        context.queue.clear();
        *stats = LinkStats {
            generation,
            effective_mtu: effective,
            ..LinkStats::default()
        };
    } else {
        stats.effective_mtu = effective;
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
    lock(stats).effective_mtu = effective_mtu(config_mtu, max);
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
        LinkState::Closed => SessionState::Closed,
    }
}

fn generation_of(state: LinkState) -> u64 {
    match state {
        LinkState::Connected { generation } | LinkState::Reconnecting { generation } => generation,
        LinkState::Connecting | LinkState::Closed => 0,
    }
}

/// Effective MTU is the smaller of the configured TUN MTU and the link's
/// current maximum packet size (SPEC §5.4).
fn effective_mtu(config_mtu: u16, link_max: usize) -> u16 {
    u16::try_from(link_max).unwrap_or(u16::MAX).min(config_mtu)
}

fn send_event(events: &broadcast::Sender<Event>, event: Event) {
    let _ = events.send(event);
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io_mock::MockIo;
    use crate::mock_link::MockLink;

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
        assert_eq!(session_state(LinkState::Closed), SessionState::Closed);
        assert_eq!(generation_of(LinkState::Connected { generation: 7 }), 7);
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
    async fn unknown_destination_is_dropped() {
        let config_1 = config(LOCAL, 1160, &[PEER]);
        let io = MockIo::new();
        let (plane, _events) = plane(&config_1, &io);
        let (link, _peer_link, _controls, _peer_controls) = MockLink::pair(1160);
        plane.add_peer(vip(PEER), Box::new(link));

        io.inject(ipv4_packet(vip(LOCAL), vip("10.77.0.3"), 10));
        wait_for(|| plane.drop_unknown_destination() >= 1).await;

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(io.written().is_empty());
        assert_eq!(plane.stats(vip(PEER)).unwrap().sent_packets, 0);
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
    async fn generation_change_resets_queue_and_statistics() {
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
}
