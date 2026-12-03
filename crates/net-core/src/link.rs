//! Abstract data channel between `net-core` and a peer (SPEC §6.3).
//!
//! Only type definitions live here in M0; `MockLink` (003) and
//! `QuicDatagramLink` (005) provide implementations.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::introduction::ControlTransport;

/// Lifecycle of one [`PacketLink`]. A changed `generation` means the
/// underlying connection was rebuilt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LinkState {
    /// Link is being established.
    Connecting,
    /// Link is usable for DATAGRAMs.
    Connected {
        /// Monotonic connection generation.
        generation: u64,
    },
    /// Link lost its path and is retrying.
    Reconnecting {
        /// Generation of the last connected link.
        generation: u64,
    },
    /// The link failed authentication or was stopped and will not retry.
    ///
    /// This is terminal for the peer: the engine maps it to
    /// [`crate::domain::SessionState::Failed`] (SPEC §6.4, §9.4).
    Failed {
        /// Generation of the last connected link.
        generation: u64,
    },
    /// The bootstrap QUIC was lost without a graceful close and no new
    /// authenticated generation appeared within the terminal window.
    ///
    /// This is terminal for the peer like [`Self::Failed`], but it is kept
    /// distinct so the engine can report the specific
    /// [`crate::error::TransportError::ReconnectExhausted`] and the CLI can
    /// explain that the peer may be unreachable or restarted and needs a
    /// manual re-pair (ticket 050, SPEC §9.4). It never means the peer left.
    ReconnectExhausted {
        /// Generation of the last connected link.
        generation: u64,
    },
    /// The remote deliberately closed the authenticated link with the SDK's
    /// graceful-leave close code (application close code 0).
    ///
    /// This is not a path failure: the peer ended the session on purpose, so
    /// the engine closes the session instead of entering [`Self::Reconnecting`]
    /// (ticket 045, SPEC §9.4). `generation` is the last connected generation.
    ///
    /// The code-0 fallback cannot tell a deliberate leave from an implicit
    /// close on drop, and cannot tell shutdown from disconnect; the engine
    /// records the generic `GoingAwayReason::RemoteClosed` for it.
    RemoteLeft {
        /// Generation of the last connected link.
        generation: u64,
    },
    /// Link is closed and will not produce more packets.
    Closed,
}

/// Non-blocking send failure. The caller counts these and applies drop policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendError {
    /// The send queue is full.
    #[error("send queue is full")]
    Full,
    /// The packet exceeds [`PacketLink::max_packet_size`].
    #[error("packet exceeds link maximum size")]
    TooLarge,
    /// The link is closed.
    #[error("link is closed")]
    Closed,
    /// DATAGRAM is not supported by this link.
    #[error("datagrams are unsupported")]
    Unsupported,
}

/// Receive failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkError {
    /// The link is closed and will not produce more packets.
    #[error("link is closed")]
    Closed,
    /// The underlying transport failed.
    #[error("transport error: {0}")]
    Transport(String),
}

/// Counters for one peer link. Reset when `generation` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LinkStats {
    /// Link generation these counters belong to.
    pub generation: u64,
    /// Packets successfully handed to the link.
    pub sent_packets: u64,
    /// Bytes successfully handed to the link.
    pub sent_bytes: u64,
    /// Packets received from the link.
    pub received_packets: u64,
    /// Bytes received from the link.
    pub received_bytes: u64,
    /// Packets dropped because the per-peer queue was full.
    pub drop_queue_full: u64,
    /// Packets dropped because they exceeded the effective MTU.
    pub drop_too_large: u64,
    /// Packets dropped because they were malformed (<20 bytes or bad IPv4).
    #[serde(default)]
    pub drop_invalid: u64,
    /// Packets dropped after the 50 ms reconnecting buffer expired.
    pub drop_reconnecting: u64,
    /// Effective MTU for this link, in bytes.
    pub effective_mtu: u16,
    /// Round-trip time of the current connection, in milliseconds.
    #[serde(default)]
    pub rtt_ms: Option<u32>,
}

/// Effective MTU is the smaller of the configured TUN MTU and the link's
/// current maximum packet size (SPEC §5.4).
///
/// Link implementations without a configured MTU pass [`u16::MAX`] as
/// `config_mtu` to derive the link-side value.
pub fn effective_mtu(config_mtu: u16, link_max: usize) -> u16 {
    u16::try_from(link_max).unwrap_or(u16::MAX).min(config_mtu)
}

/// A full-duplex channel that carries complete IPv4 packets for one peer.
#[async_trait]
pub trait PacketLink: Send + Sync {
    /// Largest IP packet this link can currently send, in bytes.
    fn max_packet_size(&self) -> usize;

    /// Non-blocking send of one complete IP packet.
    fn try_send(&self, packet: Bytes) -> Result<(), SendError>;

    /// Receive one complete IP packet; returns `Err` once the link is closed.
    async fn recv(&mut self) -> Result<Bytes, LinkError>;

    /// Observe link state and generation changes.
    fn subscribe_state(&self) -> watch::Receiver<LinkState>;

    /// Snapshot current counters.
    fn stats(&self) -> LinkStats;

    /// Whether this link also exposes an authenticated control stream.
    ///
    /// The control channel is separate from the DATAGRAM data plane
    /// (SPEC §9.6.1). Implementations without one keep the default.
    fn control(&self) -> Option<Arc<dyn ControlTransport>> {
        None
    }

    /// Close the link and release resources.
    async fn shutdown(&self);
}

/// `ReconnectExhausted` uses the same snake_case tag shape as the other
/// states, so status consumers can decode it without special cases.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_exhausted_state_is_snake_case() {
        let value = serde_json::to_value(LinkState::ReconnectExhausted { generation: 4 })
            .expect("serialize state");
        assert_eq!(
            value,
            serde_json::json!({"state": "reconnect_exhausted", "generation": 4})
        );
    }
}
