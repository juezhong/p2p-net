//! Sequenced event channel shared by the actor and the data plane
//! (SPEC §18.4.3).
//!
//! The raw [`Event`] broadcast stays byte-for-byte compatible with the Linux
//! CLI. When an [`EventEmitter`] is built with a sequenced channel, every event
//! it sends is also assigned a monotonically increasing [`Seq`] and published on
//! a second broadcast channel. Events that only exist as command outcomes (for
//! example a one-time credential or the `Connected` transition) can be pushed
//! to the sequenced channel without appearing on the CLI's raw channel.
//!
//! There is exactly one counter per engine: the mutex-guarded sequence is the
//! serialization point, so `(status, event_seq)` snapshots taken under the same
//! lock can never disagree.

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::{broadcast, watch};

use crate::domain::Event;
use crate::error::NetError;

/// A sequence number assigned to one event.
///
/// `Seq(0)` is reserved as the "no event yet" baseline; the first event is
/// `Seq(1)`. The value never wraps: overflowing the `u64` space is fatal.
///
/// On the wire the value is a decimal string (SPEC §18.4.3), because JavaScript
/// needs `BigInt` and Kotlin needs `Long`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Seq(u64);

impl Seq {
    /// The empty baseline used before any event has been emitted.
    pub const ZERO: Seq = Seq(0);

    /// Build a sequence number. `0` means "no event yet".
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The wrapped `u64`.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The next sequence number, or `None` when the `u64` space is exhausted.
    pub const fn checked_next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(next) => Some(Self(next)),
            None => None,
        }
    }
}

impl fmt::Display for Seq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for Seq {
    type Err = std::num::ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse::<u64>().map(Self)
    }
}

impl Serialize for Seq {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for Seq {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse::<u64>()
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

/// One event paired with the sequence number assigned at its serialization
/// point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SequencedEvent {
    /// Sequence number; strictly greater than any previously observed event.
    pub seq: Seq,
    /// The same [`Event`] the CLI receives on the raw channel.
    pub event: Event,
}

/// Cloneable event emitter: raw CLI broadcast plus optional sequenced channel.
#[derive(Clone)]
pub(crate) struct EventEmitter {
    inner: Arc<Inner>,
}

struct Inner {
    raw: broadcast::Sender<Event>,
    sequenced: Option<broadcast::Sender<SequencedEvent>>,
    /// Next sequence number to assign; `None` means the space is exhausted.
    next: Mutex<Option<u64>>,
    fatal: watch::Sender<bool>,
    exhausted: AtomicBool,
}

impl EventEmitter {
    /// Raw-only emitter used by the Linux CLI and existing tests.
    pub(crate) fn raw(raw: broadcast::Sender<Event>) -> Self {
        let (fatal, _) = watch::channel(false);
        Self {
            inner: Arc::new(Inner {
                raw,
                sequenced: None,
                next: Mutex::new(Some(1)),
                fatal,
                exhausted: AtomicBool::new(false),
            }),
        }
    }

    /// Emitter with both the raw channel and a sequenced broadcast.
    pub(crate) fn sequenced(
        raw: broadcast::Sender<Event>,
        capacity: usize,
    ) -> (Self, broadcast::Receiver<SequencedEvent>) {
        let (sequenced, receiver) = broadcast::channel(capacity);
        let (fatal, _) = watch::channel(false);
        let emitter = Self {
            inner: Arc::new(Inner {
                raw,
                sequenced: Some(sequenced),
                next: Mutex::new(Some(1)),
                fatal,
                exhausted: AtomicBool::new(false),
            }),
        };
        (emitter, receiver)
    }

    /// Subscribe to the raw event channel (used by the CLI).
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.raw.subscribe()
    }

    /// Subscribe to the sequenced channel.
    ///
    /// Returns `None` for a raw-only emitter.
    pub(crate) fn subscribe_sequenced(&self) -> Option<broadcast::Receiver<SequencedEvent>> {
        self.inner
            .sequenced
            .as_ref()
            .map(broadcast::Sender::subscribe)
    }

