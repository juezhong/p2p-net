//! In-memory `PacketSource`/`PacketSink` used by data-plane tests (003).
//!
//! Available only under `cfg(test)` or the `test-util` feature. Clones share
//! one inner state, so the same handle can be boxed as a source and wrapped in
//! an `Arc` as a sink while tests keep a handle for injection and inspection.

use std::io;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::{mpsc, Mutex as AsyncMutex};

use crate::io::{PacketSink, PacketSource};

/// Shared handle for a mock TUN device.
#[derive(Debug, Clone)]
pub struct MockIo {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    read_tx: mpsc::UnboundedSender<Bytes>,
    read_rx: AsyncMutex<mpsc::UnboundedReceiver<Bytes>>,
    written: Mutex<Vec<Bytes>>,
}

impl MockIo {
    /// Create an empty mock device.
    pub fn new() -> Self {
        let (read_tx, read_rx) = mpsc::unbounded_channel();
        Self {
            inner: Arc::new(Inner {
                read_tx,
                read_rx: AsyncMutex::new(read_rx),
                written: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Queue a packet for the next `read_packet` call.
    pub fn inject(&self, packet: Bytes) {
        let _ = self.inner.read_tx.send(packet);
    }

    /// Snapshot every packet written to the sink so far.
    pub fn written(&self) -> Vec<Bytes> {
        lock(&self.inner.written).clone()
    }

    /// Number of packets written to the sink so far.
    pub fn written_len(&self) -> usize {
        lock(&self.inner.written).len()
    }
}

impl Default for MockIo {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PacketSource for MockIo {
    async fn read_packet(&mut self) -> io::Result<Bytes> {
        let mut receiver = self.inner.read_rx.lock().await;
        receiver
            .recv()
            .await
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "mock packet source closed"))
    }
}

#[async_trait]
impl PacketSink for MockIo {
    async fn write_packet(&self, packet: &[u8]) -> io::Result<()> {
        lock(&self.inner.written).push(Bytes::copy_from_slice(packet));
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn injected_packets_are_read_in_order() {
        let io = MockIo::new();
        io.inject(Bytes::from_static(b"first"));
        io.inject(Bytes::from_static(b"second"));

        let mut source = io.clone();
        assert_eq!(
            source.read_packet().await.unwrap(),
            Bytes::from_static(b"first")
        );
        assert_eq!(
            source.read_packet().await.unwrap(),
            Bytes::from_static(b"second")
        );
    }

    #[tokio::test]
    async fn written_packets_are_collected() {
        let io = MockIo::new();
        io.write_packet(b"abc").await.unwrap();
        io.write_packet(b"de").await.unwrap();
        assert_eq!(
            io.written(),
            vec![Bytes::from_static(b"abc"), Bytes::from_static(b"de")]
        );
        assert_eq!(io.written_len(), 2);
    }
}
