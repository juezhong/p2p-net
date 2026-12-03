//! Production [`PacketLink`] backed by the SDK's managed authenticated QUIC.
//!
//! SPEC §6.3 / §5.5: one `QuicDatagramLink` per peer owns a managed link that
//! keeps re-authenticating after a path failure, and exposes a single QUIC
//! DATAGRAM channel whose payload is one complete IPv4 packet. SDK/QUIC types
//! stay private; callers only see [`PacketLink`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use p2p_sdk::transport_session::{
    ConnectedTransportPeer, LinkOptions, ManagedAuthenticatedLink, ManagedLinkPhase,
    ManagedLinkStatus,
};
use p2p_sdk::TransportTuning;
use quinn::{Connection, ConnectionError, SendDatagramError};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::error::{NetError, TransportError};
use crate::introduction::{
    decode_frame, encode_frame, ControlMessage, ControlSendError, ControlStats, ControlTransport,
    MAX_CONTROL_WIRE_BYTES,
};
use crate::link::{effective_mtu, LinkError, LinkState, LinkStats, PacketLink, SendError};
use crate::util::lock;

/// How long [`QuicDatagramLink::new`] waits for the first authenticated link
/// generation before reporting a closed transport.
const FIRST_CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound on opening and finishing one control stream.
const CONTROL_SEND_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound on reading one incoming control frame.
const CONTROL_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounded queue between the accept loop and the actor's pump task.
const CONTROL_INCOMING_CAPACITY: usize = 64;
/// Maximum control frames read concurrently from one connection.
const CONTROL_MAX_CONCURRENT_STREAMS: usize = 16;
/// Bounded window after `AuthenticatedQuicLink::shutdown` queues its
/// application close frame. The SDK offers no explicit "close frame flushed"
/// future, so the driver gets a short chance to transmit it before the socket
/// and runtime go away (ticket 045).
const LINK_CLOSE_FLUSH_WINDOW: Duration = Duration::from_millis(100);
/// How long the link monitor waits after a non-graceful bootstrap-QUIC loss
/// while the SDK is `Reconnecting` for a new authenticated `Connected`
/// generation before declaring the peer terminal (ticket 050, SPEC §9.4).
///
/// This is a local session-management policy, not a pairing/connection timeout.
/// It exists because an engine restart cannot be recovered by the SDK's
/// transport-level reconnect: the old credentials and remote address no longer
/// match, so the peer may remain `Reconnecting` forever. A graceful application
/// close (code 0) still maps to `RemoteLeft` immediately. The loss itself is
/// remembered permanently: a newer `Connected` generation disarms the current
/// window, and a later `Reconnecting` arms a fresh one instead of leaving the
/// peer able to retry forever.
const RECONNECT_TERMINAL_WINDOW: Duration = Duration::from_secs(60);

/// Control-channel counters shared by the accept loop and senders.
#[derive(Debug, Default)]
struct ControlCounters {
    sent: AtomicU64,
    send_failures: AtomicU64,
    received: AtomicU64,
    malformed: AtomicU64,
    dropped: AtomicU64,
}

impl ControlCounters {
    fn snapshot(&self) -> ControlStats {
        ControlStats {
            sent: self.sent.load(Ordering::Relaxed),
            send_failures: self.send_failures.load(Ordering::Relaxed),
            received: self.received.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
        }
    }
}

