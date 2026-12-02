//! First-run configuration generation for the interactive CLI (ticket 013).
//!
//! The interactive frontend only asks for a role and, for a joiner, an INVITE.
//! The policy that turns those answers into a validated [`NetworkConfig`] lives
//! here so future frontends share it instead of re-implementing the defaults,
//! the `/24` address derivation or the INVITE decoding rules.

use std::net::Ipv4Addr;

use crate::config::{NetworkConfig, PeerConfig, VirtualIp};
use crate::error::{ConfigError, PairingError};
use crate::pairing::decode_pairing_text;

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
}

/// Default two-node config for the INVITE creator: `.1` with peer `.2`.
pub fn config_for_creator() -> NetworkConfig {
    config_with_peers(
        default_ip(DEFAULT_CREATOR_IP),
        vec![default_ip(DEFAULT_JOINER_IP)],
    )
}

/// Build the joining side's validated config from the creator's INVITE.
///
/// The INVITE envelope supplies the creator's virtual IP; this side derives a
/// free host address in the same /24. The INVITE text itself is not returned
/// and callers must keep it only in memory (SPEC §9.1 forbids writing pairing
/// text to disk).
pub fn config_for_invite(invite: &str) -> Result<NetworkConfig, ConfigInitError> {
    let (_, remote_ip) = decode_pairing_text(invite)?;
    let config = config_with_peers(derive_self_ip(remote_ip), vec![remote_ip]);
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
    use crate::pairing::encode_pairing_text;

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
    fn creator_config_uses_the_default_pair() {
        let config = config_for_creator();
        assert_eq!(config.virtual_ip, ip(DEFAULT_CREATOR_IP));
        assert_eq!(config.peers.len(), 1);
        assert_eq!(config.peers[0].virtual_ip, ip(DEFAULT_JOINER_IP));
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
        assert!(creator
            .peers
            .iter()
            .any(|peer| peer.virtual_ip == joiner.virtual_ip));
        creator.validate().expect("creator config");
        joiner.validate().expect("joiner config");
    }
}
