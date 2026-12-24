//! Sequential virtual-address allocation and address-book merging
//! (ticket 020, SPEC §8.1 and §9.3).
//!
//! The address book is this node's virtual IP plus every configured peer. A
//! new peer normally receives the highest last octet plus one, starting at
//! `.2`; allocations are monotonic and never reuse an address that an offline
//! node still owns. `.0` and `.255` are never allocated because
//! [`VirtualIp`](crate::config::VirtualIp) rejects them, and `.254` is the last
//! joinable address, so a full book reports exhaustion.

use std::net::Ipv4Addr;

use crate::config::{NetworkConfig, PeerConfig, VirtualIp};
use crate::error::ConfigError;

/// Highest last octet that may be assigned to a peer.
const LAST_JOINABLE_OCTET: u8 = 254;

/// First last octet for sequential allocation.
const FIRST_JOINABLE_OCTET: u8 = 2;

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

/// Allocate the next sequential address: the highest address-book last octet
/// plus one, starting at `.2`.
///
/// Addresses are never reused, so a removed or offline peer keeps its slot.
/// `.254` is the last joinable address; once it is in the book this returns
/// [`ConfigError::AddressExhausted`].
pub fn next_address(config: &NetworkConfig) -> Result<VirtualIp, ConfigError> {
    next_address_with_reserved(config, &[])
}

/// Allocate the next sequential address while treating `reserved` as
/// temporarily occupied (ticket 027).
///
/// Reservations are session state rather than configured peers, but two
/// concurrent invitations must still receive distinct addresses. Allocation
/// therefore takes the maximum over the configured address book and the live
/// reservations before adding one. Reserved addresses do not persist.
pub fn next_address_with_reserved(
    config: &NetworkConfig,
    reserved: &[VirtualIp],
) -> Result<VirtualIp, ConfigError> {
    let highest = address_book(config)
        .into_iter()
        .chain(reserved.iter().copied())
        .map(|ip| ip.get().octets()[3])
        .max()
        .unwrap_or(1);
    if highest >= LAST_JOINABLE_OCTET {
        return Err(ConfigError::AddressExhausted);
    }
    let mut octets = config.virtual_ip.get().octets();
    octets[3] = (highest + 1).max(FIRST_JOINABLE_OCTET);
    Ok(VirtualIp::new(Ipv4Addr::from(octets))
        .expect("sequential allocation always yields a host address"))
}

pub(crate) fn first_free_host(
    local: VirtualIp,
    reserved: &[VirtualIp],
) -> Result<VirtualIp, ConfigError> {
    (crate::address::FIRST_JOINABLE_OCTET..=LAST_JOINABLE_OCTET)
        .filter_map(crate::address::from_last_octet)
        .find(|ip| *ip != local && !reserved.contains(ip))
        .ok_or(ConfigError::AddressExhausted)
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
    fn allocation_starts_at_two_and_increments_monotonically() {
        let mut config = config("10.77.0.1", &[]);
        assert_eq!(next_address(&config).unwrap(), ip("10.77.0.2"));

        merge_peers(&mut config, &[ip("10.77.0.2")]).unwrap();
        assert_eq!(next_address(&config).unwrap(), ip("10.77.0.3"));

        merge_peers(&mut config, &[ip("10.77.0.3")]).unwrap();
        assert_eq!(next_address(&config).unwrap(), ip("10.77.0.4"));
    }

    #[test]
    fn allocation_never_reuses_a_hole_left_by_an_offline_peer() {
        // `.3` was allocated earlier and is currently offline, so the book is
        // `.1`, `.2`, `.4`; the next address is `.5`, never `.3`.
        let config = config("10.77.0.1", &["10.77.0.2", "10.77.0.4"]);
        assert_eq!(next_address(&config).unwrap(), ip("10.77.0.5"));
    }

    #[test]
    fn allocation_reports_exhaustion_after_254() {
        let config = config("10.77.0.1", &["10.77.0.2", "10.77.0.254"]);
        assert_eq!(next_address(&config), Err(ConfigError::AddressExhausted));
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
    fn a_reserved_254_exhausts_allocation() {
        let config = config("10.77.0.1", &["10.77.0.2"]);
        assert_eq!(
            next_address_with_reserved(&config, &[ip("10.77.0.254")]),
            Err(ConfigError::AddressExhausted)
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
