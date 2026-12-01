//! Narrow TUN seams used by the data plane (SPEC §6.3.1).
//!
//! These traits keep the read/write pumps testable without a Linux TUN; the
//! production implementation (002) and `MockIo` (003) live elsewhere.

use async_trait::async_trait;
use bytes::Bytes;

/// Single-consumer source of complete IP packets (the TUN read side).
#[async_trait]
pub trait PacketSource: Send {
    /// Read one complete IP packet.
    async fn read_packet(&mut self) -> std::io::Result<Bytes>;
}

/// Shared sink for complete IP packets (the TUN write side).
#[async_trait]
pub trait PacketSink: Send + Sync {
    /// Write one complete IP packet.
    async fn write_packet(&self, packet: &[u8]) -> std::io::Result<()>;
}