/// Hand one decoded message to the actor, dropping and counting it when the
/// bounded queue is full.
fn deliver_incoming(
    incoming: &mpsc::Sender<ControlMessage>,
    counters: &ControlCounters,
    message: ControlMessage,
) {
    match incoming.try_send(message) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(_)) => {
            counters.dropped.fetch_add(1, Ordering::Relaxed);
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

/// Control transport over the peer's authenticated managed QUIC link.
///
/// The runner follows `ManagedLinkStatus::generation`: every new connected
/// generation gets a fresh `accept_bi` loop and the previous loop is aborted.
/// Sending always re-reads `ManagedAuthenticatedLink::current()`, so a cached
/// `Connection` can never outlive a reconnect (SPEC §9.6.1).
pub struct PeerControl {
    link: Arc<Mutex<Option<ManagedAuthenticatedLink>>>,
    /// Kept alive so the queue only closes when `PeerControl` is dropped.
    _incoming_tx: mpsc::Sender<ControlMessage>,
    incoming_rx: Mutex<Option<mpsc::Receiver<ControlMessage>>>,
    counters: Arc<ControlCounters>,
    /// Tells the runner to abort the accept loop (and its in-flight streams).
    stop: Mutex<Option<watch::Sender<bool>>>,
}

impl PeerControl {
    fn new(
        link: Arc<Mutex<Option<ManagedAuthenticatedLink>>>,
        status: watch::Receiver<ManagedLinkStatus>,
    ) -> Self {
        let (incoming_tx, incoming_rx) = mpsc::channel(CONTROL_INCOMING_CAPACITY);
        let counters = Arc::new(ControlCounters::default());
        let (stop_tx, stop_rx) = watch::channel(false);
        tokio::spawn(control_runner(
            stop_rx,
            status.clone(),
            incoming_tx.clone(),
            Arc::clone(&counters),
        ));
        Self {
            link,
            _incoming_tx: incoming_tx,
            incoming_rx: Mutex::new(Some(incoming_rx)),
            counters,
            stop: Mutex::new(Some(stop_tx)),
        }
    }

    fn current_connection(&self) -> Option<Connection> {
        let link = lock(&self.link);
        link.as_ref().and_then(ManagedAuthenticatedLink::current)
    }

    fn stop(&self) {
        if let Some(stop) = lock(&self.stop).take() {
            let _ = stop.send(true);
        }
    }
}

impl Drop for PeerControl {
    fn drop(&mut self) {
        self.stop();
        // Dropping `incoming_tx` closes the bounded queue, so the actor's pump
        // task and any in-flight read tasks exit instead of waiting forever.
    }
}

#[async_trait]
impl ControlTransport for PeerControl {
    async fn send_control(&self, message: &ControlMessage) -> Result<(), ControlSendError> {
        let frame = encode_frame(message)?;
        let connection = self.current_connection().ok_or(ControlSendError::Closed)?;
        let send = async {
            let (mut send, _recv) = connection
                .open_bi()
                .await
                .map_err(|error| ControlSendError::Io(error.to_string()))?;
            send.write_all(&frame)
                .await
                .map_err(|error| ControlSendError::Io(error.to_string()))?;
            send.finish()
                .map_err(|error| ControlSendError::Io(error.to_string()))?;
            Ok::<(), ControlSendError>(())
        };
        match tokio::time::timeout(CONTROL_SEND_TIMEOUT, send).await {
            Ok(Ok(())) => {
                self.counters.sent.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Ok(Err(error)) => {
                self.counters.send_failures.fetch_add(1, Ordering::Relaxed);
                Err(error)
            }
            Err(_) => {
                self.counters.send_failures.fetch_add(1, Ordering::Relaxed);
                Err(ControlSendError::Io("control send timed out".to_string()))
            }
        }
    }

    fn take_incoming(&self) -> Option<mpsc::Receiver<ControlMessage>> {
        lock(&self.incoming_rx).take()
    }

    fn stats(&self) -> ControlStats {
        self.counters.snapshot()
    }
}

/// Watch link generations and rebuild the accept loop for each connection.
///
/// On generation change, but also on runner exit (link shutdown or drop), the
/// previous accept loop is aborted; its [`tokio::task::JoinSet`] aborts every
/// in-flight stream task, so old generations never keep reading.
async fn control_runner(
    mut stop: watch::Receiver<bool>,
    mut status: watch::Receiver<ManagedLinkStatus>,
    incoming: mpsc::Sender<ControlMessage>,
    counters: Arc<ControlCounters>,
) {
    let mut generation = None;
    let mut accept: Option<JoinHandle<()>> = None;
    loop {
        let snapshot = status.borrow().clone();
        let desired = if snapshot.phase == ManagedLinkPhase::Connected {
            snapshot
                .connection
                .clone()
                .map(|connection| (snapshot.generation, connection))
        } else {
            None
        };
        match desired {
            Some((current, connection)) if generation != Some(current) => {
                if let Some(previous) = accept.take() {
                    previous.abort();
                }
                let incoming = incoming.clone();
                let counters = Arc::clone(&counters);
                accept = Some(tokio::spawn(accept_loop(connection, incoming, counters)));
                generation = Some(current);
            }
            None => {
                if let Some(previous) = accept.take() {
                    previous.abort();
                }
                generation = None;
            }
            _ => {}
        }
        tokio::select! {
            _ = stop.changed() => break,
            changed = status.changed() => {
                if changed.is_err() {
                    break;
                }
            }
        }
    }
    if let Some(accept) = accept.take() {
        accept.abort();
    }
}

/// Accept one bidirectional stream per control message on `connection`.
///
/// At most [`CONTROL_MAX_CONCURRENT_STREAMS`] frames are read at once; each
/// read has a [`CONTROL_READ_TIMEOUT`] and decoded messages go through the
/// bounded queue (full queues drop and count). The [`tokio::task::JoinSet`]
/// owns the stream tasks so aborting this loop aborts all of them.
async fn accept_loop(
    connection: Connection,
    incoming: mpsc::Sender<ControlMessage>,
    counters: Arc<ControlCounters>,
) {
    let semaphore = Arc::new(tokio::sync::Semaphore::new(CONTROL_MAX_CONCURRENT_STREAMS));
    let mut streams = tokio::task::JoinSet::new();
    loop {
        let Ok(permit) = Arc::clone(&semaphore).acquire_owned().await else {
            break;
        };
        let Ok((_send, recv)) = connection.accept_bi().await else {
            break;
        };
        let incoming = incoming.clone();
        let counters = Arc::clone(&counters);
        streams.spawn(async move {
            let _permit = permit;
            match tokio::time::timeout(CONTROL_READ_TIMEOUT, read_control_frame(recv)).await {
                Ok(Ok(message)) => {
                    counters.received.fetch_add(1, Ordering::Relaxed);
                    deliver_incoming(&incoming, &counters, message);
                }
                Ok(Err(_)) | Err(_) => {
                    counters.malformed.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
        while streams.try_join_next().is_some() {}
    }
    // Dropping the JoinSet aborts every in-flight read task.
}

async fn read_control_frame(
    recv: quinn::RecvStream,
) -> Result<ControlMessage, crate::introduction::ControlError> {
    let mut frame = Vec::new();
    let mut limited = recv.take((MAX_CONTROL_WIRE_BYTES + 1) as u64);
    limited
        .read_to_end(&mut frame)
        .await
        .map_err(|error| crate::introduction::ControlError::InvalidJson(error.to_string()))?;
    if frame.len() > MAX_CONTROL_WIRE_BYTES {
        return Err(crate::introduction::ControlError::TooLarge(frame.len()));
    }
    decode_frame(&frame)
}

/// v0.1 transport tuning (SPEC §5.5, §9.4).
///
/// Overrides the two DATAGRAM buffers and shortens the QUIC idle timeout from
/// the SDK's 120 s default to 30 s, with a 10 s keepalive. A peer that is
/// `SIGKILL`ed sends no close frame, so without this the survivor would keep
/// reporting `Connected` until the default idle timeout expired (ticket 049).
/// Graceful leaves are unaffected: they arrive as `GoingAway` or an
/// application close frame and are handled immediately. Use this for
/// [`crate::pairing::Pairing::connect`] so the bootstrap connection and the
/// managed data link share the same tuning.
pub fn transport_tuning() -> TransportTuning {
    TransportTuning {
        datagram_send_buffer_size: Some(64 * 1024),
        datagram_receive_buffer_size: Some(256 * 1024),
        keep_alive_interval: Some(Duration::from_secs(10)),
        max_idle_timeout: Some(Duration::from_secs(30)),
        ..TransportTuning::default()
    }
}

/// A peer link carrying IPv4 packets over QUIC DATAGRAM.
pub struct QuicDatagramLink {
    /// Managed link worker, shared with the control runner; taken out by
    /// `shutdown` so it can be awaited.
    link: Arc<Mutex<Option<ManagedAuthenticatedLink>>>,
    /// SDK state/generation/current connection source (read without holding a
    /// lock across `.await`).
    status: watch::Receiver<ManagedLinkStatus>,
    /// Control-stream handle; the actor clones it before the link moves into
    /// the data-plane task (SPEC §9.6.1).
    control: Arc<PeerControl>,
    /// Keeps the mapped state channel alive after the monitor stops.
    _state_tx: watch::Sender<LinkState>,
    state_rx: watch::Receiver<LinkState>,
    monitor: Mutex<Option<JoinHandle<()>>>,
    stats: Mutex<LinkStats>,
}

impl QuicDatagramLink {
    /// Create a managed link for an already authenticated transport peer.
    ///
    /// Waits for the first authenticated generation, then rejects the link
    /// with [`TransportError::DatagramUnsupported`] if the peer cannot receive
    /// DATAGRAMs. There is no Stream fallback.
    pub async fn new(
        peer: &Arc<ConnectedTransportPeer>,
        tuning: &TransportTuning,
    ) -> Result<Self, NetError> {
        tuning
            .validate()
            .map_err(|error| NetError::Internal(format!("invalid transport tuning: {error:?}")))?;

        let manager = peer.manage_link_with_options(LinkOptions {
            prefer_shared_path: true,
        });
        let mut status = manager.subscribe();

        let connected = tokio::time::timeout(FIRST_CONNECTION_TIMEOUT, async {
            loop {
                let snapshot = status.borrow().clone();
                match snapshot.phase {
                    ManagedLinkPhase::Connected => {
                        let has_datagram = snapshot
                            .connection
                            .as_ref()
                            .and_then(|connection| connection.max_datagram_size())
                            .is_some();
                        return if has_datagram {
                            Ok(snapshot)
                        } else {
                            Err(TransportError::DatagramUnsupported)
                        };
                    }
                    ManagedLinkPhase::AuthenticationFailed | ManagedLinkPhase::Stopped => {
                        return Err(TransportError::LinkClosed);
                    }
                    ManagedLinkPhase::Connecting | ManagedLinkPhase::Reconnecting => {}
                }
                status
                    .changed()
                    .await
                    .map_err(|_| TransportError::LinkClosed)?;
            }
        })
        .await;

        let initial = match connected {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(error)) => {
                manager.shutdown().await;
                return Err(error.into());
            }
            Err(_) => {
                manager.shutdown().await;
                return Err(TransportError::LinkClosed.into());
            }
        };

        let (state_tx, state_rx) = watch::channel(map_state(&initial));
        let mut monitor_status = status.clone();
        let monitor_tx = state_tx.clone();
        // The SDK's managed-link worker locally shuts the auxiliary connection
        // down before publishing `Reconnecting`, which overwrites the remote's
        // application close reason with `LocallyClosed`. The session's
        // bootstrap QUIC is never closed locally on this side, so its close
        // reason reliably says whether the remote ended the whole transport
        // session (ticket 045).
        let bootstrap = peer.bootstrap.clone();
        let monitor = tokio::spawn(async move {
            let bootstrap_close = bootstrap.closed();
            tokio::pin!(bootstrap_close);
            let mut bootstrap_closed = false;
            // Ticket 050: the bootstrap QUIC loss is remembered permanently
            // for this link, while the deadline is re-armable. It is armed
            // while the SDK is `Reconnecting` after the loss; a newer
            // `Connected` generation disarms it, and a later `Reconnecting`
            // starts a fresh window.
            let mut window = ReconnectTerminalWindow::new(RECONNECT_TERMINAL_WINDOW);
            loop {
                // Re-create the timer each iteration so a cancelled window
                // never wakes the loop. Without an armed window this branch is
                // disabled by its guard.
                let deadline = window.deadline;
                let window_timer = async {
                    match deadline {
                        Some(deadline) => {
                            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline))
                                .await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    biased;
                    reason = &mut bootstrap_close, if !bootstrap_closed => {
                        bootstrap_closed = true;
                        if is_graceful_remote_close(Some(&reason)) {
                            let generation = monitor_status.borrow().generation;
                            let _ = monitor_tx.send_replace(
                                LinkState::RemoteLeft { generation },
                            );
                            break;
                        }
                        // A timeout/reset on the bootstrap is not a leave by
                        // itself. Remember the loss permanently and arm the
                        // terminal window if the SDK is already reconnecting;
                        // otherwise a later `Reconnecting` will arm it.
                        let snapshot = monitor_status.borrow().clone();
                        window.record_bootstrap_loss(
                            Instant::now(),
                            snapshot.phase,
                            snapshot.generation,
                        );
                    }
                    changed = monitor_status.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let snapshot = monitor_status.borrow().clone();
                        let terminal = matches!(
                            snapshot.phase,
                            ManagedLinkPhase::AuthenticationFailed | ManagedLinkPhase::Stopped
                        );
                        window.observe(
                            Instant::now(),
                            snapshot.phase,
                            snapshot.generation,
                        );
                        let _ = monitor_tx.send_replace(map_state(&snapshot));
                        if terminal {
                            break;
                        }
                    }
                    _ = window_timer, if window.deadline.is_some() => {
                        let snapshot = monitor_status.borrow().clone();
                        if window.expired(Instant::now(), snapshot.phase) {
                            let _ = monitor_tx.send_replace(
                                LinkState::ReconnectExhausted {
                                    generation: snapshot.generation,
                                },
                            );
                            break;
                        }
                        // A `Connected` snapshot disarms defensively; the
                        // permanent loss flag lets a later `Reconnecting`
                        // re-arm instead of retrying forever.
                    }
                }
            }
        });

        let link = Arc::new(Mutex::new(Some(manager)));
        let control = Arc::new(PeerControl::new(Arc::clone(&link), status.clone()));
        Ok(Self {
            link,
            status,
            control,
            _state_tx: state_tx,
            state_rx,
            monitor: Mutex::new(Some(monitor)),
            stats: Mutex::new(LinkStats::default()),
        })
    }

    /// Control-stream handle for this peer.
    ///
    /// The actor clones it before boxing the link into the data-plane task.
    pub fn control(&self) -> Arc<PeerControl> {
        Arc::clone(&self.control)
    }

    /// Snapshot the current authenticated connection without holding the lock.
    fn current_connection(&self) -> Option<Connection> {
        let link = lock(&self.link);
        link.as_ref().and_then(ManagedAuthenticatedLink::current)
    }

    /// Wait until the managed link publishes a `Connected` generation newer
    /// than `min_generation`, or closes permanently.
    async fn wait_for_new_generation(&mut self, min_generation: u64) -> Result<(), LinkError> {
        loop {
            if self.status.changed().await.is_err() {
                return Err(LinkError::Closed);
            }
            let snapshot = self.status.borrow().clone();
            match snapshot.phase {
                ManagedLinkPhase::Connected if snapshot.generation > min_generation => {
                    return Ok(());
                }
                ManagedLinkPhase::AuthenticationFailed | ManagedLinkPhase::Stopped => {
                    return Err(LinkError::Closed);
                }
                ManagedLinkPhase::Connecting
                | ManagedLinkPhase::Connected
                | ManagedLinkPhase::Reconnecting => {}
            }
        }
    }
}

impl Drop for QuicDatagramLink {
    fn drop(&mut self) {
        if let Ok(mut monitor) = self.monitor.lock() {
            if let Some(handle) = monitor.take() {
                handle.abort();
            }
        }
        if let Ok(mut link) = self.link.lock() {
            // Dropping the managed link signals its worker to stop.
            link.take();
        }
    }
}

/// Convert a `Connection::rtt()` duration into whole milliseconds.
fn duration_ms(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

#[async_trait]
impl PacketLink for QuicDatagramLink {
    fn max_packet_size(&self) -> usize {
        self.current_connection()
            .and_then(|connection| connection.max_datagram_size())
            .unwrap_or(0)
    }

    fn try_send(&self, packet: Bytes) -> Result<(), SendError> {
        let Some(connection) = self.current_connection() else {
            return Err(SendError::Closed);
        };
        let length = packet.len() as u64;
        match connection.send_datagram(packet) {
            Ok(()) => {
                let mut stats = lock(&self.stats);
                stats.sent_packets = stats.sent_packets.saturating_add(1);
                stats.sent_bytes = stats.sent_bytes.saturating_add(length);
                Ok(())
            }
            Err(SendDatagramError::TooLarge) => Err(SendError::TooLarge),
            Err(SendDatagramError::UnsupportedByPeer) => Err(SendError::Unsupported),
            Err(SendDatagramError::Disabled | SendDatagramError::ConnectionLost(_)) => {
                Err(SendError::Closed)
            }
        }
    }

    async fn recv(&mut self) -> Result<Bytes, LinkError> {
        loop {
            // Clone the status so no lock is held across `.await`.
            let snapshot = self.status.borrow().clone();
            match snapshot.phase {
                ManagedLinkPhase::Connected => {
                    let Some(connection) = snapshot.connection.clone() else {
                        self.wait_for_new_generation(snapshot.generation).await?;
                        continue;
                    };
                    if connection.close_reason().is_some() {
                        self.wait_for_new_generation(snapshot.generation).await?;
                        continue;
                    }
                    match connection.read_datagram().await {
                        Ok(packet) => {
                            let mut stats = lock(&self.stats);
                            stats.received_packets = stats.received_packets.saturating_add(1);
                            stats.received_bytes =
                                stats.received_bytes.saturating_add(packet.len() as u64);
                            return Ok(packet);
                        }
                        Err(_) => {
                            // The connection died under us; wait for the
                            // worker's next authenticated generation.
                            self.wait_for_new_generation(snapshot.generation).await?;
                        }
                    }
                }
                ManagedLinkPhase::Connecting | ManagedLinkPhase::Reconnecting => {
                    self.wait_for_new_generation(snapshot.generation).await?;
                }
                ManagedLinkPhase::AuthenticationFailed | ManagedLinkPhase::Stopped => {
                    return Err(LinkError::Closed);
                }
            }
        }
    }

    fn subscribe_state(&self) -> watch::Receiver<LinkState> {
        self.state_rx.clone()
    }

    fn control(&self) -> Option<Arc<dyn ControlTransport>> {
        Some(Arc::clone(&self.control) as Arc<dyn ControlTransport>)
    }

    fn stats(&self) -> LinkStats {
        let snapshot = self.status.borrow().clone();
        let mut stats = *lock(&self.stats);
        stats.generation = snapshot.generation;
        let connected = snapshot.phase == ManagedLinkPhase::Connected;
        stats.effective_mtu = if connected {
            snapshot
                .connection
                .as_ref()
                .and_then(|connection| connection.max_datagram_size())
                .map_or(0, |size| effective_mtu(u16::MAX, size))
        } else {
            0
        };
        stats.rtt_ms = snapshot
            .connection
            .as_ref()
            .map(|connection| duration_ms(connection.rtt()));
        stats
    }

    async fn shutdown(&self) {
        self.control.stop();
        let monitor = lock(&self.monitor).take();
        if let Some(handle) = monitor {
            handle.abort();
            let _ = handle.await;
        }
        let link = lock(&self.link).take();
        if let Some(link) = link {
            link.shutdown().await;
            // `AuthenticatedQuicLink::shutdown` only queues the application
            // close frame; the SDK exposes no explicit flush. Hold the runtime
            // for one short bounded window so the quinn driver can send it
            // before the endpoint and process go away (ticket 045). This is a
            // best-effort delivery window, not a connection timeout.
            tokio::time::sleep(LINK_CLOSE_FLUSH_WINDOW).await;
        }
    }
}

/// Whether a close reason is a deliberate application close (code 0).
///
/// `ConnectedTransportPeer`'s bootstrap connection is closed with code 0 by
/// the SDK when the remote owner drops it; `AuthenticatedQuicLink::shutdown`
/// uses the same code for the auxiliary link. Timeouts, transport errors,
/// connection resets and local closes are failures, so they keep the
/// reconnecting semantics.
///
/// Known limitation (ticket 045 review): quinn's `ConnectionRef::drop`
/// implicit close also uses application code 0 with an empty reason. A clean
/// drop or panic unwind can therefore look exactly like a deliberate leave and
/// be classified as `RemoteLeft`. We accept that trade-off: `SIGKILL` and a
/// pulled cable emit no close frame at all and still produce `Reconnecting`.
/// The alternative — an ordering/timing heuristic on top of the close reason —
/// would be fragile and could silently reintroduce the 120 s false
/// `Connected` window this fallback exists to remove.
fn is_graceful_remote_close(reason: Option<&ConnectionError>) -> bool {
    matches!(
        reason,
        Some(ConnectionError::ApplicationClosed(close)) if close.error_code == 0u32.into()
    )
}

/// Re-armable local terminal window for a lost bootstrap QUIC (ticket 050).
///
/// Pure timing policy so the state machine can be unit tested without a real
/// clock. The bootstrap loss is permanent for the link (there is no second
/// close event to observe), but the deadline is not: a newer `Connected`
/// generation disarms it and a later `Reconnecting` arms a fresh one. That
/// prevents the previous design's permanent disarm when the timer fired in a
/// non-`Reconnecting` phase.
#[derive(Debug)]
struct ReconnectTerminalWindow {
    window: Duration,
    /// Set permanently by a non-graceful bootstrap close.
    bootstrap_lost: bool,
    /// Deadline of the window currently armed; `None` before any
    /// `Reconnecting` observation or after a recovery.
    deadline: Option<Instant>,
    /// Highest `Connected` generation seen when the current window was armed.
    /// Only a strictly newer generation counts as recovery; a stale duplicate
    /// of the same generation does not disarm the window.
    armed_generation: u64,
}

impl ReconnectTerminalWindow {
    fn new(window: Duration) -> Self {
        Self {
            window,
            bootstrap_lost: false,
            deadline: None,
            armed_generation: 0,
        }
    }

    /// Record a non-graceful bootstrap close at `now`.
    ///
    /// Arms immediately when the SDK is already `Reconnecting` (including a
    /// close observed during an ongoing reconnect); otherwise the next
    /// `Reconnecting` observation arms a fresh window.
    fn record_bootstrap_loss(&mut self, now: Instant, phase: ManagedLinkPhase, generation: u64) {
        self.bootstrap_lost = true;
        self.arm_if_reconnecting(now, phase, generation);
    }

    /// Observe an SDK phase snapshot.
    ///
    /// A `Connected` generation newer than the one at arming is a real
    /// recovery: disarm the deadline but keep `bootstrap_lost` so a later
    /// `Reconnecting` can arm again. A `Reconnecting` snapshot with no armed
    /// deadline starts a fresh [`Self::window`].
    fn observe(&mut self, now: Instant, phase: ManagedLinkPhase, generation: u64) {
        if !self.bootstrap_lost {
            return;
        }
        if phase == ManagedLinkPhase::Connected && generation > self.armed_generation {
            self.deadline = None;
            return;
        }
        self.arm_if_reconnecting(now, phase, generation);
    }

    fn arm_if_reconnecting(&mut self, now: Instant, phase: ManagedLinkPhase, generation: u64) {
        if phase == ManagedLinkPhase::Reconnecting && self.deadline.is_none() {
            self.deadline = Some(now + self.window);
            self.armed_generation = generation;
        }
    }

    /// Whether the armed deadline has passed and the peer must go terminal.
    ///
    /// A `Connected` snapshot at expiry disarms defensively (the link is not
    /// retrying, so there is nothing to exhaust yet); `Connecting`,
    /// `Reconnecting`, `AuthenticationFailed` and `Stopped` all terminate.
    fn expired(&mut self, now: Instant, phase: ManagedLinkPhase) -> bool {
        if !self.bootstrap_lost {
            return false;
        }
        let Some(deadline) = self.deadline else {
            return false;
        };
        if now < deadline {
            return false;
        }
        if phase == ManagedLinkPhase::Connected {
            self.deadline = None;
            return false;
        }
        true
    }
}

fn map_state(status: &ManagedLinkStatus) -> LinkState {
    match status.phase {
        ManagedLinkPhase::Connecting => LinkState::Connecting,
        ManagedLinkPhase::Connected => LinkState::Connected {
            generation: status.generation,
        },
        ManagedLinkPhase::Reconnecting => LinkState::Reconnecting {
            generation: status.generation,
        },
        ManagedLinkPhase::AuthenticationFailed | ManagedLinkPhase::Stopped => LinkState::Failed {
            generation: status.generation,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(phase: ManagedLinkPhase, generation: u64) -> ManagedLinkStatus {
        ManagedLinkStatus {
            phase,
            generation,
            connection: None,
            local_udp: None,
            remote_udp: None,
            last_error: None,
        }
    }

    #[test]
    fn transport_tuning_overrides_datagram_buffers_and_crash_detection() {
        let tuning = transport_tuning();
        assert_eq!(tuning.datagram_send_buffer_size, Some(64 * 1024));
        assert_eq!(tuning.datagram_receive_buffer_size, Some(256 * 1024));
        assert_eq!(tuning.initial_mtu, None);
        assert_eq!(tuning.min_mtu, None);
        assert_eq!(tuning.mtu_discovery_upper_bound, None);
        assert_eq!(tuning.keep_alive_interval, Some(Duration::from_secs(10)));
        assert_eq!(tuning.max_idle_timeout, Some(Duration::from_secs(30)));
        tuning.validate().expect("v0.1 tuning must be valid");
    }

    /// Ticket 049: an ungraceful peer loss is detected by the QUIC idle
    /// timeout, so the configured values must meet the SDK's crash-detection
    /// bounds (idle >= 30 s and >= 3x keepalive) exactly.
    #[test]
    fn transport_tuning_meets_sdk_crash_detection_bounds() {
        let tuning = transport_tuning();
        let keep_alive = tuning
            .keep_alive_interval
            .expect("crash detection requires an explicit keepalive");
        let idle = tuning
            .max_idle_timeout
            .expect("crash detection requires an explicit idle timeout");
        assert_eq!(keep_alive, Duration::from_secs(10));
        assert_eq!(idle, Duration::from_secs(30));
        assert!(idle >= Duration::from_secs(30), "SDK minimum idle timeout");
        assert!(
            idle >= keep_alive.saturating_mul(3),
            "SDK requires idle >= 3x keepalive"
        );
        tuning
            .validate()
            .expect("SDK must accept the crash-detection tuning");
    }

    #[test]
    fn sdk_phases_map_to_link_states() {
        assert_eq!(
            map_state(&status(ManagedLinkPhase::Connecting, 0)),
            LinkState::Connecting
        );
        assert_eq!(
            map_state(&status(ManagedLinkPhase::Connected, 3)),
            LinkState::Connected { generation: 3 }
        );
        assert_eq!(
            map_state(&status(ManagedLinkPhase::Reconnecting, 3)),
            LinkState::Reconnecting { generation: 3 }
        );
        assert_eq!(
            map_state(&status(ManagedLinkPhase::AuthenticationFailed, 3)),
            LinkState::Failed { generation: 3 }
        );
        assert_eq!(
            map_state(&status(ManagedLinkPhase::Stopped, 3)),
            LinkState::Failed { generation: 3 }
        );
    }

    #[test]
    fn full_incoming_queue_drops_and_counts_instead_of_growing() {
        let counters = ControlCounters::default();
        let (tx, mut rx) = mpsc::channel(1);
        let message = ControlMessage::new(
            "m-1",
            "10.77.0.2".parse().unwrap(),
            "10.77.0.1".parse().unwrap(),
            crate::introduction::ControlBody::PairCommit {
                session_id: "s-1".to_string(),
            },
        );

        deliver_incoming(&tx, &counters, message.clone());
        deliver_incoming(&tx, &counters, message.clone());

        assert_eq!(counters.snapshot().dropped, 1);
        assert_eq!(
            counters.snapshot().received,
            0,
            "received is timed elsewhere"
        );
        assert_eq!(rx.try_recv().expect("one queued message"), message);
        assert!(rx.try_recv().is_err());

        drop(rx);
        // A closed queue is ignored, not counted as a drop.
        deliver_incoming(&tx, &counters, message);
        assert_eq!(counters.snapshot().dropped, 1);
    }

    #[test]
    fn graceful_close_code_is_zero_and_everything_else_reconnects() {
        let application_close = |code: u32| {
            ConnectionError::ApplicationClosed(quinn::ApplicationClose {
                error_code: code.into(),
                reason: Bytes::from_static(b"auxiliary connection closed"),
            })
        };

        assert!(is_graceful_remote_close(Some(&application_close(0))));
        assert!(
            !is_graceful_remote_close(Some(&application_close(1))),
            "non-zero application codes are failures, not a graceful leave"
        );
        assert!(!is_graceful_remote_close(Some(&ConnectionError::TimedOut)));
        assert!(!is_graceful_remote_close(Some(
            &ConnectionError::LocallyClosed
        )));
        assert!(!is_graceful_remote_close(Some(
            &ConnectionError::ConnectionClosed(quinn::ConnectionClose {
                error_code: quinn::TransportErrorCode::crypto(0),
                frame_type: None,
                reason: Bytes::new(),
            })
        )));
        assert!(!is_graceful_remote_close(None));
    }

    #[test]
    fn terminal_window_is_sixty_seconds() {
        assert_eq!(RECONNECT_TERMINAL_WINDOW, Duration::from_secs(60));
    }

    #[test]
    fn no_bootstrap_loss_never_expires() {
        let now = Instant::now();
        let mut window = ReconnectTerminalWindow::new(Duration::from_secs(60));
        assert!(!window.expired(
            now + Duration::from_secs(3600),
            ManagedLinkPhase::Reconnecting
        ));
        assert!(window.deadline.is_none());
    }

    #[test]
    fn bootstrap_loss_while_reconnecting_arms_and_expires() {
        let now = Instant::now();
        let window_len = Duration::from_secs(60);
        let mut window = ReconnectTerminalWindow::new(window_len);

        window.record_bootstrap_loss(now, ManagedLinkPhase::Reconnecting, 3);
        assert!(window.bootstrap_lost);
        assert_eq!(window.deadline, Some(now + window_len));
        assert!(
            !window.expired(
                now + window_len - Duration::from_secs(1),
                ManagedLinkPhase::Reconnecting
            ),
            "the window has not expired yet"
        );
        assert!(
            window.expired(now + window_len, ManagedLinkPhase::Reconnecting),
            "a full window while reconnecting is exhausted"
        );
    }

    #[test]
    fn bootstrap_loss_while_connected_arms_on_the_next_reconnecting() {
        let now = Instant::now();
        let window_len = Duration::from_secs(60);
        let mut window = ReconnectTerminalWindow::new(window_len);

        // The bootstrap can close while the SDK still reports Connected; no
        // window is armed until the link actually starts reconnecting.
        window.record_bootstrap_loss(now, ManagedLinkPhase::Connected, 3);
        assert!(window.bootstrap_lost);
        assert_eq!(window.deadline, None);
        assert!(
            !window.expired(now + window_len, ManagedLinkPhase::Connected),
            "no armed window yet"
        );

        let reconnecting_at = now + Duration::from_secs(5);
        window.observe(reconnecting_at, ManagedLinkPhase::Reconnecting, 3);
        assert_eq!(window.deadline, Some(reconnecting_at + window_len));
        assert!(
            window.expired(reconnecting_at + window_len, ManagedLinkPhase::Reconnecting),
            "a full window after the first Reconnecting is exhausted"
        );
    }

    #[test]
    fn newer_connected_generation_disarms_but_a_later_reconnecting_rearms() {
        let now = Instant::now();
        let window_len = Duration::from_secs(60);
        let mut window = ReconnectTerminalWindow::new(window_len);

        window.record_bootstrap_loss(now, ManagedLinkPhase::Reconnecting, 3);
        assert!(window.deadline.is_some());

        // A newer authenticated generation is a real recovery: disarm.
        window.observe(now + Duration::from_secs(2), ManagedLinkPhase::Connected, 4);
        assert_eq!(window.deadline, None);
        assert!(
            window.bootstrap_lost,
            "recovery must not forget the original bootstrap loss"
        );

        // A later Reconnecting must arm a fresh window, not retry forever.
        let rearmed_at = now + Duration::from_secs(10);
        window.observe(rearmed_at, ManagedLinkPhase::Reconnecting, 4);
        assert_eq!(window.deadline, Some(rearmed_at + window_len));
        assert!(window.expired(rearmed_at + window_len, ManagedLinkPhase::Reconnecting));
    }

    #[test]
    fn same_generation_connected_does_not_disarm_the_window() {
        let now = Instant::now();
        let window_len = Duration::from_secs(60);
        let mut window = ReconnectTerminalWindow::new(window_len);

        window.record_bootstrap_loss(now, ManagedLinkPhase::Reconnecting, 3);
        // A stale duplicate of the generation present at the loss is not a
        // recovery.
        window.observe(now + Duration::from_secs(2), ManagedLinkPhase::Connected, 3);
        assert!(window.deadline.is_some());
        assert!(window.expired(now + window_len, ManagedLinkPhase::Reconnecting));
    }

    #[test]
    fn expiry_in_connecting_and_terminal_phases_terminates() {
        let now = Instant::now();
        let window_len = Duration::from_secs(60);
        for phase in [
            ManagedLinkPhase::Connecting,
            ManagedLinkPhase::Reconnecting,
            ManagedLinkPhase::AuthenticationFailed,
            ManagedLinkPhase::Stopped,
        ] {
            let mut window = ReconnectTerminalWindow::new(window_len);
            window.record_bootstrap_loss(now, ManagedLinkPhase::Reconnecting, 3);
            assert!(
                window.expired(now + window_len, phase),
                "expiry must terminate while {phase:?}"
            );
        }
    }

    #[test]
    fn expiry_while_connected_disarms_defensively_and_can_rearm() {
        let now = Instant::now();
        let window_len = Duration::from_secs(60);
        let mut window = ReconnectTerminalWindow::new(window_len);

        window.record_bootstrap_loss(now, ManagedLinkPhase::Reconnecting, 3);
        assert!(
            !window.expired(now + window_len, ManagedLinkPhase::Connected),
            "a Connected snapshot at expiry must not fabricate a terminal failure"
        );
        assert_eq!(window.deadline, None, "it disarms defensively");

        // The permanent loss flag still allows a later Reconnecting to arm.
        window.observe(
            now + window_len + Duration::from_secs(1),
            ManagedLinkPhase::Reconnecting,
            3,
        );
        assert!(window.deadline.is_some(), "a later Reconnecting re-arms");
    }

    #[test]
    fn rtt_durations_convert_to_milliseconds() {
        assert_eq!(duration_ms(Duration::from_millis(42)), 42);
        assert_eq!(duration_ms(Duration::from_micros(999)), 0);
        assert_eq!(
            duration_ms(Duration::from_secs(u64::from(u32::MAX) + 1)),
            u32::MAX
        );
    }
}
