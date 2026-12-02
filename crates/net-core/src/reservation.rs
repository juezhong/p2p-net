//! Persistent address reservations (ticket 033, SPEC §8.1/§9.7/§11).
//!
//! A reservation is the config-stage half-state between "an address was handed
//! out in a short `p2pjoin1:` credential" and "the joiner is a persisted peer":
//!
//! - [`ReservationState::Offered`] — half-reserved; the owner generated a
//!   credential and broadcast it, the joiner may not have accepted yet.
//! - [`ReservationState::Acknowledged`] — half-confirmed; the joiner returned a
//!   `p2pack1:` receipt, but it has not connected yet.
//! - [`ReservationState::Released`] — terminal tombstone written by an explicit
//!   `reserve cancel` (owner) or deletion. Old broadcasts cannot resurrect it.
//!
//! "Committed" is represented by the persisted peer/roster, not by a fourth
//! reservation state. There is deliberately **no** `expires_at`, lease or
//! timeout: only an explicit cancel/forget or deleting the file releases an
//! address.
//!
//! Every node (owner and member) keeps its own `reservations.toml` next to
//! `config.toml` (0600, parent 0700, atomic replace through
//! [`crate::config_store::write_secret_file`]). The file holds no credential,
//! receipt, SDK INVITE, certificate, candidate or expiry.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::config::VirtualIp;
use crate::config_store::{write_secret_file, Owner};

/// File name kept next to the configuration file.
pub const RESERVATION_FILE_NAME: &str = "reservations.toml";
/// Length of a reservation nonce (matches `credential::NONCE_LEN`).
pub const NONCE_LEN: usize = 8;
/// Default control-message hop limit. `ttl` is a hop count, never a time.
pub const DEFAULT_TTL: u8 = 1;
/// Highest accepted hop limit, to bound forwarding.
pub const MAX_TTL: u8 = 8;
/// First joinable last octet (`.1` belongs to the first inviter).
const FIRST_JOINABLE_OCTET: u8 = 2;
/// Last joinable last octet.
const LAST_JOINABLE_OCTET: u8 = 254;
const VIRTUAL_PREFIX: [u8; 3] = [10, 77, 0];

/// Identity of one reservation: `(inviter, assigned, nonce)`.
///
/// The epoch is deliberately not part of the key: a newer epoch updates the
/// same reservation; it does not create a second one.
pub type ReservationKey = (VirtualIp, VirtualIp, [u8; NONCE_LEN]);

/// Lifecycle of a reservation. The order is monotonic:
/// `Offered < Acknowledged < Released`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationState {
    /// Half-reserved: credential generated and broadcast, receipt not received.
    Offered,
    /// Half-confirmed: the joiner returned a receipt, not connected yet.
    Acknowledged,
    /// Terminal tombstone: explicit cancel/delete; never resurrected by an old
    /// broadcast.
    Released,
}

impl ReservationState {
    /// Monotonic rank used to reject a state regression at the same epoch.
    pub fn rank(self) -> u8 {
        match self {
            ReservationState::Offered => 0,
            ReservationState::Acknowledged => 1,
            ReservationState::Released => 2,
        }
    }

    /// Whether the address is still occupied by this reservation.
    pub fn is_active(self) -> bool {
        !matches!(self, ReservationState::Released)
    }

    /// Stable lowercase name used by the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            ReservationState::Offered => "offered",
            ReservationState::Acknowledged => "acknowledged",
            ReservationState::Released => "released",
        }
    }
}

/// One persisted reservation.
///
/// `owner` is `true` only in the node that generated the credential; every
/// member stores the same entry with `owner = false`. Only the owner advances
/// its state; members merge and persist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    /// Original inviter (the owner of this reservation).
    pub inviter: VirtualIp,
    /// Address handed to the joiner.
    pub assigned: VirtualIp,
    /// 8-byte nonce shared with the short credential/receipt.
    #[serde(with = "nonce_base64")]
    pub nonce: [u8; NONCE_LEN],
    /// Current lifecycle state.
    pub state: ReservationState,
    /// Whether this node created the reservation.
    pub owner: bool,
    /// Owner-monotonic epoch; used to ignore stale broadcasts.
    pub epoch: u64,
    /// Unix seconds of the last state change (audit only, never a deadline).
    pub updated_at: u64,
}

