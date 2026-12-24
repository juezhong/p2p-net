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

use serde::{Deserialize, Serialize};

use crate::address;
use crate::config::{NetworkConfig, VirtualIp, MAX_PEERS};
use crate::config_store::{write_secret_file, Owner};
use crate::credential::{JoinCredential, JoinNonce};
use crate::error::ConfigError;
use crate::roster;

/// File name kept next to the configuration file.
pub const RESERVATION_FILE_NAME: &str = "reservations.toml";
/// Length of a reservation nonce (shared with the config-stage credential).
pub use crate::address::NONCE_LEN;
/// Default control-message hop limit. `ttl` is a hop count, never a time.
pub const DEFAULT_TTL: u8 = 1;
/// Highest accepted hop limit, to bound forwarding.
pub const MAX_TTL: u8 = 8;

/// Identity of one reservation: `(inviter, assigned, nonce)`.
///
/// The epoch is deliberately not part of the key: a newer epoch updates the
/// same reservation; it does not create a second one.
pub type ReservationKey = (VirtualIp, VirtualIp, JoinNonce);

/// How a config-stage `reserve` was invoked (ticket 036).
///
/// A bare `reserve` refuses to allocate while this node already owns an active
/// local reservation; `reserve new` is the explicit opt-in for another joiner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReserveMode {
    /// Bare `reserve`.
    Bare,
    /// Explicit `reserve new`.
    New,
    At(VirtualIp),
}

impl ReserveMode {
    /// Whether allocation may proceed with an active local reservation.
    pub fn allows_existing(self) -> bool {
        !matches!(self, ReserveMode::Bare)
    }
}

/// An `Offered` owner reservation plus the short credential behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedReservation {
    /// The `Offered` entry to persist (still marked `pending_broadcast`).
    pub reservation: Reservation,
    /// Encoded `p2pjoin1:` credential; never written to disk.
    pub credential: String,
}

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
    ///
    /// Serializes as an unpadded base64url string, preserving the on-disk
    /// `nonce = "..."` shape while keeping the typed value internally.
    pub nonce: JoinNonce,
    /// Current lifecycle state.
    pub state: ReservationState,
    /// Whether this node created the reservation.
    pub owner: bool,
    /// Owner-monotonic epoch; used to ignore stale broadcasts.
    pub epoch: u64,
    /// Unix seconds of the last state change (audit only, never a deadline).
    pub updated_at: u64,
    /// Whether this local entry was written without a broadcast (ticket 035).
    ///
    /// The offline config stage sets this to `true`; the engine clears it only
    /// after a successful broadcast/snapshot. Files written before ticket 035
    /// default to `false`, so they load unchanged.
    #[serde(default)]
    pub pending_broadcast: bool,
}

