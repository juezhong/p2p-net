//! In-memory [`PacketLink`] pair for tests (SPEC §6.3).
//!
//! [`MockLink::pair`] returns two links joined back-to-back plus one
//! [`MockControls`] handle per side. `try_send` on one link delivers the
//! packet to the other link's `recv`; the controls can inject packets, change
//! the advertised maximum packet size, and drive the link state machine.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::{mpsc, watch};

use crate::link::{effective_mtu, LinkError, LinkState, LinkStats, PacketLink, SendError};
use crate::util::lock;

/// Capacity of the in-memory receive queue between paired links.
const MOCK_QUEUE_CAPACITY: usize = 1024;
/// Generation of a freshly created, already-connected mock link.
const INITIAL_GENERATION: u64 = 1;
/// Fixed round-trip time reported by every [`MockLink`].
pub const MOCK_RTT_MS: u32 = 7;

/// Test handle for the far end of a [`MockLink`].
#[derive(Debug)]
pub struct MockControls {
    outbound: mpsc::Sender<Bytes>,
    state: watch::Sender<LinkState>,
    generation: Arc<AtomicU64>,
    max_packet_size: Arc<AtomicUsize>,
    stats: Arc<Mutex<LinkStats>>,
}

impl MockControls {
    /// Deliver `packet` to the paired link's `recv`.
    pub fn push(&self, packet: Bytes) {
        let _ = self.outbound.try_send(packet);
    }

    /// Move this link to `Reconnecting { generation }`.
    pub fn disconnect(&self) {
        let generation = self.generation.load(Ordering::SeqCst);
        self.state
            .send_replace(LinkState::Reconnecting { generation });
    }

    /// Move this link to `Connected { generation + 1 }` and reset its counters.
    pub fn reconnect(&self) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let effective_mtu = effective_mtu(u16::MAX, self.max_packet_size.load(Ordering::SeqCst));
        *lock(&self.stats) = LinkStats {
            generation,
            effective_mtu,
            rtt_ms: Some(MOCK_RTT_MS),
            ..LinkStats::default()
        };
        self.state.send_replace(LinkState::Connected { generation });
    }

    /// Permanently close this link.
    pub fn close(&self) {
        self.state.send_replace(LinkState::Closed);
    }

    /// Move this link to `RemoteLeft { generation }`, simulating the SDK
    /// classifying a remote graceful application close (ticket 045).
    pub fn remote_left(&self) {
        let generation = self.generation.load(Ordering::SeqCst);
        self.state
            .send_replace(LinkState::RemoteLeft { generation });
    }

    /// Permanently fail this link (`AuthenticationFailed`/`Stopped`).
    pub fn fail(&self) {
        let generation = self.generation.load(Ordering::SeqCst);
        self.state.send_replace(LinkState::Failed { generation });
    }

    /// Exhaust the reconnect terminal window (ticket 050).
    pub fn exhaust_reconnect_window(&self) {
        let generation = self.generation.load(Ordering::SeqCst);
        self.state
            .send_replace(LinkState::ReconnectExhausted { generation });
    }

    /// Change the largest packet this link accepts.
    pub fn set_max_packet_size(&self, size: usize) {
        self.max_packet_size.store(size, Ordering::SeqCst);
        lock(&self.stats).effective_mtu = effective_mtu(u16::MAX, size);
    }
}

/// An in-memory link joined to exactly one peer link.
#[derive(Debug)]
pub struct MockLink {
    inbound: mpsc::Receiver<Bytes>,
    outbound: mpsc::Sender<Bytes>,
    state_rx: watch::Receiver<LinkState>,
    max_packet_size: Arc<AtomicUsize>,
    stats: Arc<Mutex<LinkStats>>,
}

impl MockLink {
    /// Create a connected link pair with the given maximum packet size and
    /// return each link with its own control handle.
    pub fn pair(max_packet_size: usize) -> (MockLink, MockLink, MockControls, MockControls) {
        let (a_tx, a_rx) = mpsc::channel(MOCK_QUEUE_CAPACITY);
        let (b_tx, b_rx) = mpsc::channel(MOCK_QUEUE_CAPACITY);

        let a_state = watch::channel(LinkState::Connected {
            generation: INITIAL_GENERATION,
        });
        let b_state = watch::channel(LinkState::Connected {
            generation: INITIAL_GENERATION,
        });

        let a_max = Arc::new(AtomicUsize::new(max_packet_size));
        let b_max = Arc::new(AtomicUsize::new(max_packet_size));
        let a_gen = Arc::new(AtomicU64::new(INITIAL_GENERATION));
        let b_gen = Arc::new(AtomicU64::new(INITIAL_GENERATION));
        let a_stats = Arc::new(Mutex::new(LinkStats {
            generation: INITIAL_GENERATION,
            effective_mtu: effective_mtu(u16::MAX, max_packet_size),
            rtt_ms: Some(MOCK_RTT_MS),
            ..LinkStats::default()
        }));
        let b_stats = Arc::new(Mutex::new(LinkStats {
            generation: INITIAL_GENERATION,
            effective_mtu: effective_mtu(u16::MAX, max_packet_size),
            rtt_ms: Some(MOCK_RTT_MS),
            ..LinkStats::default()
        }));

        let link_a = MockLink {
            inbound: a_rx,
            outbound: b_tx.clone(),
            state_rx: a_state.1,
            max_packet_size: Arc::clone(&a_max),
            stats: Arc::clone(&a_stats),
        };
        let link_b = MockLink {
            inbound: b_rx,
            outbound: a_tx.clone(),
            state_rx: b_state.1,
            max_packet_size: Arc::clone(&b_max),
            stats: Arc::clone(&b_stats),
        };

        let controls_a = MockControls {
            outbound: b_tx,
            state: a_state.0,
            generation: a_gen,
            max_packet_size: a_max,
            stats: a_stats,
        };
        let controls_b = MockControls {
            outbound: a_tx,
            state: b_state.0,
            generation: b_gen,
            max_packet_size: b_max,
            stats: b_stats,
        };

        (link_a, link_b, controls_a, controls_b)
    }
}

