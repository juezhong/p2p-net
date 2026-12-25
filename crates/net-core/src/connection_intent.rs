//! Per-member connection intent (ticket 23, SPEC §18.14 second-phase
//! connection policy).
//!
//! Three intents control game data and direct control separately, and
//! reconnection honours both sides' wishes (SPEC §18.14):
//!
//! - [`ConnectionIntent::Disconnected`] (断开): game data stops in both
//!   directions, but the restricted control channel stays for public-change
//!   sync. Resume this run needs the disconnecting side's consent.
//! - [`ConnectionIntent::Detached`] (彻底断开): game data **and** direct control
//!   stop; there is no automatic recovery this run.
//! - [`ConnectionIntent::Banned`] (禁止连接): the node persistently refuses to
//!   establish a connection with the member across restarts, until the local
//!   user explicitly lifts the ban.
//!
//! Identity is [`MemberId`] (ticket 15): intent is keyed by the SDK
//! authenticated fingerprint inside a stable network id, never by address or
//! display name. The persistent [`IntentStore`] holds only bans (the single
//! cross-restart intent); the per-run intents live in [`ConnectionPolicy`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config_store::write_secret_file;
use crate::error::ConfigError;
use crate::member_identity::MemberId;
use crate::network_identity::valid_network_id;

const VERSION: u8 = 1;

/// The three connection intents, exactly as SPEC §18.14 distinguishes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionIntent {
    /// 断开: stop game data both ways, keep restricted control sync.
    Disconnected,
    /// 彻底断开: stop game data and direct control; no auto-recovery this run.
    Detached,
    /// 禁止连接: persistent refusal across restarts; local explicit lift only.
    Banned,
}

impl ConnectionIntent {
    /// Stable lowercase name used by logs and JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            ConnectionIntent::Disconnected => "disconnected",
            ConnectionIntent::Detached => "detached",
            ConnectionIntent::Banned => "banned",
        }
    }
}

/// Persistent ban list (禁止连接) stored per network id, keyed by member id.
///
/// Mirrors [`crate::member_identity::MemberStore`]'s on-disk discipline:
/// secret-file writes, symlink rejection, validation on load, and never
/// touching the legacy `config.toml`/`reservations.toml`.
#[derive(Clone)]
pub struct IntentStore {
    dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IntentFile {
    version: u8,
    network_id: String,
    #[serde(default)]
    banned: Vec<String>,
}

impl IntentFile {
    fn empty(network_id: &str) -> Self {
        Self {
            version: VERSION,
            network_id: network_id.to_string(),
            banned: Vec::new(),
        }
    }
}

fn io_error(err: std::io::Error) -> ConfigError {
    ConfigError::Io(err.to_string())
}

fn valid_member_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl IntentStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("intents"),
        }
    }

    fn check_directory(&self) -> Result<(), ConfigError> {
        match fs::symlink_metadata(&self.dir) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => Err(ConfigError::UnsafePath(self.dir.display().to_string())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(io_error(err)),
        }
    }

    fn path(&self, network_id: &str) -> Result<PathBuf, ConfigError> {
        self.check_directory()?;
        if !valid_network_id(network_id) {
            return Err(ConfigError::Parse("invalid network id".into()));
        }
        Ok(self.dir.join(format!("{network_id}.json")))
    }

    fn load_file(&self, network_id: &str) -> Result<Option<IntentFile>, ConfigError> {
        let path = self.path(network_id)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(io_error(err)),
        };
        if !metadata.is_file() {
            return Err(ConfigError::UnsafePath(path.display().to_string()));
        }
        let file: IntentFile = serde_json::from_slice(&fs::read(&path).map_err(io_error)?)
            .map_err(|_| ConfigError::Parse("invalid connection intent file".into()))?;
        if file.version != VERSION || file.network_id != network_id {
            return Err(ConfigError::Parse("invalid connection intent file".into()));
        }
        let mut ids = BTreeSet::new();
        for id in &file.banned {
            if !valid_member_id(id) || !ids.insert(id.clone()) {
                return Err(ConfigError::Parse("invalid connection intent file".into()));
            }
        }
        Ok(Some(file))
    }

    fn save_file(&self, network_id: &str, file: &IntentFile) -> Result<(), ConfigError> {
        let encoded =
            serde_json::to_vec(file).map_err(|err| ConfigError::Parse(err.to_string()))?;
        write_secret_file(&self.path(network_id)?, &encoded, None)
    }

    /// Ban a member. Returns `true` when the ban was newly recorded.
    pub fn ban(&self, network_id: &str, member: &MemberId) -> Result<bool, ConfigError> {
        let mut file = self
            .load_file(network_id)?
            .unwrap_or_else(|| IntentFile::empty(network_id));
        if file.banned.iter().any(|id| id == &member.hex()) {
            return Ok(false);
        }
        file.banned.push(member.hex());
        file.banned.sort();
        self.save_file(network_id, &file)?;
        Ok(true)
    }

    /// Lift a ban. Returns `true` when a ban was actually removed.
    pub fn lift(&self, network_id: &str, member: &MemberId) -> Result<bool, ConfigError> {
        let mut file = match self.load_file(network_id)? {
            Some(file) => file,
            None => return Ok(false),
        };
        let before = file.banned.len();
        file.banned.retain(|id| id != &member.hex());
        if file.banned.len() == before {
            return Ok(false);
        }
        self.save_file(network_id, &file)?;
        Ok(true)
    }

    /// Whether `member` is banned inside `network_id`.
    pub fn is_banned(&self, network_id: &str, member: &MemberId) -> Result<bool, ConfigError> {
        Ok(self
            .load_file(network_id)?
            .is_some_and(|file| file.banned.iter().any(|id| id == &member.hex())))
    }

    /// Banned member hex ids, sorted (deterministic for tests and display).
    pub fn list_banned(&self, network_id: &str) -> Result<Vec<String>, ConfigError> {
        Ok(self
            .load_file(network_id)?
            .map(|file| file.banned)
            .unwrap_or_default())
    }
}