impl Reservation {
    /// Build an entry.
    pub fn new(
        inviter: VirtualIp,
        assigned: VirtualIp,
        nonce: JoinNonce,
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
            pending_broadcast: false,
        }
    }

    /// Mark whether this entry still needs to be broadcast (ticket 035).
    pub fn with_pending_broadcast(mut self, pending: bool) -> Self {
        self.pending_broadcast = pending;
        self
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
        validate_addresses(self.inviter, self.assigned)
    }

    /// Deterministic conflict order: lower `(inviter, nonce, epoch)` wins.
    ///
    /// Two reservations with the same assigned address but different keys are
    /// resolved by this tuple on every node, so no node silently keeps the
    /// loser.
    pub fn conflict_order(&self) -> (u32, JoinNonce, u64) {
        (u32::from(self.inviter.get()), self.nonce, self.epoch)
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
        if write_failure_injected() {
            return Err(ReservationError::Io(format!(
                "injected reservation write failure for {}",
                path.display()
            )));
        }
        let file = ReservationFile {
            reservation: self.entries.clone(),
        };
        let text = toml::to_string(&file).map_err(|error| {
            ReservationError::Corrupt(format!("serialize reservations: {error}"))
        })?;
        write_secret_file(path, text.as_bytes(), owner)
            .map_err(|error| ReservationError::Io(error.to_string()))?;
        // Read back so a serializer/IO fault cannot silently replace a good
        // file with one this build cannot load. A test-injected read-back
        // failure simulates the rename succeeding while verification fails.
        if crate::config_store::readback_failure_injected() {
            return Err(ReservationError::Io(format!(
                "read-back {} failed",
                path.display()
            )));
        }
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

    /// Addresses this node owns and still uses (`Offered`/`Acknowledged`).
    ///
    /// Bare `reserve` refuses to allocate while this is non-empty; `reserve
    /// new` is the explicit opt-in (ticket 036).
    pub fn active_owner_addresses(&self) -> Vec<VirtualIp> {
        let mut addresses: Vec<VirtualIp> = self
            .entries
            .iter()
            .filter(|entry| entry.owner && entry.is_active())
            .map(|entry| entry.assigned)
            .collect();
        addresses.sort();
        addresses.dedup();
        addresses
    }

    /// Local entries that were written offline and still need a broadcast.
    ///
    /// Includes `Released` tombstones: an explicit cancel also has to reach the
    /// members before its marker can be cleared.
    pub fn pending_broadcast_entries(&self) -> impl Iterator<Item = &Reservation> {
        self.entries
            .iter()
            .filter(|entry| entry.owner && entry.pending_broadcast)
    }

    /// Clear every pending-broadcast marker. Returns whether anything changed.
    pub fn clear_pending_broadcast(&mut self) -> bool {
        let mut changed = false;
        for entry in &mut self.entries {
            if entry.pending_broadcast {
                entry.pending_broadcast = false;
                changed = true;
            }
        }
        changed
    }

    /// Clear the pending-broadcast marker for one key (after delivering it).
    ///
    /// Returns whether the entry changed, so the caller knows whether the file
    /// must be rewritten.
    pub fn mark_broadcast(&mut self, key: &ReservationKey) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| &entry.key() == key) else {
            return false;
        };
        if !entry.pending_broadcast {
            return false;
        }
        entry.pending_broadcast = false;
        true
    }

    /// Report a pending local entry that cannot be broadcast safely.
    ///
    /// Ticket 035 fails closed instead of silently pruning or overwriting a
    /// reservation the operator has not explicitly cancelled. The returned text
    /// names the conflicting addresses and requires `reserve cancel`.
    pub fn pending_broadcast_conflict(&self, persisted: &HashSet<VirtualIp>) -> Option<String> {
        let mut addresses: Vec<VirtualIp> = Vec::new();
        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.owner && entry.pending_broadcast && entry.is_active())
        {
            let conflict_with_peer = persisted.contains(&entry.assigned);
            let conflict_with_reservation = self.entries.iter().any(|other| {
                other.is_active() && other.assigned == entry.assigned && other.key() != entry.key()
            });
            if (conflict_with_peer || conflict_with_reservation)
                && !addresses.contains(&entry.assigned)
            {
                addresses.push(entry.assigned);
            }
        }
        if addresses.is_empty() {
            return None;
        }
        let list = addresses
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "待广播的本地预留与已持久化 peer 或另一条预留冲突：{list}；已阻止新地址分配。请用 `reserve cancel <IP>` 显式取消冲突的本地预留（不得静默覆盖）"
        ))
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

    /// Find a remote entry by its full `(inviter, assigned, nonce)` key.
    ///
    /// Keying on the nonce is deliberate: an old `Released` tombstone for an
    /// address must not shadow a newer active reservation that reuses the same
    /// address with a fresh nonce.
    pub fn find_remote(
        &self,
        inviter: VirtualIp,
        assigned: VirtualIp,
        nonce: JoinNonce,
    ) -> Option<&Reservation> {
        self.entries.iter().find(|entry| {
            !entry.owner
                && entry.inviter == inviter
                && entry.assigned == assigned
                && entry.nonce == nonce
        })
    }

    /// Find the active remote entry for `(inviter, assigned)`, if any.
    ///
    /// `Released` tombstones are skipped, so `reserve forget` cannot be
    /// shadowed by an old tombstone with another nonce.
    pub fn find_active_remote(
        &self,
        inviter: VirtualIp,
        assigned: VirtualIp,
    ) -> Option<&Reservation> {
        self.entries.iter().find(|entry| {
            !entry.owner
                && entry.inviter == inviter
                && entry.assigned == assigned
                && entry.is_active()
        })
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
    /// State rank is the primary monotonic axis:
    /// `Offered < Acknowledged < Released`.
    ///
    /// Same key:
    /// - an existing `Released` tombstone ignores every later message;
    /// - a higher incoming state wins only when its epoch is not older;
    /// - the same state advances only with a newer epoch (audit/ownership
    ///   refresh); a higher epoch can never turn `Acknowledged` back into
    ///   `Offered`;
    /// - any stale or regressing message is ignored;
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
            let advances = if merged.state.rank() > current.state.rank() {
                // A higher state must not arrive from an older epoch.
                merged.epoch >= current.epoch
            } else if merged.state.rank() == current.state.rank() {
                // Same rank: only a newer epoch may refresh the entry.
                merged.epoch > current.epoch
            } else {
                false
            };
            if !advances {
                return MergeOutcome::default();
            }
            // The wire never changes local ownership of an existing key.
            merged.owner = current.owner;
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

    /// Remove the active remote reservation for `(inviter, assigned)`.
    ///
    /// Local (`owner = true`) entries are never removed here: a member must not
    /// silently forget the owner's reservation. `Released` tombstones are left
    /// in place so an old broadcast still cannot resurrect the address. Returns
    /// how many active entries were removed (normally one).
    pub fn forget_remote(&mut self, inviter: VirtualIp, assigned: VirtualIp) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| {
            !(!entry.owner
                && entry.inviter == inviter
                && entry.assigned == assigned
                && entry.is_active())
        });
        before - self.entries.len()
    }

    /// Drop entries whose address is now a persisted peer (committed).
    ///
    /// `Committed` is the roster/peer table, not a reservation state: once the
    /// address is persisted, keeping a reservation would only make `status`
    /// confusing and could block a new reservation of the same slot.
    ///
    /// This also removes a **pending-broadcast** entry whose address is already
    /// a persisted peer: a crash between committing the peer and clearing the
    /// marker must not turn a real member's address into a "conflict" that asks
    /// for `reserve cancel` (SPEC §8.1, ticket 033/035). Conflicts that remain
    /// are reservation-vs-reservation (or roster-only) conflicts and still fail
    /// closed.
    pub fn retain_unpersisted(&mut self, persisted: &HashSet<VirtualIp>) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|entry| !persisted.contains(&entry.assigned));
        self.entries.len() != before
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