#[async_trait]
impl PacketLink for MockLink {
    fn max_packet_size(&self) -> usize {
        self.max_packet_size.load(Ordering::SeqCst)
    }

    fn try_send(&self, packet: Bytes) -> Result<(), SendError> {
        if packet.len() > self.max_packet_size() {
            return Err(SendError::TooLarge);
        }
        if !matches!(*self.state_rx.borrow(), LinkState::Connected { .. }) {
            return Err(SendError::Closed);
        }
        let len = packet.len();
        match self.outbound.try_send(packet) {
            Ok(()) => {
                let mut stats = lock(&self.stats);
                stats.sent_packets += 1;
                stats.sent_bytes += len as u64;
                Ok(())
            }
            Err(mpsc::error::TrySendError::Full(_)) => Err(SendError::Full),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(SendError::Closed),
        }
    }

    async fn recv(&mut self) -> Result<Bytes, LinkError> {
        loop {
            if matches!(*self.state_rx.borrow(), LinkState::Closed) {
                return Err(LinkError::Closed);
            }
            tokio::select! {
                received = self.inbound.recv() => {
                    return match received {
                        Some(packet) => {
                            let mut stats = lock(&self.stats);
                            stats.received_packets += 1;
                            stats.received_bytes += packet.len() as u64;
                            Ok(packet)
                        }
                        None => Err(LinkError::Closed),
                    };
                }
                changed = self.state_rx.changed() => {
                    if changed.is_err() {
                        return Err(LinkError::Closed);
                    }
                }
            }
        }
    }

    fn subscribe_state(&self) -> watch::Receiver<LinkState> {
        self.state_rx.clone()
    }

    fn stats(&self) -> LinkStats {
        *lock(&self.stats)
    }

    async fn shutdown(&self) {
        // Nothing to release: the mpsc queues are dropped with the link and
        // the state channel is shared with [`MockControls`].
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(len: usize) -> Bytes {
        Bytes::from(vec![0x45u8; len])
    }

    #[tokio::test]
    async fn pair_starts_connected_and_delivers_packets_both_ways() {
        let (link_a, link_b, controls_a, controls_b) = MockLink::pair(1160);
        assert_eq!(
            *link_a.subscribe_state().borrow(),
            LinkState::Connected { generation: 1 }
        );

        let mut link_b = link_b;
        controls_a.push(packet(40));
        assert_eq!(link_b.recv().await.unwrap().len(), 40);

        let mut link_a = link_a;
        controls_b.push(packet(60));
        assert_eq!(link_a.recv().await.unwrap().len(), 60);
    }

    #[tokio::test]
    async fn try_send_reaches_the_peer_recv() {
        let (link_a, mut link_b, _controls_a, _controls_b) = MockLink::pair(1160);
        link_a.try_send(packet(30)).expect("send succeeds");
        assert_eq!(link_b.recv().await.unwrap().len(), 30);
        assert_eq!(link_a.stats().sent_packets, 1);
        assert_eq!(link_a.stats().sent_bytes, 30);
    }

    #[tokio::test]
    async fn too_large_and_disconnected_sends_fail_without_side_effects() {
        let (link_a, _link_b, controls_a, _controls_b) = MockLink::pair(100);
        assert_eq!(link_a.try_send(packet(101)), Err(SendError::TooLarge));

        controls_a.set_max_packet_size(200);
        controls_a.disconnect();
        assert_eq!(link_a.try_send(packet(50)), Err(SendError::Closed));
        assert_eq!(link_a.stats().sent_packets, 0);
    }

    #[tokio::test]
    async fn controls_drive_state_and_generation() {
        let (link_a, _link_b, controls_a, _controls_b) = MockLink::pair(1160);
        let mut states = link_a.subscribe_state();

        controls_a.disconnect();
        states.changed().await.unwrap();
        assert_eq!(
            *states.borrow_and_update(),
            LinkState::Reconnecting { generation: 1 }
        );

        controls_a.reconnect();
        states.changed().await.unwrap();
        assert_eq!(
            *states.borrow_and_update(),
            LinkState::Connected { generation: 2 }
        );
        assert_eq!(link_a.stats().generation, 2);
        assert_eq!(link_a.stats().sent_packets, 0);

        controls_a.close();
        states.changed().await.unwrap();
        assert_eq!(*states.borrow_and_update(), LinkState::Closed);
    }

    #[tokio::test]
    async fn recv_returns_closed_after_close() {
        let (mut link_a, _link_b, controls_a, _controls_b) = MockLink::pair(1160);
        controls_a.close();
        assert_eq!(link_a.recv().await, Err(LinkError::Closed));
    }

    #[tokio::test]
    async fn recv_updates_received_counters() {
        let (mut link_a, _link_b, _controls_a, controls_b) = MockLink::pair(1160);
        controls_b.push(packet(24));
        assert_eq!(link_a.recv().await.unwrap().len(), 24);
        let stats = link_a.stats();
        assert_eq!(stats.received_packets, 1);
        assert_eq!(stats.received_bytes, 24);
    }
}
