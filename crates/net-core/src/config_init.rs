//! First-run configuration generation for the interactive CLI (ticket 013).
//!
//! The interactive frontend asks for a role and, for a joiner, the short
//! config-stage join credential (ticket 030). The policy that turns those
//! answers into a validated [`NetworkConfig`] lives here so future frontends
//! share it instead of re-implementing the defaults, the `/24` address
//! derivation or the roster import rules.

use std::net::Ipv4Addr;

use tracing::warn;

use crate::config::{NetworkConfig, PeerConfig, VirtualIp};
use crate::credential::JoinCredential;
use crate::error::{ConfigError, PairingError};
use crate::pairing::decode_envelope;

/// Default network name written by first-run initialization.
pub const DEFAULT_NETWORK_NAME: &str = "p2p";
/// Default TUN interface name written by first-run initialization.
pub const DEFAULT_TUN_NAME: &str = "p2pnet0";
/// Default TUN MTU written by first-run initialization.
pub const DEFAULT_MTU: u16 = 1160;
/// v0.1 always uses a /24 virtual network.
pub const DEFAULT_PREFIX_LEN: u8 = 24;
/// Default virtual IP for the INVITE creator.
pub const DEFAULT_CREATOR_IP: &str = "10.77.0.1";
/// Default virtual IP for the INVITE joiner.
pub const DEFAULT_JOINER_IP: &str = "10.77.0.2";

/// Role chosen during first-run initialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitRole {
    /// This side generates the INVITE and waits for a REPLY.
    Creator,
    /// This side pastes the creator's INVITE and generates a REPLY.
    Joiner,
}