impl Reservation {
    /// Build an entry.
    pub fn new(
        inviter: VirtualIp,
        assigned: VirtualIp,
        nonce: [u8; NONCE_LEN],
        state: ReservationState,
        owner: bool,
        epoch: u64,
        updated_at: u64,
    ) -> Self {
        Self {
            inviter,
            assigned,
            nonce,
            state,
            owner,
            epoch,
            updated_at,
        }
    }

    /// Key used for deduplication and merging.
    pub fn key(&self) -> ReservationKey {
        (self.inviter, self.assigned, self.nonce)
    }

    /// Whether this entry still occupies its address.
    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// Validate the address fields and roster-independent invariants.
    pub fn validate(&self) -> Result<(), ReservationError> {
        check_host_address(self.inviter)?;
        check_assigned_address(self.assigned)?;
        if self.assigned == self.inviter {
            return Err(ReservationError::Corrupt(
                "reservation assigns the inviter's own address".to_string(),
            ));
        }
        Ok(())
    }

    /// Deterministic conflict order: lower `(inviter, nonce, epoch)` wins.
    ///
    /// Two reservations with the same assigned address but different keys are
    /// resolved by this tuple on every node, so no node silently keeps the
    /// loser.
    pub fn conflict_order(&self) -> (u32, [u8; NONCE_LEN], u64) {
        (u32::from(self.inviter.get()), self.nonce, self.epoch)
    }

    /// Whether `self` wins a deterministic conflict against `other`.
    pub fn wins_conflict(&self, other: &Reservation) -> bool {
        self.conflict_order() < other.conflict_order()
    }
}

/// Result of merging one reservation into a book.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MergeOutcome {
    /// Whether the book changed.
    pub changed: bool,
    /// The deterministic winner when two keys claimed one address, if any.
    pub conflict: Option<ReservationConflict>,
}

/// A same-address conflict resolved by the deterministic tie-break.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservationConflict {
    /// Address both reservations claimed.
    pub assigned: VirtualIp,
    /// The reservation kept active.
    pub winner: Reservation,
    /// Entries turned into `Released` tombstones by the tie-break.
    pub losers: Vec<Reservation>,
}

impl ReservationConflict {
    /// Whether one of the losers was a local owner reservation, so the conflict
    /// must be broadcast and the joiner told to reconfigure.
    pub fn local_lost(&self) -> bool {
        self.losers.iter().any(|loser| loser.owner)
    }
}

/// The on-disk TOML shape: `[[reservation]]` entries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ReservationFile {
    #[serde(default)]
    reservation: Vec<Reservation>,
}

/// In-memory reservation book: local owner entries plus remote entries.
///
/// A full snapshot merge only *adds or updates* entries; absence from a
/// snapshot never deletes a remote reservation. Explicit deletion is
/// [`ReservationBook::forget_remote`], and a committed peer removes its address
/// through [`ReservationBook::retain_unpersisted`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReservationBook {
    entries: Vec<Reservation>,
}

impl ReservationBook {
    /// Empty book.
    pub fn new() -> Self {
        Self::default()
    }

