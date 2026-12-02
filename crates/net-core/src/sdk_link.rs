//! Production [`PacketLink`] backed by the SDK's managed authenticated QUIC.
//!
//! SPEC §6.3 / §5.5: one `QuicDatagramLink` per peer owns a managed link that
//! keeps re-authenticating after a path failure, and exposes a single QUIC
//! DATAGRAM channel whose payload is one complete IPv4 packet. SDK/QUIC types
//! stay private; callers only see [`PacketLink`].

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
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::error::{NetError, TransportError};
use crate::link::{effective_mtu, LinkError, LinkState, LinkStats, PacketLink, SendError};
use crate::util::lock;

/// How long [`QuicDatagramLink::new`] waits for the first authenticated link
/// generation before reporting a closed transport.
const FIRST_CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// Managed link worker; taken out by `shutdown` so it can be awaited.
    link: Mutex<Option<ManagedAuthenticatedLink>>,
    /// SDK state/generation/current connection source (read without holding a
    /// lock across `.await`).
    status: watch::Receiver<ManagedLinkStatus>,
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

        Ok(Self {
            link: Mutex::new(Some(manager)),
            status,
            _state_tx: state_tx,
            state_rx,
            monitor: Mutex::new(Some(monitor)),
            stats: Mutex::new(LinkStats::default()),
        })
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
