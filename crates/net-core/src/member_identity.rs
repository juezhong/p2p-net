//! Member identity directory (ticket 15, SPEC §18.14 second-phase device
//! identity).
//!
//! A member is one device's identity inside one network. That identity is the
//! SDK's authenticated peer certificate fingerprint ([`PeerCertificatePin`]),
//! hex-encoded — never an IP address or a display name. Members are stored per
//! network id (the stable id produced by [`crate::network_identity::NetworkStore`]),
//! so the same device in two networks is isolated and two devices sharing a
//! name are distinct members.
//!
//! A local note (备注) may be attached to a member, but it is never part of the
//! identity, never exported to other members, and never logged.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use p2p_sdk::manual_ice_v2::inspect_invite_with_certificate;
use p2p_sdk::peer_pin::PeerCertificatePin;
use serde::{Deserialize, Serialize};

use crate::address;
use crate::config::VirtualIp;
use crate::config_store::write_secret_file;
use crate::error::ConfigError;
use crate::network_identity::valid_network_id;
use crate::sys::{hex_lower, sanitize_display_name};

const VERSION: u8 = 1;

/// Stable member identity: the SDK-authenticated peer fingerprint.
///
/// The SDK derives this SHA-256 from the peer's TLS leaf certificate and pins
/// it during the authenticated QUIC handshake (`ManualPairing::remote_tls_cert_sha256`,
/// `VerifiedManualSession::remote_certificate_sha256`, `PeerCertificatePin`).
/// Two devices can share a name or an old address; only this value decides
/// whether a peer is a known member.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemberId([u8; 32]);

impl MemberId {
    /// Bind directly to the SDK's authenticated remote-certificate SHA-256.
    ///
    /// Fails on the all-zero sentinel the SDK itself rejects, so an
    /// unauthenticated or missing peer can never be mistaken for a member.
    pub fn from_remote_certificate_sha256(digest: [u8; 32]) -> Result<Self, ConfigError> {
        let pin = PeerCertificatePin::new(digest)
            .map_err(|_| ConfigError::Parse("invalid SDK peer fingerprint".into()))?;
        Ok(Self(pin.fingerprint()))
    }

    /// Derive the member identity from a pairing INVITE using the SDK's own
    /// inspection API.
    ///
    /// This never re-implements authentication or hashing: the certificate is
    /// exactly the one the SDK pins during the authenticated handshake, so the
    /// identity is bound to the SDK authentication result rather than to any
    /// IP or display name carried next to the INVITE.
    pub fn from_invite(invite: &str, now: u64) -> Result<Self, ConfigError> {
        let (_, certificate) = inspect_invite_with_certificate(invite, now)
            .map_err(|_| ConfigError::Parse("invalid SDK INVITE".into()))?;
        let pin = PeerCertificatePin::from_certificate_der(&certificate)
            .map_err(|_| ConfigError::Parse("invalid SDK peer certificate".into()))?;
        Ok(Self(pin.fingerprint()))
    }

    /// Raw fingerprint bytes (the SDK-authenticated certificate SHA-256).
    pub fn digest(&self) -> [u8; 32] {
        self.0
    }

    /// Lowercase hex encoding of the fingerprint (64 characters).
    pub fn hex(&self) -> String {
        hex_lower(&self.0)
    }

    /// Parse a lowercase hex fingerprint back into an identity.
    ///
    /// Rejects anything that is not 64 lowercase hex characters and the
    /// all-zero sentinel, so a directory entry can be bound to the same
    /// SDK-authenticated identity value without bypassing validation.
    pub fn from_hex(text: &str) -> Result<Self, ConfigError> {
        if !valid_member_id(text) {
            return Err(ConfigError::Parse("invalid member id".into()));
        }
        let mut digest = [0u8; 32];
        for (index, byte) in digest.iter_mut().enumerate() {
            let start = index * 2;
            *byte = u8::from_str_radix(&text[start..start + 2], 16)
                .map_err(|_| ConfigError::Parse("invalid member id".into()))?;
        }
        Self::from_remote_certificate_sha256(digest)
    }
}

impl fmt::Debug for MemberId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MemberId({})", self.hex())
    }
}

/// One device registered inside one network.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    /// SDK-authenticated device fingerprint (64 lowercase hex characters).
    id: String,
    /// Assigned virtual address; never the member identity.
    address: VirtualIp,
    /// Local-only note (备注); never exported and never the identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    /// The member that invited this device into the network (ticket 42).
    ///
    /// This is the invite-chain edge: `None` marks the network creator (the
    /// root), `Some(id)` names the authenticated inviter. It is never derived
    /// from the address or a display name, and it is never the member's own
    /// identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inviter: Option<String>,
}

impl Member {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn address(&self) -> VirtualIp {
        self.address
    }

    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// The member that invited this device, if any (`None` for the creator).
    pub fn inviter(&self) -> Option<&str> {
        self.inviter.as_deref()
    }

    /// Export-safe view for directory sync: identity, address and the invite
    /// chain edge only.
    ///
    /// The local note is deliberately absent so a note can never leak to
    /// another member (SPEC §18.13/§18.14 "个人备注仅本机可见").
    pub fn to_public(&self) -> PublicMember {
        PublicMember {
            id: self.id.clone(),
            address: self.address,
            inviter: self.inviter.clone(),
        }
    }
}

/// Export-safe member view (no local note).
///
/// This is the exact wire shape of one directory entry exchanged during
/// directory sync (ticket 18): the SDK-authenticated fingerprint, the assigned
/// address and the invite-chain edge (ticket 42), and nothing else. A note,
/// ban list or invite secret can never ride along because the type has no
/// field for them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicMember {
    pub id: String,
    pub address: VirtualIp,
    /// The member that invited this device (`None` for the creator). Carried
    /// on the wire so a receiver records the invite chain instead of guessing
    /// it from an address or name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inviter: Option<String>,
}

/// An explicit visibility grant (ticket 42): `subject` is visible to `target`.
///
/// The grant is authored by `subject`'s inviter — the member that invited the
/// device owns its visibility, so only that member may share it. A grant is a
/// durable, explicit operation, never a side effect of directory sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareGrant {
    /// The shared member's id.
    pub subject: String,
    /// The member the subject is made visible to.
    pub target: String,
}

