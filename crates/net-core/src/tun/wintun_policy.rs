//! Platform-neutral Wintun policy (SPEC §18.5.2/§18.5.3, ticket 054).
//!
//! Everything in this module is pure data and string/byte arithmetic. It is
//! compiled on every platform so the parts of the Windows lifecycle that do not
//! call Win32 (GUID derivation, route decisions, DLL hash parsing, ownership
//! scoping) are covered by ordinary Linux/CI unit tests.
//!
//! The Win32 calls themselves live in [`super::windows`], which is only
//! compiled for `cfg(windows)`. Nothing here may grow an OS dependency.

use std::net::Ipv4Addr;

/// File name of the official AMD64 Wintun DLL shipped next to the engine.
pub const WINTUN_DLL_FILENAME: &str = "wintun.dll";

/// SHA256 of the official `wintun-0.14.1.zip` release archive
/// (<https://www.wintun.net/builds/wintun-0.14.1.zip>, SPEC §18.5.1).
///
/// The packaging step verifies this archive before extracting the AMD64 DLL;
/// it is intentionally separate from [`WINTUN_DLL_SHA256_HEX`].
pub const WINTUN_ZIP_SHA256_HEX: &str =
    "07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51";

/// SHA256 of the AMD64 `wintun.dll` extracted from the official 0.14.1 ZIP.
///
/// The runtime check compares the installed file against this value; the same
/// value is the build/packaging contract. Do not change it without updating
/// the packaging verification.
pub const WINTUN_DLL_SHA256_HEX: &str =
    "e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce";

/// Fixed tunnel type written into every adapter we create (SPEC §18.5.2).
pub const WINTUN_TUNNEL_TYPE: &str = "P2PNet";

/// Wintun session ring capacity (SPEC §18.5.4).
pub const WINTUN_RING_CAPACITY: u32 = 0x40_0000;

/// v0.1/v0.2 virtual networks are always /24 (SPEC §8.1).
pub const VIRTUAL_SUBNET_PREFIX_LEN: u8 = 24;

/// The only virtual network v0.2 creates a route for (SPEC §18.5.3).
pub const VIRTUAL_SUBNET_NETWORK: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 0);

/// Fixed UUID namespace for deriving adapter GUIDs from `tun_name`.
///
/// This value is frozen: changing it changes every user's NLA identity and
/// must never happen after the first release.
pub const WINTUN_ADAPTER_NAMESPACE: [u8; 16] = [
    0x8a, 0x5f, 0x1c, 0x2e, 0x3b, 0x4d, 0x4e, 0x6f, 0x9a, 0x7b, 0xc1, 0xd2, 0xe3, 0xf4, 0x05, 0x16,
];

/// Derive the deterministic adapter GUID (UUIDv5, RFC 4122) for `tun_name`.
///
/// The GUID is independent of `network.name` and stable across restarts, which
/// keeps the Windows Network Location Awareness profile stable (SPEC §18.5.2).
pub fn derive_adapter_guid(tun_name: &str) -> u128 {
    use sha1::{Digest, Sha1};

    let mut hasher = Sha1::new();
    hasher.update(WINTUN_ADAPTER_NAMESPACE);
    hasher.update(tun_name.as_bytes());
    let digest = hasher.finalize();

    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // RFC 4122: version 5 (SHA-1 name-based) and the variant bits.
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    u128::from_be_bytes(bytes)
}

/// Whether an opened/created adapter is the one this config owns.
///
/// Scope is name plus deterministic GUID. Everything else is somebody else's
/// Wintun adapter (WireGuard, Tailscale, ...) and must never be deleted or
/// renamed (SPEC §18.5.2).
pub fn is_our_adapter(
    actual_name: &str,
    expected_name: &str,
    actual_guid: u128,
    expected_guid: u128,
) -> bool {
    actual_name == expected_name && actual_guid == expected_guid
}

/// Device description Wintun derives for adapters this product creates.
///
/// Wintun builds the description as `<TunnelType> Tunnel`, so our frozen
/// [`WINTUN_TUNNEL_TYPE`] yields `"P2PNet Tunnel"`. WireGuard and Tailscale
/// adapters carry their own descriptions, which is what lets `--cleanup`
/// refuse to touch them (SPEC §18.8.5).
pub const P2PNET_ADAPTER_DESCRIPTION: &str = "P2PNet Tunnel";

