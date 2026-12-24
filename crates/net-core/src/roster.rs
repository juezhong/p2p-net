//! Lowest available virtual-address allocation and address-book merging
//! (ticket 020, SPEC §8.1 and §9.3).

use crate::address;
use crate::config::{NetworkConfig, PeerConfig, VirtualIp};
use crate::error::ConfigError;

/// This node's address book: its own virtual IP followed by every configured
/// peer, without duplicates and in configuration order.
pub fn address_book(config: &NetworkConfig) -> Vec<VirtualIp> {
    let mut book = Vec::with_capacity(config.peers.len() + 1);
    book.push(config.virtual_ip);
    for peer in &config.peers {
        if !book.contains(&peer.virtual_ip) {
            book.push(peer.virtual_ip);
        }
    }
    book
}

/// Lowest available address without explicit creator privileges.
pub fn next_address(config: &NetworkConfig) -> Result<VirtualIp, ConfigError> {
    next_address_with_reserved(config, &[])
}

/// Skip all configured members (including offline ones) and reservations.
pub fn next_address_with_reserved(
    config: &NetworkConfig,
    reserved: &[VirtualIp],
) -> Result<VirtualIp, ConfigError> {
    available_addresses(config, reserved, false)
        .next()
        .ok_or(ConfigError::AddressExhausted)
}

pub(crate) fn available_addresses<'a>(
    config: &NetworkConfig,
    reserved: &'a [VirtualIp],
    initial_creator: bool,
) -> impl Iterator<Item = VirtualIp> + 'a {
    let first = if initial_creator && config.peers.is_empty() {
        address::FIRST_JOINABLE_OCTET
    } else {
        2
    };
    let members = address_book(config);
    (first..=address::LAST_JOINABLE_OCTET)
        .filter_map(address::from_last_octet)
        .filter(move |ip| !members.contains(ip) && !reserved.contains(ip))
}

/// Merge `candidates` into `config.peers`.
///
/// Self and duplicates are ignored (idempotent), a peer outside the local /24
/// is rejected, and more than eight peers is rejected before anything is
/// written. All-or-nothing: on error `config` is left unchanged.
pub fn merge_peers(
    config: &mut NetworkConfig,
    candidates: &[VirtualIp],
) -> Result<(), ConfigError> {
    let mut merged = config.clone();
    for &candidate in candidates {
        if candidate == merged.virtual_ip {
            continue;
        }
        if !merged.virtual_ip.is_same_subnet(candidate) {
            return Err(ConfigError::PeerNotInSubnet(candidate.get()));
        }
        if merged.peers.iter().any(|peer| peer.virtual_ip == candidate) {
            continue;
        }
        merged.peers.push(PeerConfig {
            virtual_ip: candidate,
            label: None,
        });
    }
    merged.validate()?;
    *config = merged;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PeerConfig;
    use crate::error::ConfigError;

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test virtual ip")
    }

    fn config(self_ip: &str, peers: &[&str]) -> NetworkConfig {
        NetworkConfig {
            name: "roster-test".to_string(),
            virtual_ip: ip(self_ip),
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2ptest0".to_string(),
            peers: peers
                .iter()
                .map(|peer| PeerConfig {
                    virtual_ip: ip(peer),
                    label: None,
                })
                .collect(),
        }
    }

    #[test]
    fn contiguous_legacy_book_still_starts_at_two() {
        let mut config = config("10.77.0.1", &[]);
        assert_eq!(next_address(&config).unwrap(), ip("10.77.0.2"));

        merge_peers(&mut config, &[ip("10.77.0.2")]).unwrap();
        assert_eq!(next_address(&config).unwrap(), ip("10.77.0.3"));

        merge_peers(&mut config, &[ip("10.77.0.3")]).unwrap();
        assert_eq!(next_address(&config).unwrap(), ip("10.77.0.4"));
    }

    #[test]
    fn allocation_fills_a_hole_but_never_replaces_a_configured_offline_peer() {
        let config = config("10.77.0.1", &["10.77.0.2", "10.77.0.4"]);
        assert_eq!(next_address(&config).unwrap(), ip("10.77.0.3"));
        assert_eq!(
            next_address_with_reserved(&config, &[ip("10.77.0.3")]),
            Ok(ip("10.77.0.5"))
        );
    }

    #[test]
    fn allocation_reports_exhaustion_only_when_every_candidate_is_used() {
        let config = config("10.77.0.1", &["10.77.0.2", "10.77.0.254"]);
        assert_eq!(next_address(&config), Ok(ip("10.77.0.3")));
        let reserved: Vec<_> = (3..254)
            .filter_map(crate::address::from_last_octet)
            .collect();
        assert_eq!(
            next_address_with_reserved(&config, &reserved),
            Err(ConfigError::AddressExhausted)
        );
    }

    #[test]
    fn allocation_skips_temporary_reservations() {
        let config = config("10.77.0.1", &[]);
        assert_eq!(
            next_address_with_reserved(&config, &[ip("10.77.0.2")]),
            Ok(ip("10.77.0.3"))
        );
        assert_eq!(
            next_address_with_reserved(&config, &[ip("10.77.0.2"), ip("10.77.0.3")]),
            Ok(ip("10.77.0.4"))
        );
    }

    #[test]
    fn a_reserved_254_does_not_hide_lower_addresses() {
        let config = config("10.77.0.1", &["10.77.0.2"]);
        assert_eq!(
            next_address_with_reserved(&config, &[ip("10.77.0.254")]),
            Ok(ip("10.77.0.3"))
        );
    }

    #[test]
    fn address_book_deduplicates_the_local_address_and_peers() {
        let config = config("10.77.0.2", &["10.77.0.1", "10.77.0.2"]);
        assert_eq!(
            address_book(&config),
            vec![ip("10.77.0.2"), ip("10.77.0.1")]
        );
    }

    #[test]
    fn merging_ignores_self_and_is_idempotent() {
        let mut config = config("10.77.0.1", &[]);
        merge_peers(&mut config, &[ip("10.77.0.1")]).unwrap();
        assert!(config.peers.is_empty());

        merge_peers(&mut config, &[ip("10.77.0.2"), ip("10.77.0.2")]).unwrap();
        assert_eq!(config.peers.len(), 1);
        merge_peers(&mut config, &[ip("10.77.0.2")]).unwrap();
        assert_eq!(config.peers.len(), 1);
    }

    #[test]
    fn merging_rejects_a_peer_outside_the_subnet() {
        let mut config = config("10.77.0.1", &[]);
        assert_eq!(
            merge_peers(&mut config, &[ip("10.88.0.2")]),
            Err(ConfigError::PeerNotInSubnet("10.88.0.2".parse().unwrap()))
        );
        assert!(config.peers.is_empty(), "memory must be unchanged");
    }

    #[test]
    fn merging_rejects_more_than_eight_peers_without_partial_updates() {
        let mut config = config("10.77.0.1", &[]);
        let nine: Vec<VirtualIp> = (2..=10)
            .map(|last| ip(&format!("10.77.0.{last}")))
            .collect();
        assert_eq!(
            merge_peers(&mut config, &nine),
            Err(ConfigError::TooManyPeers(9))
        );
        assert!(config.peers.is_empty(), "memory must be unchanged");
    }
}
