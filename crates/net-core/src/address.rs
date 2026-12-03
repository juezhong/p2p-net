//! Shared v0.1 virtual-address and roster invariants.
//!
//! The fixed `10.77.0.0/24` network, the joinable octet range, the nonce length
//! and the roster checks are used by both the config-stage short
//! credential/receipt (ticket 030) and the persisted reservation store
//! (ticket 033). Keeping one implementation here prevents the two parsers from
//! drifting apart.

use std::net::Ipv4Addr;

use crate::config::VirtualIp;

/// Fixed `/24` prefix of the v0.1 virtual network (SPEC §8.1).
pub const VIRTUAL_PREFIX: [u8; 3] = [10, 77, 0];
/// Length of every config-stage nonce in bytes.
pub const NONCE_LEN: usize = 8;
/// First last octet that may be assigned to a joiner (`.1` is the creator).
pub const FIRST_JOINABLE_OCTET: u8 = 2;
/// Last last octet that may be assigned to a joiner.
pub const LAST_JOINABLE_OCTET: u8 = 254;

/// Last octet when `ip` is a host in the fixed `/24`, otherwise `None`.
pub fn last_octet(ip: VirtualIp) -> Option<u8> {
    let octets = ip.get().octets();
    (octets[..3] == VIRTUAL_PREFIX).then_some(octets[3])
}

/// Build an address from a last octet inside the fixed `/24`.
pub fn from_last_octet(last: u8) -> Option<VirtualIp> {
    VirtualIp::new(Ipv4Addr::new(
        VIRTUAL_PREFIX[0],
        VIRTUAL_PREFIX[1],
        VIRTUAL_PREFIX[2],
        last,
    ))
    .ok()
}

/// Whether `ip` is a host address in the fixed `/24`.
pub fn is_host_address(ip: VirtualIp) -> bool {
    last_octet(ip).is_some()
}

/// Whether `ip` can be assigned to a joiner (`.2`–`.254`).
pub fn is_joinable_address(ip: VirtualIp) -> bool {
    last_octet(ip).is_some_and(|last| (FIRST_JOINABLE_OCTET..=LAST_JOINABLE_OCTET).contains(&last))
}

/// Shared roster validation failure.
///
/// The credential and reservation modules map this to their own error types so
/// callers still see credential-specific or reservation-file-specific errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RosterError {
    /// More than `max` entries were supplied.
    TooMany {
        /// Number of entries seen.
        len: usize,
        /// Configured maximum.
        max: usize,
    },
    /// The same address appeared twice.
    Duplicate(VirtualIp),
    /// An entry was outside the fixed `10.77.0.0/24` network.
    OutsideNetwork(VirtualIp),
    /// The inviter itself was missing.
    MissingInviter,
    /// The assigned address was missing.
    MissingAssigned,
}

/// Validate a roster shared by credentials and reservation broadcasts.
///
/// The roster must be de-duplicated, every entry must be a host in the fixed
/// `/24`, and it must contain both `inviter` and `assigned`. Empty rosters are
/// accepted here; callers that require at least one entry enforce that
/// separately.
pub fn validate_roster(
    roster: &[VirtualIp],
    inviter: VirtualIp,
    assigned: VirtualIp,
    max_entries: usize,
) -> Result<(), RosterError> {
    if roster.len() > max_entries {
        return Err(RosterError::TooMany {
            len: roster.len(),
            max: max_entries,
        });
    }
    let mut seen: Vec<VirtualIp> = Vec::with_capacity(roster.len());
    for member in roster {
        if !is_host_address(*member) {
            return Err(RosterError::OutsideNetwork(*member));
        }
        if seen.contains(member) {
            return Err(RosterError::Duplicate(*member));
        }
        seen.push(*member);
    }
    if !seen.contains(&inviter) {
        return Err(RosterError::MissingInviter);
    }
    if !seen.contains(&assigned) {
        return Err(RosterError::MissingAssigned);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test virtual ip")
    }

    #[test]
    fn host_and_joinable_ranges_are_shared() {
        assert!(is_host_address(ip("10.77.0.1")));
        assert!(!is_host_address(ip("10.88.0.1")));
        assert!(is_joinable_address(ip("10.77.0.2")));
        assert!(is_joinable_address(ip("10.77.0.254")));
        assert!(!is_joinable_address(ip("10.77.0.1")));
        assert_eq!(last_octet(ip("10.77.0.7")), Some(7));
        assert_eq!(from_last_octet(3), Some(ip("10.77.0.3")));
    }

    #[test]
    fn roster_requires_deduped_hosts_including_inviter_and_assigned() {
        let inviter = ip("10.77.0.1");
        let assigned = ip("10.77.0.3");
        assert_eq!(
            validate_roster(&[inviter, ip("10.77.0.2"), assigned], inviter, assigned, 9),
            Ok(())
        );
        assert_eq!(
            validate_roster(&[inviter, inviter, assigned], inviter, assigned, 9),
            Err(RosterError::Duplicate(inviter))
        );
        assert_eq!(
            validate_roster(&[inviter, ip("10.88.0.2"), assigned], inviter, assigned, 9),
            Err(RosterError::OutsideNetwork(ip("10.88.0.2")))
        );
        assert_eq!(
            validate_roster(&[ip("10.77.0.2"), assigned], inviter, assigned, 9),
            Err(RosterError::MissingInviter)
        );
        assert_eq!(
            validate_roster(&[inviter, ip("10.77.0.2")], inviter, assigned, 9),
            Err(RosterError::MissingAssigned)
        );
        assert_eq!(
            validate_roster(&[inviter, assigned], inviter, assigned, 1),
            Err(RosterError::TooMany { len: 2, max: 1 })
        );
    }
}