/// What the uninstaller should do with the shared Wintun driver package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverCleanup {
    /// No other Wintun adapters exist, so the driver package can be removed.
    RemoveDriver,
    /// Other Wintun adapters still exist; keep the driver for them.
    KeepSharedDriver {
        /// Number of Wintun devices that are not p2p-net's.
        other_adapters: usize,
    },
}

/// Decide whether `--cleanup` may uninstall the shared Wintun driver.
///
/// Only a system with no other Wintun adapters (WireGuard, Tailscale, ...) is
/// safe: the driver is shared, and this product must never remove it out from
/// under another user (SPEC §18.8.5 step 3–4).
pub fn driver_cleanup_decision(other_wintun_adapters: usize) -> DriverCleanup {
    if other_wintun_adapters == 0 {
        DriverCleanup::RemoveDriver
    } else {
        DriverCleanup::KeepSharedDriver {
            other_adapters: other_wintun_adapters,
        }
    }
}

/// Count Wintun devices that are not p2p-net's adapter.
pub fn count_other_wintun_devices(guids: impl IntoIterator<Item = u128>, our_guid: u128) -> usize {
    guids.into_iter().filter(|guid| *guid != our_guid).count()
}

/// Whether an enumerated Wintun device is p2p-net's own adapter.
///
/// Cleanup identity is the deterministic GUID plus the frozen tunnel
/// description; a GUID-only match with someone else's tunnel type is left
/// untouched (SPEC §18.5.2/§18.8.5).
pub fn is_our_cleanup_device(actual_guid: u128, expected_guid: u128, description: &str) -> bool {
    actual_guid == expected_guid && description == P2PNET_ADAPTER_DESCRIPTION
}

/// Parse the GUID out of a Wintun device instance id.
///
/// Windows 8+ uses `SWD\WINTUN\{guid}` and Windows 7 uses
/// `ROOT\WINTUN\{guid}`; only the braced GUID matters here. Malformed ids
/// return `None` so callers can fail conservatively.
pub fn parse_wintun_instance_guid(instance_id: &str) -> Option<u128> {
    let start = instance_id.rfind('{')?;
    let rest = instance_id.get(start + 1..)?;
    let end = rest.find('}')?;
    parse_hyphenated_guid(&rest[..end])
}

fn parse_hyphenated_guid(text: &str) -> Option<u128> {
    const GROUP_LENGTHS: [usize; 5] = [8, 4, 4, 4, 12];
    let parts: Vec<&str> = text.split('-').collect();
    if parts.len() != GROUP_LENGTHS.len() {
        return None;
    }
    let mut value = 0u128;
    for (part, expected_len) in parts.iter().zip(GROUP_LENGTHS) {
        if part.len() != expected_len {
            return None;
        }
        for byte in part.bytes() {
            value = (value << 4) | u128::from(hex_value(byte)?);
        }
    }
    Some(value)
}

/// Whether `ip` belongs to the supported `10.77.0.0/24` virtual network.
pub fn is_in_virtual_subnet(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[..3] == VIRTUAL_SUBNET_NETWORK.octets()[..3]
}

/// What to do when `CreateIpForwardEntry2` says the route already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingRoute {
    /// The existing route points at our adapter with NextHop `0.0.0.0`.
    Reuse,
    /// The existing route points somewhere else; do not overwrite it.
    Conflict,
}

/// Classify an existing `10.77.0.0/24` route (SPEC §18.5.3 step 3).
pub fn existing_route_disposition(same_interface: bool, next_hop: Ipv4Addr) -> ExistingRoute {
    if same_interface && next_hop.is_unspecified() {
        ExistingRoute::Reuse
    } else {
        ExistingRoute::Conflict
    }
}