    /// Load `<config-dir>/reservations.toml`.
    ///
    /// A missing file is an empty book. Any read, parse or validation failure
    /// is an error: callers must fail closed and block allocation instead of
    /// pretending there are no reservations.
    pub fn load(path: &Path) -> Result<Self, ReservationError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => {
                return Err(ReservationError::Io(format!(
                    "read {}: {error}",
                    path.display()
                )))
            }
        };
        let file: ReservationFile = toml::from_str(&text).map_err(|error| {
            ReservationError::Corrupt(format!("parse {}: {error}", path.display()))
        })?;
        for entry in &file.reservation {
            entry.validate()?;
        }
        Ok(Self {
            entries: file.reservation,
        })
    }

    /// Atomically replace the file (0600, parent 0700, `owner` restored).
    pub fn save(&self, path: &Path, owner: Option<Owner>) -> Result<(), ReservationError> {
        let file = ReservationFile {
            reservation: self.entries.clone(),
        };
        let text = toml::to_string(&file).map_err(|error| {
            ReservationError::Corrupt(format!("serialize reservations: {error}"))
        })?;
        write_secret_file(path, text.as_bytes(), owner)
            .map_err(|error| ReservationError::Io(error.to_string()))?;
        // Read back so a serializer/IO fault cannot silently replace a good
        // file with one this build cannot load.
        let reloaded = Self::load(path)?;
        if &reloaded != self {
            return Err(ReservationError::Corrupt(format!(
                "reservation write to {} did not roundtrip",
                path.display()
            )));
        }
        Ok(())
    }

    /// All entries, including `Released` tombstones.
    pub fn entries(&self) -> &[Reservation] {
        &self.entries
    }

    /// Whether the book is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Active entries only (`Offered`/`Acknowledged`).
    pub fn active(&self) -> impl Iterator<Item = &Reservation> {
        self.entries.iter().filter(|entry| entry.is_active())
    }

    /// Every address still occupied, sorted and de-duplicated.
    pub fn active_assigned(&self) -> Vec<VirtualIp> {
        let mut addresses: Vec<VirtualIp> = self.active().map(|entry| entry.assigned).collect();
        addresses.sort();
        addresses.dedup();
        addresses
    }

    /// Find an entry by its full key.
    pub fn find(&self, key: &ReservationKey) -> Option<&Reservation> {
        self.entries.iter().find(|entry| &entry.key() == key)
    }

    /// Find the active local reservation for `assigned`.
    pub fn find_local(&self, assigned: VirtualIp) -> Option<&Reservation> {
        self.entries
            .iter()
            .find(|entry| entry.owner && entry.assigned == assigned && entry.is_active())
    }

    /// Find a local entry (any state) for `assigned`.
    pub fn find_local_any(&self, assigned: VirtualIp) -> Option<&Reservation> {
        self.entries
            .iter()
            .find(|entry| entry.owner && entry.assigned == assigned)
    }

    /// Find a remote entry for `(inviter, assigned)`.
    pub fn find_remote(&self, inviter: VirtualIp, assigned: VirtualIp) -> Option<&Reservation> {
        self.entries
            .iter()
            .find(|entry| !entry.owner && entry.inviter == inviter && entry.assigned == assigned)
    }

    /// Next owner epoch: max known owner epoch for `inviter` plus one.
    pub fn next_epoch(&self, inviter: VirtualIp) -> u64 {
        self.entries
            .iter()
            .filter(|entry| entry.owner && entry.inviter == inviter)
            .map(|entry| entry.epoch)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// Insert or advance one reservation with monotonic, tombstone-preserving
    /// merge rules, returning whether anything changed.
    ///
    /// Same key:
    /// - an existing `Released` tombstone ignores every later message;
    /// - a stale epoch is ignored;
    /// - at the same epoch a higher state wins;
    /// - `owner` is preserved (local ownership cannot be granted by the wire).
    ///
    /// Different key but the same assigned address: the deterministic
    /// `(inviter, nonce, epoch)` tie-break marks the loser `Released`.
    pub fn merge(&mut self, incoming: Reservation) -> MergeOutcome {
        let key = incoming.key();
        let existing = self.entries.iter().position(|entry| entry.key() == key);
        let mut merged = incoming;

        if let Some(index) = existing {
            let current = self.entries[index].clone();
            if current.state == ReservationState::Released {
                return MergeOutcome::default();
            }
            let advances = merged.epoch > current.epoch
                || (merged.epoch == current.epoch && merged.state.rank() > current.state.rank());
            if !advances {
                return MergeOutcome::default();
            }
            // The wire never changes local ownership of an existing key.
            merged.owner = current.owner;
            // `offered < acknowledged < released`, never backwards.
            if merged.state.rank() < current.state.rank() && merged.epoch == current.epoch {
                return MergeOutcome::default();
            }
            self.entries[index] = merged.clone();
        } else {
            self.entries.push(merged.clone());
        }

        // Resolve same-address conflicts across different keys. Only active
        // entries participate; an incoming `Released` tombstone just lands.
        let conflict = if merged.is_active() {
            self.resolve_conflict(merged.assigned)
        } else {
            None
        };
        MergeOutcome {
            changed: true,
            conflict,
        }
    }

    /// Apply the deterministic tie-break for one assigned address and return
    /// the losers that were turned into tombstones.
    fn resolve_conflict(&mut self, assigned: VirtualIp) -> Option<ReservationConflict> {
        let indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.assigned == assigned && entry.is_active())
            .map(|(index, _)| index)
            .collect();
        if indices.len() < 2 {
            return None;
        }
        let winner_index = *indices
            .iter()
            .min_by_key(|index| self.entries[**index].conflict_order())
            .expect("at least two candidates");
        let winner = self.entries[winner_index].clone();
        let mut losers = Vec::new();
        for index in indices {
            if index == winner_index {
                continue;
            }
            losers.push(self.entries[index].clone());
            self.entries[index].state = ReservationState::Released;
        }
        Some(ReservationConflict {
            assigned,
            winner,
            losers,
        })
    }

    /// Remove one exact entry (used by explicit local deletion).
    pub fn remove(&mut self, key: &ReservationKey) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| &entry.key() != key);
        self.entries.len() != before
    }

    /// Remove a remote reservation for `(inviter, assigned)`.
    ///
    /// Local (`owner = true`) entries are never removed here: a member must not
    /// silently forget the owner's reservation. Returns how many entries were
    /// removed (normally one, ignoring Released tombstones).
    pub fn forget_remote(&mut self, inviter: VirtualIp, assigned: VirtualIp) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| {
            !(!entry.owner && entry.inviter == inviter && entry.assigned == assigned)
        });
        before - self.entries.len()
    }

    /// Drop entries whose address is now a persisted peer (committed).
    ///
    /// `Committed` is the roster/peer table, not a reservation state: once the
    /// address is persisted, keeping a pending reservation would only make
    /// `status` confusing and could block a new reservation of the same slot.
    pub fn retain_unpersisted(&mut self, persisted: &HashSet<VirtualIp>) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|entry| !persisted.contains(&entry.assigned));
        self.entries.len() != before
    }

    /// Drop one exact key (bookkeeping after an explicit state change).
    pub fn replace(&mut self, entry: Reservation) {
        if let Some(position) = self
            .entries
            .iter()
            .position(|candidate| candidate.key() == entry.key())
        {
            self.entries[position] = entry;
        } else {
            self.entries.push(entry);
        }
    }
}