    /// Notified when the sequence space is exhausted.
    pub(crate) fn fatal_receiver(&self) -> watch::Receiver<bool> {
        self.inner.fatal.subscribe()
    }

    /// The highest sequence number assigned so far (`0` before the first event).
    pub(crate) fn last_seq(&self) -> Seq {
        Seq::new(last_seq(&lock(&self.inner.next)))
    }

    /// Take the serialization lock so a status snapshot can be paired with the
    /// exact `event_seq` it reflects.
    ///
    /// While the guard is held no emitter can assign a new sequence number, so
    /// an event observed with `seq > snapshot.event_seq` is guaranteed to have
    /// taken effect after the status that was computed under this guard.
    pub(crate) fn snapshot_guard(&self) -> SeqGuard<'_> {
        SeqGuard {
            state: lock(&self.inner.next),
        }
    }

    /// Send one event to the raw channel and, when configured, the sequenced
    /// channel. Returns whether the event was assigned a sequence number.
    pub(crate) fn send(&self, event: Event) -> bool {
        let Some(sequenced) = &self.inner.sequenced else {
            let _ = self.inner.raw.send(event);
            return false;
        };
        let Some(seq) = self.assign_seq() else {
            self.exhausted();
            return false;
        };
        let _ = self.inner.raw.send(event.clone());
        let _ = sequenced.send(SequencedEvent { seq, event });
        true
    }

    /// Send an event only to the sequenced channel.
    ///
    /// Used for events that exist solely as command outcomes (one-time
    /// credentials, reservation updates, state transitions the CLI prints from
    /// its control response). The raw CLI channel must not gain these events.
    pub(crate) fn send_sequenced_only(&self, event: Event) -> bool {
        let Some(sequenced) = &self.inner.sequenced else {
            return false;
        };
        let Some(seq) = self.assign_seq() else {
            self.exhausted();
            return false;
        };
        let _ = sequenced.send(SequencedEvent { seq, event });
        true
    }

    fn assign_seq(&self) -> Option<Seq> {
        let mut next = lock(&self.inner.next);
        let current = (*next)?;
        *next = current.checked_add(1);
        Some(Seq::new(current))
    }

    fn exhausted(&self) {
        if self.inner.exhausted.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.inner.raw.send(Event::Error(NetError::Internal(
            "event sequence exhausted".to_string(),
        )));
        let _ = self.inner.fatal.send(true);
    }

    #[cfg(test)]
    pub(crate) fn set_next_seq_for_test(&self, next: Option<u64>) {
        *lock(&self.inner.next) = next;
    }

    #[cfg(test)]
    pub(crate) fn is_exhausted_for_test(&self) -> bool {
        self.inner.exhausted.load(Ordering::SeqCst)
    }

    /// Force the exhaustion path without allocating `u64::MAX` events.
    #[cfg(test)]
    pub(crate) fn exhaust_for_test(&self) {
        *lock(&self.inner.next) = None;
        self.exhausted();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn last_seq(state: &Option<u64>) -> u64 {
    match *state {
        // `next` is the number the next event will receive.
        Some(next) => next.saturating_sub(1),
        // The last event was assigned `u64::MAX`.
        None => u64::MAX,
    }
}

/// Guard proving the sequence is frozen while a status snapshot is computed.
pub(crate) struct SeqGuard<'a> {
    state: MutexGuard<'a, Option<u64>>,
}