/// Runtime (this-run) flags for one member, from this node's point of view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemberIntentState {
    /// This node paused game data (断开 or 彻底断开).
    pub paused: bool,
    /// This node closed direct control (彻底断开).
    pub detached: bool,
    /// The remote node paused game data (learned over the control channel).
    pub remote_paused: bool,
    /// The remote node closed direct control.
    pub remote_detached: bool,
}

/// Who initiates a resume request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Initiator {
    /// The local user asks to resume.
    Local,
    /// The remote member asks to resume.
    Remote,
}

/// Which side must still consent before data resumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The local node must consent (it paused the connection, or banned).
    Local,
    /// The remote member must consent.
    Remote,
}

/// Runtime intent plus the persistent ban list for one network.
///
/// Keyed by [`MemberId`] hex string. A policy without a store and network id is
/// in-memory only, so bans are lost on restart — callers that need the
/// cross-restart guarantee must use [`ConnectionPolicy::persistent`].
pub struct ConnectionPolicy {
    store: Option<IntentStore>,
    network_id: Option<String>,
    runtime: BTreeMap<String, MemberIntentState>,
    banned: BTreeSet<String>,
}

impl ConnectionPolicy {
    /// An in-memory policy (tests and actors without an identity store).
    pub fn in_memory() -> Self {
        Self {
            store: None,
            network_id: None,
            runtime: BTreeMap::new(),
            banned: BTreeSet::new(),
        }
    }

    /// A policy backed by `store` for `network_id`, loading existing bans.
    pub fn persistent(store: IntentStore, network_id: String) -> Result<Self, ConfigError> {
        if !valid_network_id(&network_id) {
            return Err(ConfigError::Parse("invalid network id".into()));
        }
        let banned = store.list_banned(&network_id)?.into_iter().collect();
        Ok(Self {
            store: Some(store),
            network_id: Some(network_id),
            runtime: BTreeMap::new(),
            banned,
        })
    }

    fn state(&self, member: &MemberId) -> MemberIntentState {
        self.runtime.get(&member.hex()).copied().unwrap_or_default()
    }