/// Reservation-file error. Both variants are fatal for allocation until the
/// operator repairs or removes the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReservationError {
    /// The file could not be read or written.
    #[error("reservation file I/O failed: {0}")]
    Io(String),
    /// The file exists but does not parse or validate.
    #[error("reservation file is corrupt: {0}")]
    Corrupt(String),
}

/// Derive `<config-dir>/reservations.toml` from the configuration file path.
pub fn reservation_path_for(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .map(|parent| parent.join(RESERVATION_FILE_NAME))
        .unwrap_or_else(|| PathBuf::from(RESERVATION_FILE_NAME))
}

/// Validate that `ip` is a host address in the fixed `10.77.0.0/24` network.
pub fn validate_host_address(ip: VirtualIp) -> Result<(), ReservationError> {
    check_host_address(ip)
}

/// Validate the address fields of a control-message reservation.
pub fn validate_addresses(inviter: VirtualIp, assigned: VirtualIp) -> Result<(), ReservationError> {
    check_host_address(inviter)?;
    check_assigned_address(assigned)?;
    if inviter == assigned {
        return Err(ReservationError::Corrupt(
            "reservation assigns the inviter's own address".to_string(),
        ));
    }
    Ok(())
}

/// Validate an optional roster carried by a reservation broadcast.
///
/// An empty roster is allowed (it is only a hint). A non-empty roster must be
/// de-duplicated, inside the fixed `/24`, and contain the inviter and assigned
/// address, exactly like the short credential.
pub fn validate_roster(
    roster: &[VirtualIp],
    inviter: VirtualIp,
    assigned: VirtualIp,
) -> Result<(), ReservationError> {
    if roster.is_empty() {
        return Ok(());
    }
    if roster.len() > crate::config::MAX_PEERS + 1 {
        return Err(ReservationError::Corrupt(format!(
            "roster has {} entries, above the limit of {}",
            roster.len(),
            crate::config::MAX_PEERS + 1
        )));
    }
    let mut seen: Vec<VirtualIp> = Vec::with_capacity(roster.len());
    for member in roster {
        check_host_address(*member)?;
        if seen.contains(member) {
            return Err(ReservationError::Corrupt(
                "roster contains a duplicate address".to_string(),
            ));
        }
        seen.push(*member);
    }
    if !seen.contains(&inviter) {
        return Err(ReservationError::Corrupt(
            "roster does not include the inviter".to_string(),
        ));
    }
    if !seen.contains(&assigned) {
        return Err(ReservationError::Corrupt(
            "roster does not include the assigned address".to_string(),
        ));
    }
    Ok(())
}

fn check_host_address(ip: VirtualIp) -> Result<(), ReservationError> {
    let octets = ip.get().octets();
    if octets[..3] == VIRTUAL_PREFIX {
        Ok(())
    } else {
        Err(ReservationError::Corrupt(format!(
            "{ip} is outside 10.77.0.0/24"
        )))
    }
}