/// Actionable refusal for a bare `reserve` while this node owns an active
/// local reservation (ticket 036).
///
/// Shared by the engine actor, the offline config stage and the CLI so the
/// policy and wording cannot drift. `active` holds the owned addresses.
pub fn bare_reserve_refusal(active: &[VirtualIp]) -> Option<String> {
    if active.is_empty() {
        return None;
    }
    let list = active
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("、");
    Some(format!(
        "本机已有活跃本地预留：{list}；裸 `reserve` 不会重复分配。\
         请用 `reserve list` 查看，`reserve ack <回执>` 确认，\
         `reserve cancel <IP>` 释放，或显式 `reserve new` 为另一个加入方新建"
    ))
}

/// Allocate the next `Offered` owner reservation and build its short
/// credential from the persisted peers plus the current reservation book.
///
/// This is the single config-stage allocation path shared by the engine actor
/// and the offline config stage, so address choice, nonce, credential and
/// `Offered` construction cannot drift (tickets 033/035). The caller persists
/// the entry before broadcasting or printing the credential.
pub fn allocate_offered(
    config: &NetworkConfig,
    book: &ReservationBook,
    pending_broadcast: bool,
    mode: ReserveMode,
) -> Result<OfferedReservation, ConfigError> {
    allocate_offered_for(config, book, pending_broadcast, mode, false, &[])
}