    /// Apply a local intent. `Banned` is persisted when a store is attached.
    pub fn set_intent(
        &mut self,
        member: &MemberId,
        intent: ConnectionIntent,
    ) -> Result<(), ConfigError> {
        match intent {
            ConnectionIntent::Disconnected => {
                let mut state = self.state(member);
                state.paused = true;
                self.runtime.insert(member.hex(), state);
            }
            ConnectionIntent::Detached => {
                let mut state = self.state(member);
                state.paused = true;
                state.detached = true;
                self.runtime.insert(member.hex(), state);
            }
            ConnectionIntent::Banned => {
                if let (Some(store), Some(network_id)) = (&self.store, &self.network_id) {
                    store.ban(network_id, member)?;
                }
                self.banned.insert(member.hex());
            }
        }
        Ok(())
    }

    /// The local node consents to resume: clears its own pause and detach.
    ///
    /// This is not the same action as lifting a ban ([`Self::lift_ban`]).
    pub fn clear(&mut self, member: &MemberId) {
        let mut state = self.state(member);
        state.paused = false;
        state.detached = false;
        self.runtime.insert(member.hex(), state);
    }

    /// Explicitly lift a persistent ban (本机显式解除).
    pub fn lift_ban(&mut self, member: &MemberId) -> Result<(), ConfigError> {
        if let (Some(store), Some(network_id)) = (&self.store, &self.network_id) {
            store.lift(network_id, member)?;
        }
        self.banned.remove(&member.hex());
        Ok(())
    }

    /// Record the remote side's pause/detach state (learned over control).
    pub fn observe_remote(&mut self, member: &MemberId, paused: bool, detached: bool) {
        let mut state = self.state(member);
        state.remote_paused = paused;
        state.remote_detached = detached;
        self.runtime.insert(member.hex(), state);
    }

    /// Whether this node has an active ban for `member`.
    pub fn banned(&self, member: &MemberId) -> bool {
        self.banned.contains(&member.hex())
    }

    /// Whether game data may flow: not banned and neither side paused.
    pub fn data_allowed(&self, member: &MemberId) -> bool {
        let state = self.state(member);
        !self.banned(member) && !state.paused && !state.remote_paused
    }

    /// Whether direct control may flow: not banned and neither side detached.
    pub fn control_allowed(&self, member: &MemberId) -> bool {
        let state = self.state(member);
        !self.banned(member) && !state.detached && !state.remote_detached
    }

    /// Whether an automatic (non-consensual) connection may start.
    ///
    /// Automatic introduction can neither lift a pause/detach nor bypass a ban
    /// (decisions Q49/Q71).
    pub fn automatic_connect_allowed(&self, member: &MemberId) -> bool {
        let state = self.state(member);
        !self.banned(member) && !state.paused && !state.detached
    }

    /// Who must still consent before data resumes, after `initiator` gives its
    /// own consent by initiating (Q49).
    ///
    /// - The disconnecting side may resume on its own: a sole local pause
    ///   needs nothing more when the local side initiates.
    /// - The other side's request needs the pausing side's consent.
    /// - Both sides paused: whichever side initiates, the other must consent.
    /// - A ban needs the local side to lift it ([`Self::lift_ban`]).
    pub fn remaining_consent(&self, member: &MemberId, initiator: Initiator) -> Option<Side> {
        if self.banned(member) {
            return Some(Side::Local);
        }
        let state = self.state(member);
        let other = |initiator| match initiator {
            Initiator::Local => Side::Remote,
            Initiator::Remote => Side::Local,
        };
        match (state.paused, state.remote_paused) {
            (true, true) => Some(other(initiator)),
            (true, false) => match initiator {
                Initiator::Local => None,
                Initiator::Remote => Some(Side::Local),
            },
            (false, true) => match initiator {
                Initiator::Local => Some(Side::Remote),
                Initiator::Remote => None,
            },
            (false, false) => None,
        }
    }
}

impl fmt::Debug for ConnectionPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionPolicy")
            .field("network_id", &self.network_id)
            .field("banned_count", &self.banned.len())
            .field("runtime_count", &self.runtime.len())
            .finish()
    }
}