/// Why a member left the directory (ticket 22).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovalKind {
    /// The creator removed the member.
    Removed,
    /// The member left voluntarily.
    Left,
}

/// A durable record that a member identity was removed or left (ticket 22).
///
/// This is both the on-disk tombstone and the wire shape propagated with a
/// directory snapshot. A receiving member drops the member with this id and
/// keeps the record, so a stale directory snapshot can never restore the old
/// identity ("已更新节点拒绝旧身份恢复"). It carries only the identity and
/// the kind — no note, address, or secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovalRecord {
    pub id: String,
    pub kind: RemovalKind,
}

/// Export-safe membership policy half of a directory snapshot (ticket 22).
///
/// It travels next to the [`PublicMember`] list on the control plane and never
/// contains a note, ban list, or invite secret. `invite_open` defaults to
/// `true` (members may invite) so an old message that predates the field keeps
/// the default policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MembershipPolicy {
    /// The network creator's authenticated member id; learned once, first
    /// writer wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    /// Whether regular members may invite new members.
    #[serde(default = "default_invite_open")]
    pub invite_open: bool,
    /// Removal/leave records to apply (drop the member, keep the tombstone).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removals: Vec<RemovalRecord>,
}

pub(crate) fn default_invite_open() -> bool {
    true
}

impl Default for MembershipPolicy {
    fn default() -> Self {
        Self {
            creator: None,
            invite_open: true,
            removals: Vec::new(),
        }
    }
}

/// The note is local-only: `Debug` never prints its content, so a stray
/// structured log cannot leak a note.
impl fmt::Debug for Member {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Member")
            .field("id", &self.id)
            .field("address", &self.address)
            .field("note", &self.note.as_ref().map(|_| crate::redact::REDACTED))
            .finish()
    }
}

/// Outcome of claiming a device identity inside one network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterOutcome {
    /// First registration of this device in this network.
    Registered(Member),
    /// The authenticated fingerprint was already known: the device was
    /// re-identified after a restart/rename without rebuilding the member.
    Known(Member),
    /// The claimed address is already bound to a different device (for
    /// example after a configuration copy). The claim is refused and the
    /// existing member is not replaced; callers must block communication and
    /// guide the user to either restore the original device's identity (which
    /// resolves as [`RegisterOutcome::Known`]) or register this device under a
    /// different address.
    Conflict {
        /// The refused device identity.
        claimed: MemberId,
        /// The member that already holds the claimed address.
        existing: Member,
    },
}

/// On-disk layout for one network's member directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberFile {
    version: u8,
    network_id: String,
    #[serde(default)]
    members: Vec<Member>,
    /// Authenticated member id of the network creator (ticket 22). Bound when
    /// the first member registers and learned from snapshots; never an address
    /// or display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creator: Option<String>,
    /// Whether regular members may invite new members (default open).
    #[serde(default = "default_invite_open")]
    invite_open: bool,
    /// Removal/leave tombstones that refuse the old identity on re-merge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removals: Vec<RemovalRecord>,
    /// Explicit visibility grants along the invite chain (ticket 42). Absent
    /// in old files defaults to empty, so a pre-42 directory simply has no
    /// shared visibility beyond the direct invite edges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    shares: Vec<ShareGrant>,
}