fn check_assigned_address(ip: VirtualIp) -> Result<(), ReservationError> {
    check_host_address(ip)?;
    let last = ip.get().octets()[3];
    if (FIRST_JOINABLE_OCTET..=LAST_JOINABLE_OCTET).contains(&last) {
        Ok(())
    } else {
        Err(ReservationError::Corrupt(format!(
            "{ip} is not a joinable address (.2-.254)"
        )))
    }
}

mod nonce_base64 {
    use super::*;
    use serde::de::Error as _;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        bytes: &[u8; NONCE_LEN],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[u8; NONCE_LEN], D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(D::Error::custom)?;
        let bytes: [u8; NONCE_LEN] = bytes
            .try_into()
            .map_err(|_| D::Error::custom("reservation nonce must be 8 bytes"))?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    fn nonce(byte: u8) -> [u8; NONCE_LEN] {
        [byte; NONCE_LEN]
    }

    fn entry(
        inviter: &str,
        assigned: &str,
        nonce_byte: u8,
        state: ReservationState,
        owner: bool,
        epoch: u64,
    ) -> Reservation {
        Reservation::new(
            ip(inviter),
            ip(assigned),
            nonce(nonce_byte),
            state,
            owner,
            epoch,
            1_760_000_000,
        )
    }

    fn unique_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-reservation-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    #[test]
    fn states_are_ordered_and_released_is_terminal() {
        assert!(ReservationState::Offered < ReservationState::Acknowledged);
        assert!(ReservationState::Acknowledged < ReservationState::Released);
        assert!(ReservationState::Offered.is_active());
        assert!(ReservationState::Acknowledged.is_active());
        assert!(!ReservationState::Released.is_active());
        assert_eq!(ReservationState::Acknowledged.as_str(), "acknowledged");
    }