/// Error from turning an [`InitRole`] or an INVITE into a config.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigInitError {
    /// The pasted INVITE could not be decoded as a `p2pnet1` envelope.
    #[error("invalid pairing text: {0}")]
    InvalidInvite(#[from] PairingError),
    /// The generated config failed the SPEC §8.3 validation rules.
    #[error("configuration error: {0}")]
    InvalidConfig(#[from] ConfigError),
    /// The address supplied by the inviter is not a joinable address.
    #[error("invalid join address: {0}")]
    InvalidAddress(String),
}

/// Validate a legacy manual join without a credential.
///
/// v0.1 is fixed to `10.77.0.0/24`; joinable addresses are `.2`–`.254`
/// in this mode. `.0`/`.255` are already rejected by
/// [`VirtualIp`](crate::config::VirtualIp), so this only has to reject the
/// wrong subnet and `.1`.
pub fn validate_join_address(address: VirtualIp) -> Result<(), ConfigInitError> {
    let octets = address.get().octets();
    if octets[..3] != [10, 77, 0] {
        return Err(ConfigInitError::InvalidAddress(format!(
            "{address} 不在 10.77.0.0/24 子网内"
        )));
    }
    if !(2..=254).contains(&octets[3]) {
        return Err(ConfigInitError::InvalidAddress(format!(
            "{address} 不是可加入地址（.2–.254）"
        )));
    }
    Ok(())
}

/// Joining-side config from the address the inviter handed out.
///
/// Ticket 026: `config init` only registers the local address and an empty
/// address book. The full roster is imported later from the INVITE when the
/// user runs the menu `join` action (SPEC §11.1).
pub fn config_for_joiner_address(address: VirtualIp) -> Result<NetworkConfig, ConfigInitError> {
    validate_join_address(address)?;
    let config = config_with_peers(address, Vec::new());
    config.validate()?;
    Ok(config)
}

/// Build the joining side's validated config from a short join credential.
///
/// The credential already passed [`JoinCredential::validate`], so this only
/// maps its last octets onto full virtual IPs: `assigned` becomes this
/// node's address and the roster, minus this node, becomes the peer table.
/// The credential text itself is never stored (SPEC §9.7).
pub fn config_for_credential(
    credential: &JoinCredential,
) -> Result<NetworkConfig, ConfigInitError> {
    let self_ip = credential.assigned();
    let mut peers: Vec<VirtualIp> = Vec::with_capacity(credential.roster().len());
    for peer in credential.roster() {
        if *peer == self_ip || peers.contains(peer) {
            continue;
        }
        peers.push(*peer);
    }
    let config = config_with_peers(self_ip, peers);
    config.validate()?;
    Ok(config)
}

/// Initial config for the INVITE creator: `.1` with no peers yet.
///
/// Ticket 020 removes the pre-filled `.2`: the first invite allocates the
/// joiner's address from the address book and persists it (SPEC §8.1).
pub fn config_for_creator() -> NetworkConfig {
    config_with_peers(default_ip(DEFAULT_CREATOR_IP), Vec::new())
}

pub fn config_for_creator_at(address: VirtualIp) -> Result<NetworkConfig, ConfigInitError> {
    if !crate::address::is_host_address(address) {
        return Err(ConfigInitError::InvalidAddress(format!(
            "{address} 不在 10.77.0.0/24 子网内"
        )));
    }
    Ok(config_with_peers(address, Vec::new()))
}

/// Build the joining side's validated config from the creator's INVITE.
///
/// A v2 INVITE supplies the address the creator assigned (`assigned_ip`) and
/// the creator's address book (`roster`); this side uses the assigned address
/// directly and takes the roster, minus itself, as its peer list. A legacy
/// INVITE (no v2 fields) falls back to the old `creator ± 1` rule and peers
/// with the creator only. The INVITE text itself is not returned and callers
/// must keep it only in memory (SPEC §9.1 forbids writing pairing text to
/// disk).
pub fn config_for_invite(invite: &str) -> Result<NetworkConfig, ConfigInitError> {
    let envelope = decode_envelope(invite)?;
    envelope.validate()?;
    let (self_ip, roster) = match (envelope.assigned_ip, envelope.roster) {
        (Some(assigned), Some(roster)) => (assigned, roster),
        (None, None) => {
            warn!(
                event = "legacy_invite",
                category = "pairing",
                "legacy INVITE without assigned_ip/roster; deriving the joiner address"
            );
            (derive_self_ip(envelope.ip), vec![envelope.ip])
        }
        (None, Some(_)) => {
            // Ticket 034: the connection-stage INVITE no longer names a
            // configuration address, so it cannot bootstrap a config. The
            // config stage uses the short `p2pjoin1:` credential instead.
            return Err(ConfigInitError::InvalidInvite(PairingError::InvalidText(
                "连接阶段 INVITE 不含本机配置地址；请在 config init 粘贴 p2pjoin1: 短入网凭证"
                    .to_string(),
            )));
        }
        (Some(_), None) => {
            // `envelope.validate()` already rejected this shape.
            return Err(ConfigInitError::InvalidInvite(PairingError::InvalidText(
                "INVITE 的 assigned_ip 缺少 roster".to_string(),
            )));
        }
    };
    let mut peers: Vec<VirtualIp> = Vec::with_capacity(roster.len());
    for peer in roster {
        if peer == self_ip || peers.contains(&peer) {
            continue;
        }
        peers.push(peer);
    }
    let config = config_with_peers(self_ip, peers);
    config.validate()?;
    Ok(config)
}

/// Pick the joining side's address inside the same /24 by stepping the last
/// octet of the creator's address. `.1` yields the default `.2`; otherwise
/// step up (and down at `.254`), never producing `.0` or `.255`.
pub fn derive_self_ip(peer: VirtualIp) -> VirtualIp {
    let mut octets = peer.get().octets();
    let last = octets[3];
    // `VirtualIp` guarantees `1..=254`, so both branches stay host addresses.
    octets[3] = if last < 254 { last + 1 } else { last - 1 };
    VirtualIp::new(Ipv4Addr::from(octets)).expect("derived address is a host address")
}

fn default_ip(text: &str) -> VirtualIp {
    text.parse()
        .expect("built-in default is a valid virtual host address")
}

fn config_with_peers(self_ip: VirtualIp, peers: Vec<VirtualIp>) -> NetworkConfig {
    NetworkConfig {
        name: DEFAULT_NETWORK_NAME.to_string(),
        virtual_ip: self_ip,
        prefix_len: DEFAULT_PREFIX_LEN,
        mtu: DEFAULT_MTU,
        tun_name: DEFAULT_TUN_NAME.to_string(),
        peers: peers
            .into_iter()
            .map(|virtual_ip| PeerConfig {
                virtual_ip,
                label: None,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::{decode_envelope, encode_invite_v2, encode_pairing_text};

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    #[test]
    fn join_derives_the_free_neighbour() {
        assert_eq!(derive_self_ip(ip("10.77.0.1")), ip("10.77.0.2"));
        assert_eq!(derive_self_ip(ip("10.77.0.2")), ip("10.77.0.3"));
        assert_eq!(derive_self_ip(ip("10.77.0.254")), ip("10.77.0.253"));
    }

    #[test]
    fn derive_self_ip_handles_last_octet_boundaries() {
        for (peer, expected) in [
            ("10.77.0.1", "10.77.0.2"),
            ("10.77.0.2", "10.77.0.3"),
            ("10.77.0.253", "10.77.0.254"),
            ("10.77.0.254", "10.77.0.253"),
        ] {
            let peer = ip(peer);
            let derived = derive_self_ip(peer);
            assert_eq!(derived, ip(expected), "derived from {peer}");
            assert!(derived.is_same_subnet(peer), "must stay in the same /24");
            assert_ne!(derived, peer, "must pick a different host");
            assert!(
                !matches!(derived.get().octets()[3], 0 | 255),
                "never the network or broadcast address"
            );
        }
    }

    #[test]
    fn joiner_address_config_accepts_only_2_through_254() {
        for last in [2u8, 3, 100, 253, 254] {
            let address = ip(&format!("10.77.0.{last}"));
            let config = config_for_joiner_address(address).expect("joinable address");
            assert_eq!(config.virtual_ip, address);
            assert!(config.peers.is_empty(), "config init writes no peers");
            config.validate().expect("joiner config validates");
        }
        for address in ["10.77.0.1", "10.88.0.2", "10.77.1.2"] {
            let error = config_for_joiner_address(ip(address)).unwrap_err();
            assert!(
                matches!(error, ConfigInitError::InvalidAddress(_)),
                "{address}: {error}"
            );
        }
    }

    #[test]
    fn credential_config_writes_the_assigned_address_and_deduplicated_roster() {
        use crate::credential::{JoinCredential, JoinNonce};

        let credential = JoinCredential::new(
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.3")],
            JoinNonce::from_bytes([5; 8]),
        )
        .expect("valid credential");

        let config = config_for_credential(&credential).expect("credential config");

        assert_eq!(config.virtual_ip, ip("10.77.0.3"));
        let peers: Vec<VirtualIp> = config.peers.iter().map(|peer| peer.virtual_ip).collect();
        assert_eq!(peers, vec![ip("10.77.0.1"), ip("10.77.0.2")]);
        assert!(
            !peers.contains(&config.virtual_ip),
            "a node must never list itself as a peer"
        );
        config.validate().expect("credential config validates");
    }

    #[test]
    fn a_synced_non_creator_can_invite_the_next_member() {
        // A (.1) invited B (.2); B imported A's roster and is now `.2`.
        let b = config_with_peers(ip("10.77.0.2"), vec![ip("10.77.0.1")]);
        let assigned = crate::roster::next_address(&b).expect("next address");
        assert_eq!(assigned, ip("10.77.0.3"), "B allocates .3, not .2");

        // B's INVITE carries its own address, C's assigned address and every
        // known member (including offline A).
        let mut book = crate::roster::address_book(&b);
        book.push(assigned);
        let invite = encode_invite_v2("sdk-invite", b.virtual_ip, assigned, &book);
        let envelope = decode_envelope(&invite).expect("valid invite");
        assert_eq!(envelope.ip, ip("10.77.0.2"));
        assert_eq!(envelope.assigned_ip, Some(ip("10.77.0.3")));
        assert_eq!(envelope.roster, Some(book.clone()));

        // C imports the roster minus itself.
        let c = config_for_invite(&invite).expect("C joins from B's invite");
        assert_eq!(c.virtual_ip, ip("10.77.0.3"));
        let peers: Vec<VirtualIp> = c.peers.iter().map(|peer| peer.virtual_ip).collect();
        assert_eq!(peers, vec![ip("10.77.0.2"), ip("10.77.0.1")]);
        c.validate().expect("C config validates");
        assert_eq!(envelope.assigned_ip, Some(assigned));
    }

    #[test]
    fn creator_config_contains_only_the_creator() {
        // Ticket 020: the creator no longer pre-fills `.2`; the first invite
        // allocates and persists the joiner's address.
        let config = config_for_creator();
        assert_eq!(config.virtual_ip, ip(DEFAULT_CREATOR_IP));
        assert!(config.peers.is_empty());
        assert_eq!(config.prefix_len, 24);
        assert_eq!(config.mtu, DEFAULT_MTU);
        assert_eq!(config.tun_name, DEFAULT_TUN_NAME);
        config.validate().expect("creator config validates");
    }

    #[test]
    fn joiner_config_reads_the_invite_ip() {
        let invite = encode_pairing_text("sdk-invite", ip("10.77.0.1"));
        let config = config_for_invite(&invite).expect("joiner init");
        assert_eq!(config.virtual_ip, ip("10.77.0.2"));
        assert_eq!(config.peers.len(), 1);
        assert_eq!(config.peers[0].virtual_ip, ip("10.77.0.1"));
        config.validate().expect("joiner config validates");
    }

    #[test]
    fn joiner_config_reads_v2_assigned_ip_and_roster() {
        let invite = encode_invite_v2(
            "sdk-invite",
            ip("10.77.0.1"),
            ip("10.77.0.4"),
            &[ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.4")],
        );
        let config = config_for_invite(&invite).expect("joiner init from v2");
        assert_eq!(config.virtual_ip, ip("10.77.0.4"));
        // The roster becomes the peer list with this node's own address
        // removed; the creator and earlier joiners are kept.
        let peers: Vec<VirtualIp> = config.peers.iter().map(|peer| peer.virtual_ip).collect();
        assert_eq!(peers, vec![ip("10.77.0.1"), ip("10.77.0.2")]);
        config.validate().expect("v2 joiner config validates");
    }

    #[test]
    fn joiner_config_rejects_duplicate_roster_entries() {
        let invite = encode_invite_v2(
            "sdk-invite",
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            &[ip("10.77.0.1"), ip("10.77.0.1"), ip("10.77.0.3")],
        );
        let err = config_for_invite(&invite).unwrap_err();
        assert!(matches!(err, ConfigInitError::InvalidInvite(_)), "{err}");
    }

    #[test]
    fn invalid_invite_is_rejected() {
        for invite in ["definitely-not-an-invite", "p2pnet1:not base64!!"] {
            let err = config_for_invite(invite).unwrap_err();
            assert!(
                matches!(err, ConfigInitError::InvalidInvite(_)),
                "unexpected error for {invite:?}: {err}"
            );
        }
        assert!(matches!(
            config_for_invite("").unwrap_err(),
            ConfigInitError::InvalidInvite(_)
        ));
    }

    #[test]
    fn generated_configs_enforce_self_duplicate_and_subnet_rules() {
        let self_peer = config_with_peers(ip("10.77.0.1"), vec![ip("10.77.0.1")]);
        assert!(matches!(
            self_peer.validate(),
            Err(ConfigError::PeerIsSelf(addr)) if addr == ip("10.77.0.1").get()
        ));

        let duplicate = config_with_peers(ip("10.77.0.5"), vec![ip("10.77.0.2"), ip("10.77.0.2")]);
        assert!(matches!(
            duplicate.validate(),
            Err(ConfigError::DuplicatePeer(addr)) if addr == ip("10.77.0.2").get()
        ));

        let outside = config_with_peers(ip("10.77.0.1"), vec![ip("10.88.0.2")]);
        assert!(matches!(
            outside.validate(),
            Err(ConfigError::PeerNotInSubnet(addr)) if addr == ip("10.88.0.2").get()
        ));
    }

    #[test]
    fn generated_config_has_defaults_and_peer() {
        let config = config_with_peers(ip("10.77.0.2"), vec![ip("10.77.0.1")]);
        assert_eq!(config.virtual_ip, ip("10.77.0.2"));
        assert_eq!(config.prefix_len, 24);
        assert_eq!(config.mtu, 1160);
        assert_eq!(config.tun_name, "p2pnet0");
        assert_eq!(config.peers.len(), 1);
        assert_eq!(config.peers[0].virtual_ip, ip("10.77.0.1"));
        config.validate().expect("generated config validates");
    }

    #[test]
    fn default_two_node_roles_are_consistent() {
        let creator = config_for_creator();
        let joiner = config_with_peers(
            derive_self_ip(ip(DEFAULT_CREATOR_IP)),
            vec![ip(DEFAULT_CREATOR_IP)],
        );
        assert_eq!(joiner.virtual_ip, ip(DEFAULT_JOINER_IP));
        assert!(creator.peers.is_empty(), "creator starts with no peers");
        assert_eq!(joiner.peers.len(), 1);
        assert_eq!(joiner.peers[0].virtual_ip, creator.virtual_ip);
        creator.validate().expect("creator config");
        joiner.validate().expect("joiner config");
    }
}