impl SeqGuard<'_> {
    /// The highest sequence assigned at the instant the guard was taken.
    pub(crate) fn last_seq(&self) -> Seq {
        Seq::new(last_seq(&self.state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event() -> Event {
        Event::EngineState(crate::domain::EngineState::Running)
    }

    #[test]
    fn seq_starts_at_one_and_zero_is_the_baseline() {
        let (raw, _raw_rx) = broadcast::channel(8);
        let (emitter, mut rx) = EventEmitter::sequenced(raw, 8);
        assert_eq!(emitter.last_seq(), Seq::ZERO);

        emitter.send(event());
        assert_eq!(rx.try_recv().expect("one event").seq, Seq::new(1));
        assert_eq!(emitter.last_seq(), Seq::new(1));

        emitter.send(event());
        assert_eq!(rx.try_recv().expect("second event").seq, Seq::new(2));
        assert_eq!(emitter.last_seq(), Seq::new(2));
    }

    #[test]
    fn seq_is_serialized_as_a_decimal_string() {
        assert_eq!(
            serde_json::to_value(Seq::new(12)).unwrap(),
            serde_json::json!("12")
        );
        let decoded: Seq = serde_json::from_value(serde_json::json!("12")).unwrap();
        assert_eq!(decoded, Seq::new(12));
    }

    #[test]
    fn sequenced_event_encodes_seq_as_a_string() {
        let event = SequencedEvent {
            seq: Seq::new(42),
            event: event(),
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["seq"], serde_json::json!("42"));
    }

    #[test]
    fn checked_add_at_the_boundary_is_fatal_and_does_not_wrap() {
        let (raw, mut raw_rx) = broadcast::channel(8);
        let (emitter, mut rx) = EventEmitter::sequenced(raw, 8);
        let mut fatal = emitter.fatal_receiver();
        emitter.set_next_seq_for_test(Some(u64::MAX));

        assert!(emitter.send(event()));
        let last = rx.try_recv().expect("max sequence is delivered");
        assert_eq!(last.seq, Seq::new(u64::MAX));
        assert_eq!(emitter.last_seq(), Seq::new(u64::MAX));
        let _ = raw_rx.try_recv().expect("first raw event");

        // The next assignment cannot add one: no wrapped sequence is emitted.
        assert!(!emitter.send(event()));
        assert!(emitter.is_exhausted_for_test());
        assert!(
            rx.try_recv().is_err(),
            "exhaustion emits no sequenced event"
        );
        assert!(fatal.has_changed().expect("fatal watch stays open"));
        assert!(*fatal.borrow_and_update());
        // The raw channel still reports the fatal internal error.
        let raw_event = raw_rx.try_recv().expect("fatal raw event");
        assert!(
            matches!(raw_event, Event::Error(NetError::Internal(message)) if message == "event sequence exhausted")
        );
    }

    #[test]
    fn raw_only_emitter_never_assigns_a_sequence() {
        let (raw, mut raw_rx) = broadcast::channel(8);
        let emitter = EventEmitter::raw(raw);
        assert!(!emitter.send(event()));
        assert!(emitter.subscribe_sequenced().is_none());
        assert_eq!(raw_rx.try_recv().expect("raw event"), event());
        assert_eq!(emitter.last_seq(), Seq::ZERO);
    }

    #[test]
    fn sequenced_only_events_do_not_reach_the_raw_channel() {
        let (raw, mut raw_rx) = broadcast::channel(8);
        let (emitter, mut rx) = EventEmitter::sequenced(raw, 8);
        assert!(emitter.send_sequenced_only(event()));
        assert_eq!(rx.try_recv().expect("sequenced event").seq, Seq::new(1));
        assert!(raw_rx.try_recv().is_err(), "raw channel stays untouched");
    }

    #[test]
    fn snapshot_guard_blocks_new_sequence_numbers() {
        let (raw, _raw_rx) = broadcast::channel(8);
        let (emitter, mut rx) = EventEmitter::sequenced(raw, 8);
        emitter.send(event());

        let guard = emitter.snapshot_guard();
        let baseline = guard.last_seq();
        assert_eq!(baseline, Seq::new(1));

        // A concurrent send must block until the snapshot guard is released.
        let shared = emitter.clone();
        let handle = std::thread::spawn(move || shared.send(event()));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!handle.is_finished(), "send blocks on the snapshot guard");

        drop(guard);
        handle.join().expect("send thread");
        assert_eq!(emitter.last_seq(), Seq::new(2));

        assert_eq!(rx.try_recv().unwrap().seq, Seq::new(1));
        assert_eq!(rx.try_recv().unwrap().seq, Seq::new(2));
    }
}