impl MemberFile {
    fn empty(network_id: &str) -> Self {
        Self {
            version: VERSION,
            network_id: network_id.to_string(),
            members: Vec::new(),
            creator: None,
            invite_open: true,
            removals: Vec::new(),
            shares: Vec::new(),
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

/// Whether `actor` may share `subject_member`'s visibility (ticket 42).
///
/// The inviter of a device controls its visibility. The creator has no inviter
/// and therefore controls its own; a member entry whose invite edge is unknown
/// (`inviter: None`, e.g. from an old directory file) gets that right only if
/// it is the creator itself.
fn may_share(file: &MemberFile, actor: &str, subject_member: &Member) -> bool {
    match &subject_member.inviter {
        Some(inviter) => inviter == actor,
        None => {
            file.creator.as_deref() == Some(subject_member.id.as_str())
                && actor == subject_member.id
        }
    }
}

fn normalize_note(note: Option<&str>) -> Result<Option<String>, ConfigError> {
    match note {
        None => Ok(None),
        Some(raw) => sanitize_display_name(raw)
            .map(Some)
            .ok_or_else(|| ConfigError::Parse("invalid member note".into())),
    }
}

/// Per-network member directory stored under `<data>/members/`.
///
/// It reuses the [`crate::network_identity::NetworkStore`] network ids for
/// isolation and never reads or writes the legacy `config.toml` /
/// `reservations.toml` files.
pub struct MemberStore {
    dir: PathBuf,
}

impl MemberStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("members"),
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

    fn load_file(&self, network_id: &str) -> Result<Option<MemberFile>, ConfigError> {
        let path = self.path(network_id)?;
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(io_error(err)),
        };
        if !metadata.is_file() {
            return Err(ConfigError::UnsafePath(path.display().to_string()));
        }
        let file: MemberFile = serde_json::from_slice(&fs::read(&path).map_err(io_error)?)
            .map_err(|_| ConfigError::Parse("invalid member directory".into()))?;
        self.validate_file(network_id, &file)?;
        Ok(Some(file))
    }

    fn validate_file(&self, network_id: &str, file: &MemberFile) -> Result<(), ConfigError> {
        if file.version != VERSION || file.network_id != network_id {
            return Err(ConfigError::Parse("invalid member directory".into()));
        }
        let mut ids = std::collections::HashSet::new();
        let mut addresses = std::collections::HashSet::new();
        for member in &file.members {
            if !valid_member_id(&member.id) || !ids.insert(member.id.as_str()) {
                return Err(ConfigError::Parse("invalid member directory".into()));
            }
            if !addresses.insert(member.address) {
                return Err(ConfigError::Parse("invalid member directory".into()));
            }
            if let Some(note) = &member.note {
                if sanitize_display_name(note).as_deref() != Some(note) {
                    return Err(ConfigError::Parse("invalid member directory".into()));
                }
            }
            if let Some(inviter) = &member.inviter {
                if !valid_member_id(inviter) || inviter == &member.id {
                    return Err(ConfigError::Parse("invalid member directory".into()));
                }
            }
        }
        if let Some(creator) = &file.creator {
            if !valid_member_id(creator) {
                return Err(ConfigError::Parse("invalid member directory".into()));
            }
        }
        let mut removals = std::collections::HashSet::new();
        for removal in &file.removals {
            if !valid_member_id(&removal.id) || !removals.insert(removal.id.as_str()) {
                return Err(ConfigError::Parse("invalid member directory".into()));
            }
            // A tombstoned id must not still be a live member: the write paths
            // drop the member and record the removal in one atomic save.
            if ids.contains(removal.id.as_str()) {
                return Err(ConfigError::Parse("invalid member directory".into()));
            }
        }
        let mut shares = std::collections::HashSet::new();
        for grant in &file.shares {
            if !valid_member_id(&grant.subject)
                || !valid_member_id(&grant.target)
                || grant.subject == grant.target
                || !shares.insert((grant.subject.as_str(), grant.target.as_str()))
            {
                return Err(ConfigError::Parse("invalid member directory".into()));
            }
        }
        Ok(())
    }

    fn save_file(&self, network_id: &str, file: &MemberFile) -> Result<(), ConfigError> {
        let encoded =
            serde_json::to_vec(file).map_err(|err| ConfigError::Parse(err.to_string()))?;
        write_secret_file(&self.path(network_id)?, &encoded, None)
    }

    /// Claim a device identity inside a network.
    ///
    /// Identity is the authenticated fingerprint only: a name that matches an
    /// existing member is not a conflict (two devices may share a name), but a
    /// different fingerprint claiming an address that is already bound is
    /// refused as [`RegisterOutcome::Conflict`] instead of replacing the
    /// member.
    ///
    /// `inviter` records the invite-chain edge (ticket 42): the first member is
    /// the network creator and has no inviter, while every joining device must
    /// name the authenticated member that invited it.
    pub fn register(
        &self,
        network_id: &str,
        member_id: MemberId,
        address: VirtualIp,
        note: Option<&str>,
        inviter: Option<MemberId>,
    ) -> Result<RegisterOutcome, ConfigError> {
        let note = normalize_note(note)?;
        let mut file = self
            .load_file(network_id)?
            .unwrap_or_else(|| MemberFile::empty(network_id));
        if file
            .removals
            .iter()
            .any(|removal| removal.id == member_id.hex())
        {
            return Err(ConfigError::Membership(
                "this member was removed or left the network".into(),
            ));
        }
        if let Some(known) = file.members.iter().find(|m| m.id == member_id.hex()) {
            return Ok(RegisterOutcome::Known(known.clone()));
        }
        if let Some(existing) = file.members.iter().find(|m| m.address == address) {
            return Ok(RegisterOutcome::Conflict {
                claimed: member_id,
                existing: existing.clone(),
            });
        }
        let inviter = inviter.map(|inviter| inviter.hex());
        if file.creator.is_none() {
            // The network is initialized by exactly one member: the first
            // registration is the creator, which has no inviter. A joiner
            // learns the creator from a directory snapshot before it registers
            // itself, so this stays bound to the device that created the
            // network.
            if inviter.is_some() {
                return Err(ConfigError::Membership(
                    "the network creator has no inviter".into(),
                ));
            }
        } else if let Some(inviter) = &inviter {
            if inviter == &member_id.hex() {
                return Err(ConfigError::Parse("a member cannot invite itself".into()));
            }
        } else {
            return Err(ConfigError::Membership(
                "a joining member must name its inviter".into(),
            ));
        }
        let member = Member {
            id: member_id.hex(),
            address,
            note,
            inviter,
        };
        if file.creator.is_none() {
            file.creator = Some(member.id.clone());
        }
        file.members.push(member.clone());
        self.save_file(network_id, &file)?;
        Ok(RegisterOutcome::Registered(member))
    }

    /// Re-identify a known member by fingerprint after a restart.
    pub fn resolve(
        &self,
        network_id: &str,
        member_id: MemberId,
    ) -> Result<Option<Member>, ConfigError> {
        Ok(self
            .load_file(network_id)?
            .and_then(|file| file.members.into_iter().find(|m| m.id == member_id.hex())))
    }

    /// List the members of one network.
    pub fn list(&self, network_id: &str) -> Result<Vec<Member>, ConfigError> {
        Ok(self
            .load_file(network_id)?
            .map(|file| file.members)
            .unwrap_or_default())
    }

    /// Update a member's local note. Identity and address are unchanged.
    pub fn set_note(
        &self,
        network_id: &str,
        member_id: MemberId,
        note: Option<&str>,
    ) -> Result<Member, ConfigError> {
        let note = normalize_note(note)?;
        let mut file = self
            .load_file(network_id)?
            .ok_or_else(|| ConfigError::Parse("unknown network".into()))?;
        let member = {
            let member = file
                .members
                .iter_mut()
                .find(|m| m.id == member_id.hex())
                .ok_or_else(|| ConfigError::Parse("unknown member".into()))?;
            member.note = note;
            member.clone()
        };
        self.save_file(network_id, &file)?;
        Ok(member)
    }

    /// Merge a remote directory snapshot (ticket 18).
    ///
    /// The merge is keyed on the SDK-authenticated member id, never on the
    /// address or a local clock:
    ///
    /// - an entry whose id is already known is idempotent: the existing member
    ///   (and its address) is kept and the incoming address is ignored, so a
    ///   device rename or a replayed/out-of-order snapshot cannot rebuild the
    ///   member;
    /// - an entry whose id was removed or left is refused (ticket 22): the
    ///   tombstone outlives the member so a stale snapshot cannot restore it;
    /// - an unknown id with a free address is registered (the address in the
    ///   snapshot is only the claim; no note is imported);
    /// - an unknown id whose address is already bound to a **different** id is
    ///   refused as a conflict: the existing member is never overwritten by a
    ///   newer message (no clock/IP takeover).
    ///
    /// The whole snapshot is validated before anything is merged, so a
    /// malformed snapshot (duplicate id/address, invalid id, address outside
    /// the fixed `/24`) fails closed and changes nothing.
    pub fn merge_public(
        &self,
        network_id: &str,
        entries: &[PublicMember],
    ) -> Result<DirectoryMergeOutcome, ConfigError> {
        validate_snapshot_entries(entries)?;
        let mut file = self
            .load_file(network_id)?
            .unwrap_or_else(|| MemberFile::empty(network_id));
        let mut outcome = DirectoryMergeOutcome::default();
        merge_entries_into(&mut file, entries, &mut outcome);
        if outcome.registered == 0 {
            return Ok(outcome);
        }
        self.save_file(network_id, &file)?;
        outcome.changed = true;
        Ok(outcome)
    }

    /// Merge a full directory snapshot: member list plus the membership policy
    /// (ticket 22). This is what the actor calls for each roster it receives.
    ///
    /// The policy half is merged with the same first-writer-wins trust model as
    /// the member list:
    ///
    /// - the creator id is learned once and never replaced by a later message;
    /// - removal records are applied (the member is dropped and the tombstone
    ///   kept) and never removed;
    /// - `invite_open` is only taken from a snapshot whose creator matches the
    ///   locally known creator, so a regular member cannot flip the permission
    ///   over the wire.
    pub fn merge_policy(
        &self,
        network_id: &str,
        entries: &[PublicMember],
        policy: &MembershipPolicy,
    ) -> Result<DirectoryMergeOutcome, ConfigError> {
        validate_snapshot_entries(entries)?;
        if let Some(creator) = &policy.creator {
            if !valid_member_id(creator) {
                return Err(ConfigError::Parse("invalid creator id".into()));
            }
        }
        validate_removals(&policy.removals)?;

        let mut file = self
            .load_file(network_id)?
            .unwrap_or_else(|| MemberFile::empty(network_id));
        let mut outcome = DirectoryMergeOutcome::default();

        // Creator: first writer wins. A later snapshot that names a different
        // creator is ignored for the policy half.
        if file.creator.is_none() {
            if let Some(creator) = &policy.creator {
                file.creator = Some(creator.clone());
                outcome.changed = true;
            }
        }

        // Apply removal records: drop the member and keep the tombstone.
        for removal in &policy.removals {
            if file
                .removals
                .iter()
                .any(|existing| existing.id == removal.id)
            {
                continue;
            }
            file.removals.push(removal.clone());
            file.members.retain(|member| member.id != removal.id);
            // A removed member's visibility grants die with it (ticket 42).
            file.shares
                .retain(|grant| grant.subject != removal.id && grant.target != removal.id);
            outcome.removals_applied += 1;
            outcome.changed = true;
        }

        merge_entries_into(&mut file, entries, &mut outcome);
        if outcome.registered > 0 {
            outcome.changed = true;
        }

        // Only the known creator's snapshot may change the invite permission.
        if file.creator.is_some()
            && policy.creator == file.creator
            && policy.invite_open != file.invite_open
        {
            file.invite_open = policy.invite_open;
            outcome.changed = true;
        }

        if !outcome.changed {
            return Ok(outcome);
        }
        self.save_file(network_id, &file)?;
        Ok(outcome)
    }

    /// Merge a directory snapshot received from an authenticated peer
    /// (ticket 18/22/42).
    ///
    /// Unlike [`Self::merge_policy`], which applies a locally trusted policy,
    /// this trusts the *sender* for the policy half: the creator is only bound
    /// when the sender itself claims that id, removals are only applied from
    /// the creator (or a member leaving itself), and `invite_open` is only
    /// changed by the known creator. Unauthorized records never take effect.
    pub fn merge_remote_policy(
        &self,
        network_id: &str,
        sender: Option<MemberId>,
        entries: &[PublicMember],
        policy: &MembershipPolicy,
    ) -> Result<DirectoryMergeOutcome, ConfigError> {
        validate_snapshot_entries(entries)?;
        if let Some(creator) = &policy.creator {
            if !valid_member_id(creator) {
                return Err(ConfigError::Parse("invalid creator id".into()));
            }
        }
        validate_removals(&policy.removals)?;

        let mut file = self
            .load_file(network_id)?
            .unwrap_or_else(|| MemberFile::empty(network_id));
        let mut outcome = DirectoryMergeOutcome::default();
        let sender_hex = sender.map(|id| id.hex());

        // Creator: learned once, and only from the sender that claims that
        // very identity (an unrelated member cannot appoint itself creator).
        if file.creator.is_none() {
            if let Some(creator) = &policy.creator {
                if sender_hex.as_deref() == Some(creator.as_str()) {
                    file.creator = Some(creator.clone());
                    outcome.changed = true;
                }
            }
        }

        // Removals: the known creator may remove anyone; a member may leave
        // itself. Any other sender's removal record is ignored.
        let known_creator = file.creator.clone();
        for removal in &policy.removals {
            let authorized = match sender_hex.as_deref() {
                Some(sender) => {
                    known_creator
                        .as_deref()
                        .is_some_and(|creator| creator == sender)
                        || (removal.kind == RemovalKind::Left && removal.id == sender)
                }
                None => false,
            };
            if !authorized {
                continue;
            }
            if file
                .removals
                .iter()
                .any(|existing| existing.id == removal.id)
            {
                continue;
            }
            file.removals.push(removal.clone());
            file.members.retain(|member| member.id != removal.id);
            file.shares
                .retain(|grant| grant.subject != removal.id && grant.target != removal.id);
            outcome.removals_applied += 1;
            outcome.changed = true;
        }

        merge_entries_into(&mut file, entries, &mut outcome);
        if outcome.registered > 0 {
            outcome.changed = true;
        }

        // Only the known creator's authenticated snapshot may change the
        // invite permission.
        if let (Some(creator), Some(sender)) = (&file.creator, sender_hex.as_deref()) {
            if creator == sender
                && policy.creator.as_deref() == Some(creator.as_str())
                && policy.invite_open != file.invite_open
            {
                file.invite_open = policy.invite_open;
                outcome.changed = true;
            }
        }

        if !outcome.changed {
            return Ok(outcome);
        }
        self.save_file(network_id, &file)?;
        Ok(outcome)
    }

    /// The network creator's authenticated member id, if bound yet.
    pub fn creator(&self, network_id: &str) -> Result<Option<String>, ConfigError> {
        Ok(self
            .load_file(network_id)?
            .map(|file| file.creator)
            .unwrap_or_default())
    }

    /// Whether regular members may invite new members (default open).
    pub fn invite_open(&self, network_id: &str) -> Result<bool, ConfigError> {
        Ok(self
            .load_file(network_id)?
            .map(|file| file.invite_open)
            .unwrap_or(true))
    }

    /// The export-safe membership policy to advertise on the control plane.
    pub fn policy(&self, network_id: &str) -> Result<MembershipPolicy, ConfigError> {
        Ok(self
            .load_file(network_id)?
            .map(|file| MembershipPolicy {
                creator: file.creator,
                invite_open: file.invite_open,
                removals: file.removals,
            })
            .unwrap_or_default())
    }

    /// Whether `member_id` may invite a new member: yes while the permission
    /// is open, and always for the creator.
    pub fn can_invite(&self, network_id: &str, member_id: MemberId) -> Result<bool, ConfigError> {
        let file = self.load_file(network_id)?;
        Ok(file
            .as_ref()
            .map(|file| {
                file.invite_open || file.creator.as_deref() == Some(member_id.hex().as_str())
            })
            .unwrap_or(true))
    }

    /// Open or close the invite permission. Only the creator may change it.
    pub fn set_invite_open(
        &self,
        network_id: &str,
        actor: MemberId,
        open: bool,
    ) -> Result<(), ConfigError> {
        let mut file = self
            .load_file(network_id)?
            .ok_or_else(|| ConfigError::Parse("unknown network".into()))?;
        if file.creator.as_deref() != Some(actor.hex().as_str()) {
            return Err(ConfigError::Membership(
                "only the network creator can change the invite permission".into(),
            ));
        }
        if file.invite_open == open {
            return Ok(());
        }
        file.invite_open = open;
        self.save_file(network_id, &file)
    }

    /// The creator removes a member (ticket 22). No majority is needed; the
    /// removal is a durable tombstone that later snapshots propagate to
    /// members that were offline. The returned record is what the caller
    /// advertises next — it never claims the removal was applied network-wide.
    pub fn remove_member(
        &self,
        network_id: &str,
        actor: MemberId,
        target: MemberId,
    ) -> Result<RemovalRecord, ConfigError> {
        let mut file = self
            .load_file(network_id)?
            .ok_or_else(|| ConfigError::Parse("unknown network".into()))?;
        if file.creator.as_deref() != Some(actor.hex().as_str()) {
            return Err(ConfigError::Membership(
                "only the network creator can remove a member".into(),
            ));
        }
        if file.creator.as_deref() == Some(target.hex().as_str()) {
            return Err(ConfigError::Membership(
                "the creator cannot be removed; transfer or dissolve the network first".into(),
            ));
        }
        drop_member(&mut file, target, RemovalKind::Removed)?;
        self.save_file(network_id, &file)?;
        Ok(RemovalRecord {
            id: target.hex(),
            kind: RemovalKind::Removed,
        })
    }

    /// A member leaves the network voluntarily (ticket 22). The creator cannot
    /// leave this way: the network would be left ownerless, so the creator must
    /// transfer or dissolve it first (ticket 33).
    pub fn leave(&self, network_id: &str, actor: MemberId) -> Result<RemovalRecord, ConfigError> {
        let mut file = self
            .load_file(network_id)?
            .ok_or_else(|| ConfigError::Parse("unknown network".into()))?;
        if file.creator.as_deref() == Some(actor.hex().as_str()) {
            return Err(ConfigError::Membership(
                "the creator cannot leave; transfer or dissolve the network first".into(),
            ));
        }
        drop_member(&mut file, actor, RemovalKind::Left)?;
        self.save_file(network_id, &file)?;
        Ok(RemovalRecord {
            id: actor.hex(),
            kind: RemovalKind::Left,
        })
    }

    /// Whether `actor` may share `subject`'s visibility (ticket 42).
    ///
    /// The sharing right follows the invite chain: `actor` may share exactly
    /// the members it invited. The one exception is the network creator, which
    /// has no inviter and therefore controls its own visibility — an entry that
    /// merely lacks an invite edge never gets that right unless it is the
    /// creator.
    pub fn can_share(
        &self,
        network_id: &str,
        actor: MemberId,
        subject: MemberId,
    ) -> Result<bool, ConfigError> {
        let Some(file) = self.load_file(network_id)? else {
            return Ok(false);
        };
        let Some(subject_member) = file.members.iter().find(|m| m.id == subject.hex()) else {
            return Ok(false);
        };
        Ok(may_share(&file, &actor.hex(), subject_member))
    }

    /// Explicitly grant `subject`'s visibility to `target` (ticket 42).
    ///
    /// Only `subject`'s inviter may author this grant; anyone else is refused
    /// so visibility cannot be widened by a member that did not invite the
    /// device. The grant is durable and idempotent — directory sync never
    /// creates it, only this explicit operation does.
    pub fn share(
        &self,
        network_id: &str,
        actor: MemberId,
        subject: MemberId,
        target: MemberId,
    ) -> Result<ShareGrant, ConfigError> {
        if subject == target {
            return Err(ConfigError::Membership(
                "a member cannot be shared with itself".into(),
            ));
        }
        if actor == target {
            return Err(ConfigError::Membership(
                "sharing is to another member, not to the actor itself".into(),
            ));
        }
        let mut file = self
            .load_file(network_id)?
            .ok_or_else(|| ConfigError::Parse("unknown network".into()))?;
        let known = |id: &str| file.members.iter().any(|member| member.id == id);
        if !known(actor.hex().as_str()) {
            return Err(ConfigError::Membership("unknown actor".into()));
        }
        if !known(subject.hex().as_str()) {
            return Err(ConfigError::Membership("unknown member to share".into()));
        }
        if !known(target.hex().as_str()) {
            return Err(ConfigError::Membership("unknown share target".into()));
        }
        let subject_member = file
            .members
            .iter()
            .find(|member| member.id == subject.hex())
            .expect("subject known");
        if !may_share(&file, &actor.hex(), subject_member) {
            return Err(ConfigError::Membership(
                "only the inviter may share a member's visibility".into(),
            ));
        }
        if file
            .shares
            .iter()
            .any(|grant| grant.subject == subject.hex() && grant.target == target.hex())
        {
            return Ok(ShareGrant {
                subject: subject.hex(),
                target: target.hex(),
            });
        }
        let grant = ShareGrant {
            subject: subject.hex(),
            target: target.hex(),
        };
        file.shares.push(grant.clone());
        self.save_file(network_id, &file)?;
        Ok(grant)
    }

    /// The members visible to `target`, as seen from `self_id` (ticket 42).
    ///
    /// A member is visible to `target` when it is `target` itself, `target`'s
    /// inviter or one of `target`'s own invitees (the direct invite edges), or
    /// when an explicit [`ShareGrant`] names `target`. Everything else — in
    /// particular a member the local device invited but has not shared with
    /// `target` — is withheld, so visibility is never a side effect of a
    /// network-wide directory sync.
    pub fn visible_to(
        &self,
        network_id: &str,
        self_id: MemberId,
        target: MemberId,
    ) -> Result<Vec<PublicMember>, ConfigError> {
        self.visible_to_hex(network_id, &self_id.hex(), &target.hex())
    }

    fn visible_to_hex(
        &self,
        network_id: &str,
        self_id: &str,
        target_id: &str,
    ) -> Result<Vec<PublicMember>, ConfigError> {
        let Some(file) = self.load_file(network_id)? else {
            return Ok(Vec::new());
        };
        let target_inviter = file
            .members
            .iter()
            .find(|member| member.id == target_id)
            .and_then(|member| member.inviter.clone());
        let mut visible = Vec::new();
        for member in &file.members {
            let include = member.id == self_id
                || member.id == target_id
                || Some(member.id.as_str()) == target_inviter.as_deref()
                || member.inviter.as_deref() == Some(target_id)
                || file
                    .shares
                    .iter()
                    .any(|grant| grant.subject == member.id && grant.target == target_id);
            if include {
                visible.push(member.to_public());
            }
        }
        Ok(visible)
    }
}

/// Validate the member half of a snapshot (shared by both merge paths).
fn validate_snapshot_entries(entries: &[PublicMember]) -> Result<(), ConfigError> {
    let mut ids = std::collections::HashSet::new();
    let mut addresses = std::collections::HashSet::new();
    for entry in entries {
        if !valid_member_id(&entry.id) {
            return Err(ConfigError::Parse(
                "invalid member directory entry id".into(),
            ));
        }
        if !address::is_host_address(entry.address) {
            return Err(ConfigError::Parse(
                "invalid member directory address".into(),
            ));
        }
        if !ids.insert(entry.id.as_str()) {
            return Err(ConfigError::Parse(
                "member directory contains a duplicate id".into(),
            ));
        }
        if !addresses.insert(entry.address) {
            return Err(ConfigError::Parse(
                "member directory contains a duplicate address".into(),
            ));
        }
        if let Some(inviter) = &entry.inviter {
            if !valid_member_id(inviter) || inviter == &entry.id {
                return Err(ConfigError::Parse(
                    "invalid member directory entry inviter".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Validate removal records: valid ids and no duplicates.
fn validate_removals(removals: &[RemovalRecord]) -> Result<(), ConfigError> {
    let mut ids = std::collections::HashSet::new();
    for removal in removals {
        if !valid_member_id(&removal.id) || !ids.insert(removal.id.as_str()) {
            return Err(ConfigError::Parse("invalid removal record".into()));
        }
    }
    Ok(())
}

/// Merge member entries into `file`, recording the outcome. Tombstoned ids are
/// refused (they were removed or left) and never rebuilt.
fn merge_entries_into(
    file: &mut MemberFile,
    entries: &[PublicMember],
    outcome: &mut DirectoryMergeOutcome,
) {
    for entry in entries {
        if file.removals.iter().any(|removal| removal.id == entry.id) {
            outcome.refused += 1;
            continue;
        }
        if file.members.iter().any(|member| member.id == entry.id) {
            outcome.known += 1;
            continue;
        }
        if let Some(existing) = file
            .members
            .iter()
            .find(|member| member.address == entry.address)
        {
            outcome.conflicts.push(DirectoryConflict {
                claimed_id: entry.id.clone(),
                claimed_address: entry.address,
                existing_id: existing.id.clone(),
            });
            continue;
        }
        file.members.push(Member {
            id: entry.id.clone(),
            address: entry.address,
            note: None,
            inviter: entry.inviter.clone(),
        });
        outcome.registered += 1;
    }
}

/// Remove `member_id` from the directory and record its tombstone in one
/// in-memory mutation (the caller persists the file atomically).
fn drop_member(
    file: &mut MemberFile,
    member_id: MemberId,
    kind: RemovalKind,
) -> Result<(), ConfigError> {
    let id = member_id.hex();
    if file.removals.iter().any(|removal| removal.id == id) {
        // Idempotent refusal: a replayed removal of an already-removed member
        // is reported the same way a stale identity re-claim is.
        return Err(ConfigError::Membership(
            "this member was already removed or left".into(),
        ));
    }
    let present = file.members.iter().any(|member| member.id == id);
    if !present {
        return Err(ConfigError::Parse("unknown member".into()));
    }
    file.members.retain(|member| member.id != id);
    file.removals.push(RemovalRecord {
        id: id.clone(),
        kind,
    });
    // A removed member's visibility grants die with it (ticket 42).
    file.shares
        .retain(|grant| grant.subject != id && grant.target != id);
    Ok(())
}

/// Outcome of merging a remote directory snapshot into a [`MemberStore`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectoryMergeOutcome {
    /// Whether anything was newly persisted. Callers rebroadcast only when
    /// this is `true`, which is what stops a directory change from looping.
    pub changed: bool,
    /// Members newly registered from the snapshot.
    pub registered: usize,
    /// Snapshot entries that were already known (idempotent no-ops).
    pub known: usize,
    /// Entries refused because their address is bound to another member.
    pub conflicts: Vec<DirectoryConflict>,
    /// Entries refused because their id was removed or left (ticket 22).
    pub refused: usize,
    /// Removal records newly applied (the member was dropped, if present).
    pub removals_applied: usize,
}

/// A directory entry refused because another device already holds the address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryConflict {
    /// The refused device identity.
    pub claimed_id: String,
    /// The address it tried to claim.
    pub claimed_address: VirtualIp,
    /// The device that already holds the address.
    pub existing_id: String,
}

/// Runtime member directory for one network (ticket 18).
///
/// The actor holds one of these per running network and exchanges
/// [`PublicMember`] entries over the authenticated control plane. It is the
/// seam between the identity store (ticket 15) and the control-plane roster:
/// the store keeps the durable identity+address pairs, while this wrapper pins
/// them to the network id of the network being run.
pub struct MemberDirectory {
    store: MemberStore,
    data_dir: PathBuf,
    network_id: String,
}

impl MemberDirectory {
    /// Build a directory for `network_id` under `data_dir` (same layout the
    /// [`crate::network_identity::NetworkStore`] uses: `<data_dir>/members/`).
    pub fn new(data_dir: &Path, network_id: &str) -> Result<Self, ConfigError> {
        if !valid_network_id(network_id) {
            return Err(ConfigError::Parse("invalid network id".into()));
        }
        Ok(Self {
            store: MemberStore::new(data_dir),
            data_dir: data_dir.to_path_buf(),
            network_id: network_id.to_string(),
        })
    }

    /// The data directory that holds this network's member records.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The network this directory belongs to.
    pub fn network_id(&self) -> &str {
        &self.network_id
    }

    /// The export-safe members to advertise on the control plane (no notes).
    ///
    /// This is the unfiltered local view. Ticket 42: the control plane no
    /// longer broadcasts it to every peer; use [`Self::visible_to`] to compute
    /// the per-recipient directory a peer is authorized to see.
    pub fn public_members(&self) -> Result<Vec<PublicMember>, ConfigError> {
        Ok(self
            .store
            .list(&self.network_id)?
            .iter()
            .map(Member::to_public)
            .collect())
    }

    /// Merge a received directory snapshot by stable member identity.
    pub fn merge(&self, entries: &[PublicMember]) -> Result<DirectoryMergeOutcome, ConfigError> {
        self.store.merge_public(&self.network_id, entries)
    }

    /// The export-safe membership policy to advertise on the control plane.
    pub fn policy(&self) -> Result<MembershipPolicy, ConfigError> {
        self.store.policy(&self.network_id)
    }

    /// Merge a received directory snapshot plus its membership policy
    /// (ticket 22): creator, invite permission and removal records.
    pub fn merge_policy(
        &self,
        entries: &[PublicMember],
        policy: &MembershipPolicy,
    ) -> Result<DirectoryMergeOutcome, ConfigError> {
        self.store.merge_policy(&self.network_id, entries, policy)
    }

    /// Merge a remote snapshot trusting the authenticated sender for policy
    /// changes (ticket 18/22/42).
    pub fn merge_remote_policy(
        &self,
        sender: Option<MemberId>,
        entries: &[PublicMember],
        policy: &MembershipPolicy,
    ) -> Result<DirectoryMergeOutcome, ConfigError> {
        self.store
            .merge_remote_policy(&self.network_id, sender, entries, policy)
    }

    /// Register this device in the directory (creator on first boot, joiner
    /// with its inviter). Returns the outcome; a conflict blocks nothing here.
    pub fn register(
        &self,
        member_id: MemberId,
        address: VirtualIp,
        note: Option<&str>,
        inviter: Option<MemberId>,
    ) -> Result<RegisterOutcome, ConfigError> {
        self.store
            .register(&self.network_id, member_id, address, note, inviter)
    }

    /// Re-identify a known member by fingerprint.
    pub fn resolve(&self, member_id: MemberId) -> Result<Option<Member>, ConfigError> {
        self.store.resolve(&self.network_id, member_id)
    }

    /// Close or reopen invites for regular members (ticket 22).
    pub fn set_invite_open(&self, actor: MemberId, open: bool) -> Result<(), ConfigError> {
        self.store.set_invite_open(&self.network_id, actor, open)
    }

    /// Whether a member may invite new members (ticket 22).
    pub fn can_invite(&self, member_id: MemberId) -> Result<bool, ConfigError> {
        self.store.can_invite(&self.network_id, member_id)
    }

    /// Remove a member as the creator (ticket 22).
    pub fn remove_member(
        &self,
        actor: MemberId,
        target: MemberId,
    ) -> Result<RemovalRecord, ConfigError> {
        self.store.remove_member(&self.network_id, actor, target)
    }

    /// Leave the network voluntarily as a regular member (ticket 22).
    pub fn leave(&self, actor: MemberId) -> Result<RemovalRecord, ConfigError> {
        self.store.leave(&self.network_id, actor)
    }

    /// Explicitly grant `subject`'s visibility to `target` (ticket 42).
    pub fn share(
        &self,
        actor: MemberId,
        subject: MemberId,
        target: MemberId,
    ) -> Result<ShareGrant, ConfigError> {
        self.store.share(&self.network_id, actor, subject, target)
    }

    /// Whether `actor` may share `subject`'s visibility (ticket 42).
    pub fn can_share(&self, actor: MemberId, subject: MemberId) -> Result<bool, ConfigError> {
        self.store.can_share(&self.network_id, actor, subject)
    }

    /// The members visible to `target`, as seen from `self_id` (ticket 42).
    ///
    /// This is the per-recipient directory the actor advertises on the control
    /// plane: it replaces the pre-42 `public_members()` "everyone sees
    /// everyone" broadcast, so a member only learns about members whose
    /// visibility its inviter (or the creator) explicitly granted.
    pub fn visible_to(
        &self,
        self_id: MemberId,
        target: MemberId,
    ) -> Result<Vec<PublicMember>, ConfigError> {
        self.store.visible_to(&self.network_id, self_id, target)
    }

    /// The members visible to `target_address`, resolved from `self_address`.
    ///
    /// The actor only knows peers by virtual address at runtime, so this maps
    /// both ends to their member ids through the directory itself before
    /// computing the filtered view. An end that is not a known member yet
    /// yields an empty view: without an identity there is nothing it is
    /// authorized to see.
    pub fn visible_to_address(
        &self,
        self_address: VirtualIp,
        target_address: VirtualIp,
    ) -> Result<Vec<PublicMember>, ConfigError> {
        let members = self.store.list(&self.network_id)?;
        let resolve = |address: VirtualIp| {
            members
                .iter()
                .find(|member| member.address() == address)
                .map(|member| member.id().to_string())
        };
        match (resolve(self_address), resolve(target_address)) {
            (Some(self_id), Some(target_id)) => {
                self.store
                    .visible_to_hex(&self.network_id, &self_id, &target_id)
            }
            _ => Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn fingerprint(byte: u8) -> MemberId {
        MemberId::from_remote_certificate_sha256([byte; 32]).expect("non-zero fingerprint")
    }

    fn public(id: MemberId, address: &str) -> PublicMember {
        PublicMember {
            id: id.hex(),
            address: address.parse().expect("valid test virtual ip"),
            inviter: None,
        }
    }

    fn unique_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-member-dir-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn network_id() -> String {
        // A fixed, valid 32-hex network id; identity is about the members, not
        // about which network id the test uses.
        "ab".repeat(16)
    }

    #[test]
    fn merge_registers_new_members_and_reports_the_change() {
        let dir = unique_dir("register");
        let store = MemberStore::new(&dir);
        let snapshot = vec![
            public(fingerprint(0x01), "10.77.0.2"),
            public(fingerprint(0x02), "10.77.0.3"),
        ];

        let outcome = store
            .merge_public(&network_id(), &snapshot)
            .expect("merge succeeds");

        assert!(outcome.changed);
        assert_eq!(outcome.registered, 2);
        assert_eq!(outcome.known, 0);
        assert!(outcome.conflicts.is_empty());
        assert_eq!(store.list(&network_id()).expect("list").len(), 2);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn merge_is_idempotent_for_a_known_id_regardless_of_order_or_replay() {
        let dir = unique_dir("idempotent");
        let store = MemberStore::new(&dir);
        let network = network_id();
        let first = vec![public(fingerprint(0x0a), "10.77.0.2")];
        let second = vec![
            public(fingerprint(0x0a), "10.77.0.2"),
            public(fingerprint(0x0b), "10.77.0.3"),
        ];
        store.merge_public(&network, &first).expect("first merge");

        // A replayed snapshot that only repeats the known id changes nothing,
        // even though it arrives "again" (duplicate message, not clock/IP).
        let replay = store.merge_public(&network, &first).expect("replay merge");
        assert!(!replay.changed);
        assert_eq!(replay.known, 1);
        assert_eq!(replay.registered, 0);

        // Out-of-order arrival of a second member still converges: the known id
        // is a no-op and only the new member is registered.
        let out_of_order = store.merge_public(&network, &second).expect("second merge");
        assert!(out_of_order.changed);
        assert_eq!(out_of_order.registered, 1);
        assert_eq!(out_of_order.known, 1);

        let members = store.list(&network).expect("list");
        assert_eq!(members.len(), 2);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_foreign_id_claiming_a_bound_address_is_refused_without_overwriting() {
        let dir = unique_dir("conflict");
        let store = MemberStore::new(&dir);
        let network = network_id();
        let owner = fingerprint(0x11);
        store
            .merge_public(&network, &[public(owner, "10.77.0.2")])
            .expect("seed owner");

        // A different device (different fingerprint) claims the same address.
        // It must be refused and the original member kept.
        let outcome = store
            .merge_public(&network, &[public(fingerprint(0x22), "10.77.0.2")])
            .expect("conflict merge");
        assert!(!outcome.changed);
        assert_eq!(outcome.registered, 0);
        assert_eq!(outcome.conflicts.len(), 1);
        assert_eq!(outcome.conflicts[0].claimed_id, fingerprint(0x22).hex());
        assert_eq!(outcome.conflicts[0].existing_id, owner.hex());

        let members = store.list(&network).expect("list");
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].id(), owner.hex());
        assert_eq!(members[0].address().to_string(), "10.77.0.2");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_malformed_snapshot_fails_closed_and_changes_nothing() {
        let dir = unique_dir("malformed");
        let store = MemberStore::new(&dir);
        let network = network_id();
        store
            .merge_public(&network, &[public(fingerprint(0x01), "10.77.0.2")])
            .expect("seed");

        let bad_id = PublicMember {
            id: "zz".to_string(),
            address: "10.77.0.3".parse().unwrap(),
            inviter: None,
        };
        let out_of_subnet = PublicMember {
            id: fingerprint(0x02).hex(),
            address: "10.88.0.3".parse().unwrap(),
            inviter: None,
        };
        let duplicate_id = [
            public(fingerprint(0x03), "10.77.0.4"),
            public(fingerprint(0x03), "10.77.0.5"),
        ];
        let duplicate_address = [
            public(fingerprint(0x04), "10.77.0.6"),
            public(fingerprint(0x05), "10.77.0.6"),
        ];

        for snapshot in [
            &[bad_id][..],
            &[out_of_subnet][..],
            &duplicate_id[..],
            &duplicate_address[..],
        ] {
            assert!(
                store.merge_public(&network, snapshot).is_err(),
                "malformed snapshot must be rejected: {snapshot:?}"
            );
        }
        assert_eq!(
            store.list(&network).expect("list").len(),
            1,
            "a rejected snapshot must not modify the directory"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_public_member_serializes_without_a_note() {
        let value = serde_json::to_value(public(fingerprint(0x0a), "10.77.0.2"))
            .expect("public member serializes");
        assert_eq!(value["id"], fingerprint(0x0a).hex());
        assert_eq!(value["address"], "10.77.0.2");
        assert!(
            value.get("note").is_none(),
            "a note must never be serialized onto the wire: {value}"
        );
    }

    #[test]
    fn member_id_hex_roundtrips_and_rejects_invalid_or_zero_ids() {
        let id = fingerprint(0x0a);
        assert_eq!(MemberId::from_hex(&id.hex()).expect("roundtrip"), id);
        assert!(MemberId::from_hex("").is_err());
        assert!(MemberId::from_hex(&"AB".repeat(32)).is_err());
        assert!(MemberId::from_hex(&"00".repeat(32)).is_err());
        assert!(MemberId::from_hex(&"0a".repeat(31)).is_err());
    }

    #[test]
    fn member_directory_is_scoped_to_its_network() {
        let dir = unique_dir("scope");
        let network = network_id();
        let directory = MemberDirectory::new(&dir, &network).expect("build directory");
        assert_eq!(directory.network_id(), network);
        assert!(directory.public_members().expect("list").is_empty());

        let outcome = directory
            .merge(&[public(fingerprint(0x0a), "10.77.0.2")])
            .expect("merge");
        assert!(outcome.changed);
        assert_eq!(
            directory.public_members().expect("list"),
            vec![public(fingerprint(0x0a), "10.77.0.2")]
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn member_directory_rejects_an_invalid_network_id() {
        let dir = unique_dir("invalid-network");
        assert!(MemberDirectory::new(&dir, "not-hex").is_err());
        std::fs::remove_dir_all(dir).ok();
    }
}