    #[test]
    fn book_roundtrips_through_a_0600_file_with_an_0700_directory() {
        let dir = unique_dir("roundtrip");
        // The config directory may not exist yet: `save` creates it 0700.
        let config_dir = dir.join("p2p-net");
        let path = config_dir.join(RESERVATION_FILE_NAME);
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Offered,
            true,
            1,
        ));
        book.merge(entry(
            "10.77.0.2",
            "10.77.0.4",
            8,
            ReservationState::Acknowledged,
            false,
            4,
        ));

        book.save(&path, None).expect("save");
        assert_eq!(
            std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&config_dir)
                .expect("dir metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let reloaded = ReservationBook::load(&path).expect("load");
        assert_eq!(reloaded, book);
        assert_eq!(
            reloaded.active_assigned(),
            vec![ip("10.77.0.3"), ip("10.77.0.4")]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_file_is_an_empty_book_but_a_corrupt_file_is_an_error() {
        let dir = unique_dir("corrupt");
        let path = dir.join(RESERVATION_FILE_NAME);
        assert!(ReservationBook::load(&path)
            .expect("missing is empty")
            .is_empty());

        std::fs::write(&path, "this is not toml").expect("write corrupt");
        assert!(matches!(
            ReservationBook::load(&path),
            Err(ReservationError::Corrupt(_))
        ));

        std::fs::write(
            &path,
            r#"
[[reservation]]
inviter = "10.88.0.1"
assigned = "10.77.0.3"
nonce = "AAAAAAA"
state = "offered"
owner = true
epoch = 1
updated_at = 1
"#,
        )
        .expect("write out-of-subnet");
        assert!(
            ReservationBook::load(&path).is_err(),
            "invalid addresses fail closed"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn stale_epoch_and_lower_state_never_regress_an_entry() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Acknowledged,
            false,
            5,
        ));

        let stale = book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Offered,
            false,
            4,
        ));
        assert!(!stale.changed);
        assert_eq!(book.entries()[0].state, ReservationState::Acknowledged);

        let same_epoch_lower = book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Offered,
            false,
            5,
        ));
        assert!(!same_epoch_lower.changed);
        assert_eq!(book.entries()[0].state, ReservationState::Acknowledged);

        let newer = book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Acknowledged,
            false,
            6,
        ));
        assert!(newer.changed);
        assert_eq!(book.entries()[0].epoch, 6);
    }

    #[test]
    fn released_is_a_tombstone_that_old_broadcasts_cannot_resurrect() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Released,
            true,
            7,
        ));

        let old = book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Offered,
            false,
            1,
        ));
        assert!(!old.changed);
        assert_eq!(book.entries()[0].state, ReservationState::Released);

        let same_epoch = book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Acknowledged,
            false,
            7,
        ));
        assert!(!same_epoch.changed);
        assert!(book.active_assigned().is_empty());
    }

    #[test]
    fn a_snapshot_merges_idempotently_and_absence_never_deletes() {
        let mut book = ReservationBook::new();
        let remote = entry(
            "10.77.0.2",
            "10.77.0.5",
            9,
            ReservationState::Offered,
            false,
            2,
        );
        book.merge(remote.clone());
        assert!(!book.merge(remote.clone()).changed);

        // An owner snapshot that only contains its own entries must not drop
        // the remote entry (ticket 033: no silent deletion from a snapshot).
        let mut owner_snapshot = ReservationBook::new();
        owner_snapshot.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Acknowledged,
            true,
            3,
        ));
        for candidate in owner_snapshot.entries() {
            book.merge(candidate.clone());
        }
        assert!(book.find_remote(ip("10.77.0.2"), ip("10.77.0.5")).is_some());
    }

    #[test]
    fn simultaneous_reservations_for_one_address_use_the_deterministic_winner() {
        let mut book = ReservationBook::new();
        let a = entry(
            "10.77.0.1",
            "10.77.0.3",
            1,
            ReservationState::Offered,
            true,
            1,
        );
        let b = entry(
            "10.77.0.2",
            "10.77.0.3",
            2,
            ReservationState::Offered,
            true,
            1,
        );
        // `.2` has the higher inviter address, so `.1`'s reservation wins.
        let first = book.merge(a.clone());
        assert!(first.conflict.is_none());
        let second = book.merge(b.clone());

        let conflict = second.conflict.expect("a same-address conflict");
        assert_eq!(conflict.winner.key(), a.key());
        assert!(conflict.local_lost(), "the loser is a local owner entry");
        let winner = book.find(&a.key()).expect("winner");
        assert_eq!(winner.state, ReservationState::Offered);
        let loser = book.find(&b.key()).expect("loser tombstone");
        assert_eq!(loser.state, ReservationState::Released);
    }

    #[test]
    fn forgetting_a_remote_entry_never_touches_other_entries() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.2",
            "10.77.0.3",
            1,
            ReservationState::Offered,
            false,
            1,
        ));
        book.merge(entry(
            "10.77.0.2",
            "10.77.0.4",
            2,
            ReservationState::Acknowledged,
            false,
            2,
        ));
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.5",
            3,
            ReservationState::Offered,
            true,
            3,
        ));

        assert_eq!(book.forget_remote(ip("10.77.0.2"), ip("10.77.0.3")), 1);
        assert!(book.find_remote(ip("10.77.0.2"), ip("10.77.0.3")).is_none());
        assert!(book.find_remote(ip("10.77.0.2"), ip("10.77.0.4")).is_some());
        assert!(book.find_local(ip("10.77.0.5")).is_some());
    }

    #[test]
    fn committed_peers_remove_their_reservation() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            1,
            ReservationState::Acknowledged,
            true,
            1,
        ));
        book.merge(entry(
            "10.77.0.2",
            "10.77.0.4",
            2,
            ReservationState::Offered,
            false,
            1,
        ));

        let mut persisted = HashSet::new();
        persisted.insert(ip("10.77.0.3"));
        assert!(book.retain_unpersisted(&persisted));
        assert!(book.find_local(ip("10.77.0.3")).is_none());
        assert!(book.find_remote(ip("10.77.0.2"), ip("10.77.0.4")).is_some());
    }

    #[test]
    fn next_epoch_is_owner_monotonic() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            1,
            ReservationState::Offered,
            true,
            4,
        ));
        book.merge(entry(
            "10.77.0.2",
            "10.77.0.4",
            2,
            ReservationState::Offered,
            false,
            99,
        ));
        assert_eq!(book.next_epoch(ip("10.77.0.1")), 5);
    }

    #[test]
    fn a_non_owner_entry_cannot_be_forgotten_as_local() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.2",
            "10.77.0.3",
            1,
            ReservationState::Offered,
            false,
            1,
        ));
        assert!(book.find_local(ip("10.77.0.3")).is_none());
        assert_eq!(book.forget_remote(ip("10.77.0.1"), ip("10.77.0.3")), 0);
    }
}
