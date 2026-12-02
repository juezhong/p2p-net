//! Production [`PacketLink`] backed by the SDK's managed authenticated QUIC.
//!
//! SPEC §6.3 / §5.5: one `QuicDatagramLink` per peer owns a managed link that
//! keeps re-authenticating after a path failure, and exposes a single QUIC
//! DATAGRAM channel whose payload is one complete IPv4 packet. SDK/QUIC types
//! stay private; callers only see [`PacketLink`].

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use p2p_sdk::transport_session::{
    ConnectedTransportPeer, LinkOptions, ManagedAuthenticatedLink, ManagedLinkPhase,
    ManagedLinkStatus,
};
use p2p_sdk::TransportTuning;
use quinn::{Connection, SendDatagramError};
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

/// Control-channel counters shared by the accept loop and senders.
#[derive(Debug, Default)]
struct ControlCounters {
    sent: AtomicU64,
    send_failures: AtomicU64,
    received: AtomicU64,
    malformed: AtomicU64,
}

impl ControlCounters {
    fn snapshot(&self) -> ControlStats {
        ControlStats {
            sent: self.sent.load(Ordering::Relaxed),
            send_failures: self.send_failures.load(Ordering::Relaxed),
            received: self.received.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            replays: 0,
        }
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
    incoming_tx: mpsc::UnboundedSender<ControlMessage>,
    incoming_rx: Mutex<Option<mpsc::UnboundedReceiver<ControlMessage>>>,
    counters: Arc<ControlCounters>,
    runner: Mutex<Option<JoinHandle<()>>>,
}

impl PeerControl {
    fn new(
        link: Arc<Mutex<Option<ManagedAuthenticatedLink>>>,
        status: watch::Receiver<ManagedLinkStatus>,
    ) -> Self {
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        let counters = Arc::new(ControlCounters::default());
        let runner = tokio::spawn(control_runner(
            status.clone(),
            incoming_tx.clone(),
            Arc::clone(&counters),
        ));
        Self {
            link,
            incoming_tx,
            incoming_rx: Mutex::new(Some(incoming_rx)),
            counters,
            runner: Mutex::new(Some(runner)),
        }
    }

    fn current_connection(&self) -> Option<Connection> {
        let link = lock(&self.link);
        link.as_ref().and_then(ManagedAuthenticatedLink::current)
    }

    fn stop(&self) {
        if let Some(handle) = lock(&self.runner).take() {
            handle.abort();
        }
    }
}

impl Drop for PeerControl {
    fn drop(&mut self) {
        self.stop();
        if let Ok(mut runner) = self.runner.lock() {
            runner.take();
        }
        // Dropping the sender closes the incoming channel, which lets the
        // actor's pump task exit.
        let _ = &self.incoming_tx;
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

    fn take_incoming(&self) -> Option<mpsc::UnboundedReceiver<ControlMessage>> {
        lock(&self.incoming_rx).take()
    }

    fn stats(&self) -> ControlStats {
        self.counters.snapshot()
    }
}

/// Watch link generations and rebuild the accept loop for each connection.
async fn control_runner(
    mut status: watch::Receiver<ManagedLinkStatus>,
    incoming: mpsc::UnboundedSender<ControlMessage>,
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
        if status.changed().await.is_err() {
            break;
        }
    }
    if let Some(accept) = accept.take() {
        accept.abort();
    }
}

/// Accept one bidirectional stream per control message on `connection`.
async fn accept_loop(
    connection: Connection,
    incoming: mpsc::UnboundedSender<ControlMessage>,
    counters: Arc<ControlCounters>,
) {
    while let Ok((_send, recv)) = connection.accept_bi().await {
        let incoming = incoming.clone();
        let counters = Arc::clone(&counters);
        tokio::spawn(async move {
            match read_control_frame(recv).await {
                Ok(message) => {
                    counters.received.fetch_add(1, Ordering::Relaxed);
                    let _ = incoming.send(message);
                }
                Err(_) => {
                    counters.malformed.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
    }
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

/// v0.1 DATAGRAM buffer tuning (SPEC §5.5).
///
/// Only the two DATAGRAM buffers are overridden; every other transport knob
/// keeps the SDK default. Use this for [`crate::pairing::Pairing::connect`] so
/// the bootstrap connection and the managed data link share the same tuning.
pub fn transport_tuning() -> TransportTuning {
    TransportTuning {
        datagram_send_buffer_size: Some(64 * 1024),
        datagram_receive_buffer_size: Some(256 * 1024),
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
        let monitor = tokio::spawn(async move {
            loop {
                if monitor_status.changed().await.is_err() {
                    break;
                }
                let snapshot = monitor_status.borrow().clone();
                let terminal = matches!(
                    snapshot.phase,
                    ManagedLinkPhase::AuthenticationFailed | ManagedLinkPhase::Stopped
                );
                let _ = monitor_tx.send_replace(map_state(&snapshot));
                if terminal {
                    break;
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
        }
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
    fn transport_tuning_only_overrides_datagram_buffers() {
        let tuning = transport_tuning();
        assert_eq!(tuning.datagram_send_buffer_size, Some(64 * 1024));
        assert_eq!(tuning.datagram_receive_buffer_size, Some(256 * 1024));
        assert_eq!(tuning.initial_mtu, None);
        assert_eq!(tuning.min_mtu, None);
        assert_eq!(tuning.mtu_discovery_upper_bound, None);
        assert_eq!(tuning.keep_alive_interval, None);
        assert_eq!(tuning.max_idle_timeout, None);
        tuning.validate().expect("v0.1 tuning must be valid");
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
    fn rtt_durations_convert_to_milliseconds() {
        assert_eq!(duration_ms(Duration::from_millis(42)), 42);
        assert_eq!(duration_ms(Duration::from_micros(999)), 0);
        assert_eq!(
            duration_ms(Duration::from_secs(u64::from(u32::MAX) + 1)),
            u32::MAX
        );
    }
}