/// Decode the expected 32-byte SHA256 from its lowercase hex form.
///
/// Returns `None` for any input that is not exactly 64 hex digits.
pub fn decode_sha256_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, chunk) in text.as_bytes().chunks_exact(2).enumerate() {
        let high = hex_value(chunk[0])?;
        let low = hex_value(chunk[1])?;
        out[index] = (high << 4) | low;
    }
    Some(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected values computed independently with Python's `uuid.uuid5`
    /// using the frozen namespace above.
    const NAMESPACE_TEXT: &str = "8a5f1c2e-3b4d-4e6f-9a7b-c1d2e3f40516";

    #[test]
    fn adapter_guid_is_deterministic_uuid_v5() {
        let first = derive_adapter_guid("p2pnet0");
        assert_eq!(first, derive_adapter_guid("p2pnet0"));
        assert_eq!(first, 0x6c92_f85f_efaa_5036_b3dd_921b_c3f3_70d8);
        assert_eq!(
            derive_adapter_guid("p2pnet1"),
            0xfbdc_7ecd_3536_59d9_b01b_6ae3_a1b2_7b2e
        );
        assert_ne!(first, derive_adapter_guid("p2pnet1"));
    }

    #[test]
    fn adapter_guid_sets_version_and_variant_bits() {
        let bytes = derive_adapter_guid("p2pnet0").to_be_bytes();
        assert_eq!(bytes[6] >> 4, 5, "UUID version must be 5");
        assert_eq!(bytes[8] >> 6, 0b10, "RFC 4122 variant bits");
    }

    #[test]
    fn namespace_constant_matches_documented_uuid() {
        assert_eq!(&WINTUN_ADAPTER_NAMESPACE[..4], &[0x8a, 0x5f, 0x1c, 0x2e]);
        assert_eq!(&WINTUN_ADAPTER_NAMESPACE[4..6], &[0x3b, 0x4d]);
        assert_eq!(&WINTUN_ADAPTER_NAMESPACE[6..8], &[0x4e, 0x6f]);
        assert!(NAMESPACE_TEXT.starts_with("8a5f1c2e-3b4d-4e6f-"));
    }

    #[test]
    fn only_name_and_guid_match_means_ours() {
        let guid = derive_adapter_guid("p2pnet0");
        assert!(is_our_adapter("p2pnet0", "p2pnet0", guid, guid));
        assert!(!is_our_adapter("p2pnet0 1", "p2pnet0", guid, guid));
        assert!(!is_our_adapter("p2pnet0", "p2pnet0", guid ^ 1, guid));
        assert!(!is_our_adapter("WireGuard", "p2pnet0", guid, guid));
    }

    #[test]
    fn virtual_subnet_is_exactly_10_77_0_0_slash_24() {
        assert!(is_in_virtual_subnet(Ipv4Addr::new(10, 77, 0, 1)));
        assert!(is_in_virtual_subnet(Ipv4Addr::new(10, 77, 0, 254)));
        assert!(!is_in_virtual_subnet(Ipv4Addr::new(10, 77, 1, 1)));
        assert!(!is_in_virtual_subnet(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(VIRTUAL_SUBNET_PREFIX_LEN, 24);
        assert_eq!(VIRTUAL_SUBNET_NETWORK, Ipv4Addr::new(10, 77, 0, 0));
    }

    #[test]
    fn existing_route_is_reused_only_when_ours_and_on_link() {
        let on_link = Ipv4Addr::UNSPECIFIED;
        assert_eq!(
            existing_route_disposition(true, on_link),
            ExistingRoute::Reuse
        );
        assert_eq!(
            existing_route_disposition(false, on_link),
            ExistingRoute::Conflict
        );
        assert_eq!(
            existing_route_disposition(true, Ipv4Addr::new(10, 77, 0, 1)),
            ExistingRoute::Conflict
        );
    }

    #[test]
    fn expected_hash_decodes_and_rejects_bad_input() {
        let bytes = decode_sha256_hex(WINTUN_DLL_SHA256_HEX).expect("known hash decodes");
        assert_eq!(bytes.len(), 32);
        // Official wintun-0.14.1.zip -> wintun/bin/amd64/wintun.dll
        assert_eq!(&bytes[..4], &[0xe5, 0xda, 0x84, 0x47]);
        assert_eq!(&bytes[28..], &[0x22, 0x0d, 0xaf, 0xce]);
        assert!(decode_sha256_hex("").is_none());
        assert!(decode_sha256_hex("00").is_none());
        assert!(decode_sha256_hex(&"g".repeat(64)).is_none());
        assert!(decode_sha256_hex(&"0".repeat(63)).is_none());
        assert!(decode_sha256_hex(&"0".repeat(65)).is_none());
    }

    #[test]
    fn packaging_zip_hash_is_not_the_dll_hash() {
        // The packaging step verifies the official release ZIP; the runtime
        // verifies the extracted DLL. They are different files, so the
        // constants must never be confused (ticket 054 regression).
        let zip = decode_sha256_hex(WINTUN_ZIP_SHA256_HEX).expect("zip hash decodes");
        let dll = decode_sha256_hex(WINTUN_DLL_SHA256_HEX).expect("dll hash decodes");
        assert_ne!(zip, dll);
        assert_eq!(&zip[..4], &[0x07, 0xc2, 0x56, 0x18]);
    }

    // -- ticket 062: uninstall cleanup policy ------------------------------

    #[test]
    fn cleanup_removes_the_driver_only_when_no_other_adapters_remain() {
        assert_eq!(driver_cleanup_decision(0), DriverCleanup::RemoveDriver);
        assert_eq!(
            driver_cleanup_decision(1),
            DriverCleanup::KeepSharedDriver { other_adapters: 1 }
        );
        assert_eq!(
            driver_cleanup_decision(3),
            DriverCleanup::KeepSharedDriver { other_adapters: 3 }
        );
    }

    #[test]
    fn cleanup_counts_every_wintun_device_except_ours() {
        let ours = derive_adapter_guid("p2pnet0");
        let other_a = derive_adapter_guid("wg0");
        let other_b = derive_adapter_guid("tailscale0");
        assert_eq!(count_other_wintun_devices([], ours), 0);
        assert_eq!(count_other_wintun_devices([ours], ours), 0);
        assert_eq!(count_other_wintun_devices([ours, other_a], ours), 1);
        assert_eq!(
            count_other_wintun_devices([ours, other_a, other_b, other_a], ours),
            3
        );
    }

    #[test]
    fn cleanup_parses_swd_wintun_instance_guids() {
        let expected = derive_adapter_guid("p2pnet0");
        // Wintun's SWD instance id contains the requested GUID in braces.
        assert_eq!(
            parse_wintun_instance_guid("SWD\\WINTUN\\{6C92F85F-EFAA-5036-B3DD-921BC3F370D8}"),
            Some(expected)
        );
        assert_eq!(
            parse_wintun_instance_guid("swd\\wintun\\{6c92f85f-efaa-5036-b3dd-921bc3f370d8}"),
            Some(expected)
        );
        // Win7's ROOT enumerator uses the same suffix shape.
        assert_eq!(
            parse_wintun_instance_guid("ROOT\\WINTUN\\{6C92F85F-EFAA-5036-B3DD-921BC3F370D8}"),
            Some(expected)
        );
    }

    #[test]
    fn cleanup_rejects_malformed_instance_ids() {
        for bad in [
            "",
            "SWD\\WINTUN\\",
            "SWD\\WINTUN\\{6C92F85F}",
            "SWD\\WINTUN\\6C92F85F-EFAA-5036-B3DD-921BC3F370D8",
            "SWD\\WINTUN\\{6C92F85F-EFAA-5036-B3DD-921BC3F370DZ}",
            "SWD\\WINTUN\\{6C92F85F-EFAA-5036-B3DD-921BC3F370D88}",
        ] {
            assert_eq!(parse_wintun_instance_guid(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn cleanup_identity_requires_guid_and_p2pnet_tunnel_description() {
        let expected = derive_adapter_guid("p2pnet0");
        assert!(is_our_cleanup_device(
            expected,
            expected,
            P2PNET_ADAPTER_DESCRIPTION
        ));
        assert!(!is_our_cleanup_device(
            expected ^ 1,
            expected,
            P2PNET_ADAPTER_DESCRIPTION
        ));
        // A Wintun adapter belonging to WireGuard/Tailscale has its own
        // tunnel description and must never be removed by our cleanup.
        assert!(!is_our_cleanup_device(
            expected,
            expected,
            "WireGuard Tunnel"
        ));
        assert!(!is_our_cleanup_device(expected, expected, ""));
    }

    #[test]
    fn p2pnet_description_matches_the_frozen_tunnel_type() {
        // Wintun derives the device description as "<TunnelType> Tunnel".
        assert_eq!(
            P2PNET_ADAPTER_DESCRIPTION,
            format!("{WINTUN_TUNNEL_TYPE} Tunnel")
        );
    }
}
