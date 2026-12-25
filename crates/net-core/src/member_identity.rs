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

    /// Lowercase hex encoding of the fingerprint (64 characters).
    pub fn hex(&self) -> String {
        hex_lower(&self.0)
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

    /// Export-safe view for directory sync: identity and address only.
    ///
    /// The local note is deliberately absent so a note can never leak to
    /// another member (SPEC §18.13/§18.14 "个人备注仅本机可见").
    pub fn to_public(&self) -> PublicMember {
        PublicMember {
            id: self.id.clone(),
            address: self.address,
        }
    }
}

/// Export-safe member view (no local note).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicMember {
    pub id: String,
    pub address: VirtualIp,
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
}

impl MemberFile {
    fn empty(network_id: &str) -> Self {
        Self {
            version: VERSION,
            network_id: network_id.to_string(),
            members: Vec::new(),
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
    pub fn register(
        &self,
        network_id: &str,
        member_id: MemberId,
        address: VirtualIp,
        note: Option<&str>,
    ) -> Result<RegisterOutcome, ConfigError> {
        let note = normalize_note(note)?;
        let mut file = self
            .load_file(network_id)?
            .unwrap_or_else(|| MemberFile::empty(network_id));
        if let Some(known) = file.members.iter().find(|m| m.id == member_id.hex()) {
            return Ok(RegisterOutcome::Known(known.clone()));
        }
        if let Some(existing) = file.members.iter().find(|m| m.address == address) {
            return Ok(RegisterOutcome::Conflict {
                claimed: member_id,
                existing: existing.clone(),
            });
        }
        let member = Member {
            id: member_id.hex(),
            address,
            note,
        };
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
}