pub(crate) fn allocate_offered_for(
    config: &NetworkConfig,
    book: &ReservationBook,
    pending_broadcast: bool,
    mode: ReserveMode,
    initial_creator: bool,
    unsettled: &[VirtualIp],
) -> Result<OfferedReservation, ConfigError> {
    let members = roster::address_book(config).into_iter().collect();
    if let Some(message) = book.pending_broadcast_conflict(&members) {
        return Err(ConfigError::ReservationStore(message));
    }
    let mut reserved = book.active_assigned();
    let occupied = config.peers.len().saturating_add(reserved.len());
    if occupied >= MAX_PEERS {
        return Err(ConfigError::TooManyPeers(occupied));
    }
    reserved.extend_from_slice(unsettled);
    if !config.peers.is_empty() {
        reserved.extend(
            book.pending_broadcast_entries()
                .filter(|entry| !entry.is_active())
                .map(|entry| entry.assigned),
        );
    }
    let mut available = roster::available_addresses(config, &reserved, initial_creator);
    let assigned = if let ReserveMode::At(peer) = mode {
        if !available.any(|candidate| candidate == peer) {
            return Err(ConfigError::Reservation(format!(
                "{peer} 越界、已占用或已预留，请改选可用地址"
            )));
        }
        peer
    } else {
        available.next().ok_or(ConfigError::AddressExhausted)?
    };
    let nonce =
        JoinNonce::generate().map_err(|error| ConfigError::Reservation(error.to_string()))?;
    let mut credential_roster = roster::address_book(config);
    if !credential_roster.contains(&assigned) {
        credential_roster.push(assigned);
    }
    let credential = JoinCredential::new(config.virtual_ip, assigned, credential_roster, nonce)
        .map_err(|error| ConfigError::Reservation(error.to_string()))?;
    let reservation = Reservation::new(
        config.virtual_ip,
        assigned,
        nonce,
        ReservationState::Offered,
        true,
        book.next_epoch(config.virtual_ip),
        now_secs(),
    )
    .with_pending_broadcast(pending_broadcast);
    Ok(OfferedReservation {
        reservation,
        credential: credential.encode(),
    })
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Actionable message for a failed reservation-file write.
///
/// The file lives next to `config.toml` (0600, parent 0700). A failure is
/// usually a permission/ownership problem after `sudo`, so the message names
/// the path and the exact `chown`/`chmod` remedies required by ticket 035.
pub fn reservation_write_hint(path: &Path, error: &ReservationError) -> String {
    format!(
        "写入预留文件 {} 失败：{error}。请检查配置目录与文件的所有权/权限；\
         必要时执行 `chown <用户>:<组> {}`、`chmod 700 <配置目录>`、`chmod 600 {}` 后重试",
        path.display(),
        path.display(),
        path.display()
    )
}

// Tracks a write failure injected by a test (see `inject_write_failure`).
#[cfg(test)]
thread_local! {
    static WRITE_FAILURES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Make the next reservation-file save fail before writing anything.
///
/// Tests use this to exercise ticket 033 item 7 ("write-to-disk failure") and
/// the actor's "keep the address in memory but mark it unpersisted" path
/// without a real I/O fault.
#[cfg(test)]
pub(crate) fn inject_write_failure() {
    WRITE_FAILURES.with(|failures| failures.set(failures.get().saturating_add(1)));
}

fn write_failure_injected() -> bool {
    #[cfg(test)]
    {
        WRITE_FAILURES.with(|failures| {
            let remaining = failures.get();
            if remaining == 0 {
                false
            } else {
                failures.set(remaining - 1);
                true
            }
        })
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Validate that `ip` is a host address in the fixed `10.77.0.0/24` network.
pub fn validate_host_address(ip: VirtualIp) -> Result<(), ReservationError> {
    if address::is_host_address(ip) {
        Ok(())
    } else {
        Err(ReservationError::Corrupt(format!(
            "{ip} is outside 10.77.0.0/24"
        )))
    }
}

/// Validate the address fields of a control-message reservation.
pub fn validate_addresses(inviter: VirtualIp, assigned: VirtualIp) -> Result<(), ReservationError> {
    validate_host_address(inviter)?;
    if !address::is_joinable_address(assigned) {
        return Err(ReservationError::Corrupt(format!(
            "{assigned} is not a joinable address (.1-.254)"
        )));
    }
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
    let max = crate::config::MAX_PEERS + 1;
    address::validate_roster(roster, inviter, assigned, max).map_err(|error| match error {
        address::RosterError::TooMany { len, max } => ReservationError::Corrupt(format!(
            "roster has {len} entries, above the limit of {max}"
        )),
        address::RosterError::Duplicate(_) => {
            ReservationError::Corrupt("roster contains a duplicate address".to_string())
        }
        address::RosterError::OutsideNetwork(ip) => {
            ReservationError::Corrupt(format!("{ip} is outside 10.77.0.0/24"))
        }
        address::RosterError::MissingInviter => {
            ReservationError::Corrupt("roster does not include the inviter".to_string())
        }
        address::RosterError::MissingAssigned => {
            ReservationError::Corrupt("roster does not include the assigned address".to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    fn nonce(byte: u8) -> JoinNonce {
        JoinNonce::from_bytes([byte; NONCE_LEN])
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
    fn members_must_receive_a_pending_release_before_the_hole_is_reused() {
        let mut config = crate::config_init::config_for_creator();
        roster::merge_peers(&mut config, &[ip("10.77.0.254")]).unwrap();
        let mut book = ReservationBook::new();
        let slot = ip("10.77.0.2");
        book.merge(
            entry(
                "10.77.0.1",
                "10.77.0.2",
                1,
                ReservationState::Released,
                true,
                2,
            )
            .with_pending_broadcast(true),
        );
        assert!(allocate_offered(&config, &book, true, ReserveMode::At(slot)).is_err());
        let next = allocate_offered(&config, &book, true, ReserveMode::New).unwrap();
        assert_eq!(next.reservation.assigned, ip("10.77.0.3"));
        book.clear_pending_broadcast();
        let next = allocate_offered(&config, &book, true, ReserveMode::New).unwrap();
        assert_eq!(next.reservation.assigned, slot);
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
        let file_text = std::fs::read_to_string(&path).expect("read reservation file");
        assert!(
            file_text.contains("nonce = \""),
            "the on-disk nonce shape must stay a base64url string: {file_text}"
        );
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
    fn a_higher_epoch_cannot_regress_acknowledged_to_offered() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Acknowledged,
            false,
            5,
        ));

        let regressing = book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Offered,
            false,
            6,
        ));

        assert!(!regressing.changed, "a higher epoch must not regress state");
        assert_eq!(book.entries()[0].state, ReservationState::Acknowledged);
        assert_eq!(book.entries()[0].epoch, 5);
    }

    #[test]
    fn a_released_tombstone_ignores_even_a_newer_epoch() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            7,
            ReservationState::Released,
            true,
            5,
        ));

        for (state, epoch) in [
            (ReservationState::Acknowledged, 6),
            (ReservationState::Offered, 99),
            (ReservationState::Released, 100),
        ] {
            let outcome = book.merge(entry("10.77.0.1", "10.77.0.3", 7, state, false, epoch));
            assert!(!outcome.changed, "{state:?} must not resurrect a tombstone");
            assert_eq!(book.entries()[0].state, ReservationState::Released);
            assert_eq!(book.entries()[0].epoch, 5);
        }
    }

    #[test]
    fn an_old_tombstone_does_not_shadow_a_new_nonce_for_the_same_address() {
        let mut book = ReservationBook::new();
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            1,
            ReservationState::Released,
            false,
            1,
        ));
        book.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            2,
            ReservationState::Offered,
            false,
            2,
        ));

        assert_eq!(
            book.find_active_remote(ip("10.77.0.1"), ip("10.77.0.3"))
                .expect("active remote reservation")
                .nonce,
            nonce(2),
            "the active entry must win over the old tombstone"
        );
        assert!(book
            .find_remote(ip("10.77.0.1"), ip("10.77.0.3"), nonce(2))
            .is_some());
        assert_eq!(
            book.find_remote(ip("10.77.0.1"), ip("10.77.0.3"), nonce(1))
                .expect("tombstone")
                .state,
            ReservationState::Released
        );

        // `reserve forget` removes the active orphan, not the old tombstone.
        assert_eq!(book.forget_remote(ip("10.77.0.1"), ip("10.77.0.3")), 1);
        assert!(book
            .find_remote(ip("10.77.0.1"), ip("10.77.0.3"), nonce(2))
            .is_none());
        assert_eq!(
            book.find_remote(ip("10.77.0.1"), ip("10.77.0.3"), nonce(1))
                .expect("tombstone stays")
                .state,
            ReservationState::Released
        );
        assert!(book
            .find_active_remote(ip("10.77.0.1"), ip("10.77.0.3"))
            .is_none());
    }

    #[test]
    fn injected_write_failure_leaves_the_previous_file_intact() {
        let dir = unique_dir("write-fail");
        let path = dir.join(RESERVATION_FILE_NAME);
        let mut good = ReservationBook::new();
        good.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            1,
            ReservationState::Offered,
            true,
            1,
        ));
        good.save(&path, None).expect("seed save");

        let mut next = good.clone();
        next.merge(entry(
            "10.77.0.1",
            "10.77.0.4",
            2,
            ReservationState::Offered,
            true,
            2,
        ));
        inject_write_failure();
        let error = next.save(&path, None).expect_err("injected write failure");

        assert!(matches!(error, ReservationError::Io(_)), "{error:?}");
        assert_eq!(
            ReservationBook::load(&path).expect("old file still loads"),
            good,
            "a failed write must not touch the previous file"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn injected_readback_failure_reports_error_but_the_new_file_is_on_disk() {
        let dir = unique_dir("readback-fail");
        let path = dir.join(RESERVATION_FILE_NAME);
        let mut good = ReservationBook::new();
        good.merge(entry(
            "10.77.0.1",
            "10.77.0.3",
            1,
            ReservationState::Offered,
            true,
            1,
        ));
        good.save(&path, None).expect("seed save");

        let mut next = good.clone();
        next.merge(entry(
            "10.77.0.1",
            "10.77.0.4",
            2,
            ReservationState::Offered,
            true,
            2,
        ));
        crate::config_store::inject_readback_failure();
        let error = next
            .save(&path, None)
            .expect_err("injected read-back failure");

        assert!(matches!(error, ReservationError::Io(_)), "{error:?}");
        // The rename already happened: disk is authoritative, so the caller
        // (the actor) must reconcile memory from this file.
        assert_eq!(
            ReservationBook::load(&path).expect("new file is on disk"),
            next
        );
        std::fs::remove_dir_all(&dir).ok();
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
        assert!(book
            .find_remote(ip("10.77.0.2"), ip("10.77.0.5"), nonce(9))
            .is_some());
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
        assert!(book
            .find_remote(ip("10.77.0.2"), ip("10.77.0.3"), nonce(1))
            .is_none());
        assert!(book
            .find_remote(ip("10.77.0.2"), ip("10.77.0.4"), nonce(2))
            .is_some());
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
        assert!(book
            .find_remote(ip("10.77.0.2"), ip("10.77.0.4"), nonce(2))
            .is_some());
    }

    #[test]
    fn a_pending_reservation_is_removed_when_its_address_is_a_committed_peer() {
        let mut book = ReservationBook::new();
        book.merge(
            entry(
                "10.77.0.1",
                "10.77.0.2",
                1,
                ReservationState::Offered,
                true,
                1,
            )
            .with_pending_broadcast(true),
        );

        let mut persisted = HashSet::new();
        persisted.insert(ip("10.77.0.2"));
        assert!(book.retain_unpersisted(&persisted));
        assert!(
            book.find_local(ip("10.77.0.2")).is_none(),
            "a committed peer replaces a pending reservation (SPEC §8.1)"
        );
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
    fn pending_broadcast_defaults_for_old_files_and_roundtrips() {
        let dir = unique_dir("pending-broadcast");
        let path = dir.join(RESERVATION_FILE_NAME);
        // Ticket 035: files written before the pending marker existed must
        // still load, with the marker defaulting to `false`.
        std::fs::write(
            &path,
            r#"
[[reservation]]
inviter = "10.77.0.1"
assigned = "10.77.0.2"
nonce = "AAAAAAAAAAA"
state = "offered"
owner = true
epoch = 1
updated_at = 1
"#,
        )
        .expect("seed old-format file");
        let old = ReservationBook::load(&path).expect("old file loads");
        assert!(
            !old.entries()[0].pending_broadcast,
            "an absent marker must default to false"
        );

        // The offline config stage marks the entry pending until the engine
        // broadcasts it.
        let mut book = ReservationBook::new();
        book.merge(
            entry(
                "10.77.0.1",
                "10.77.0.2",
                7,
                ReservationState::Offered,
                true,
                1,
            )
            .with_pending_broadcast(true),
        );
        book.save(&path, None).expect("save pending entry");
        let reloaded = ReservationBook::load(&path).expect("reload");
        assert!(reloaded.entries()[0].pending_broadcast);

        // Only a successful broadcast clears the marker; clearing is itself
        // persisted so a restart does not rebroadcast forever.
        let mut cleared = reloaded.clone();
        assert!(cleared.clear_pending_broadcast());
        assert!(!cleared.entries()[0].pending_broadcast);
        cleared.save(&path, None).expect("save cleared entry");
        assert!(
            !ReservationBook::load(&path)
                .expect("reload cleared")
                .entries()[0]
                .pending_broadcast
        );

        // A single broadcast clears only the entry it delivered.
        let mut per_entry = reloaded.clone();
        let key = reloaded.entries()[0].key();
        assert!(per_entry.mark_broadcast(&key));
        assert!(!per_entry.entries()[0].pending_broadcast);
        assert!(
            !per_entry.mark_broadcast(&key),
            "clearing twice reports no change"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_pending_local_entry_conflicting_with_a_persisted_peer_or_reservation_is_reported() {
        let mut book = ReservationBook::new();
        book.merge(
            entry(
                "10.77.0.1",
                "10.77.0.2",
                7,
                ReservationState::Offered,
                true,
                1,
            )
            .with_pending_broadcast(true),
        );
        let mut persisted = HashSet::new();
        persisted.insert(ip("10.77.0.2"));
        let message = book
            .pending_broadcast_conflict(&persisted)
            .expect("pending address is already a persisted peer");
        assert!(message.contains("10.77.0.2"), "{message}");
        assert!(message.contains("reserve cancel"), "{message}");

        // Another active reservation for the same address is a conflict too.
        // Load it from disk: `merge` would deterministically release one of
        // them, while an on-disk conflict is exactly what startup must detect.
        let dir = unique_dir("pending-conflict");
        let path = dir.join(RESERVATION_FILE_NAME);
        std::fs::write(
            &path,
            r#"
[[reservation]]
inviter = "10.77.0.1"
assigned = "10.77.0.3"
nonce = "AAAAAAAAAAA"
state = "offered"
owner = true
epoch = 1
updated_at = 1
pending_broadcast = true

[[reservation]]
inviter = "10.77.0.2"
assigned = "10.77.0.3"
nonce = "AQEBAQEBAQE"
state = "offered"
owner = false
epoch = 1
updated_at = 1
"#,
        )
        .expect("seed conflicting file");
        let book = ReservationBook::load(&path).expect("both entries load");
        let message = book
            .pending_broadcast_conflict(&HashSet::new())
            .expect("another reservation claims the same address");
        assert!(message.contains("10.77.0.3"), "{message}");
        assert!(message.contains("reserve cancel"), "{message}");
        std::fs::remove_dir_all(&dir).ok();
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
