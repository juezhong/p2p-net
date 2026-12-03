//! Hidden `--self-test-tun` implementation (ticket 054, SPEC §18.5.4).
//!
//! The test opens the Wintun provider, configures address/MTU/route, injects an
//! ICMP echo request from a probe address into the adapter, waits for the
//! Windows stack's echo reply on the receive ring, drops the handle, and checks
//! that the adapter is gone. Exit codes are stable (see [`crate::EXIT_TUN`],
//! [`crate::EXIT_PACKET`], [`crate::EXIT_CLEANUP`]).
//!
//! The packet builder and reply classifier are pure and unit-tested on Linux.
//! The Windows driver path is **not** exercised by CI and is explicitly
//! unverified until the §18.11 real-machine acceptance.

// The pure helpers are only reachable from `run_windows` (cfg(windows)) and
// from their unit tests. On a plain Linux binary build they are intentionally
// unused rather than deleted, so the tests keep exercising them.
#![cfg_attr(not(any(windows, test)), allow(dead_code))]

use std::net::Ipv4Addr;
use std::path::Path;
use std::process::ExitCode;

use net_core::packet::parse_ipv4;
use net_core::tun::wintun_policy::VIRTUAL_SUBNET_NETWORK;
use net_core::tun::wintun_policy::WINTUN_DLL_FILENAME;

/// ICMP echo request type.
const ICMP_ECHO_REQUEST: u8 = 8;
/// ICMP echo reply type.
const ICMP_ECHO_REPLY: u8 = 0;
/// ICMP protocol number inside IPv4.
const IPPROTO_ICMP: u8 = 1;

/// Run the self-test. On non-Windows hosts the Wintun backend does not exist,
/// so the command fails with the stable TUN exit code instead of pretending.
pub fn run(config_path: &Path) -> ExitCode {
    #[cfg(windows)]
    {
        run_windows(config_path)
    }
    #[cfg(not(windows))]
    {
        eprintln!(
            "net-engine: --self-test-tun requires Windows and a signed {}; \
             the Linux host has no Wintun backend",
            WINTUN_DLL_FILENAME
        );
        let _ = config_path;
        ExitCode::from(crate::EXIT_TUN)
    }
}

/// Probe source address used for the injected echo request: `.254`, or `.253`
/// when the node itself owns `.254`.
pub fn probe_source(our_ip: Ipv4Addr) -> Ipv4Addr {
    let last = if our_ip.octets()[3] == 254 { 253 } else { 254 };
    Ipv4Addr::new(
        VIRTUAL_SUBNET_NETWORK.octets()[0],
        VIRTUAL_SUBNET_NETWORK.octets()[1],
        VIRTUAL_SUBNET_NETWORK.octets()[2],
        last,
    )
}

/// Build a complete IPv4 ICMP echo request.
///
/// Pure so the packet shape and both checksums are tested without a driver.
pub fn build_icmp_echo_request(
    source: Ipv4Addr,
    destination: Ipv4Addr,
    identifier: u16,
    sequence: u16,
    payload: &[u8],
) -> Vec<u8> {
    let icmp_len = 8 + payload.len();
    let total_len = 20 + icmp_len;
    let mut packet = vec![0u8; total_len];

    packet[0] = 0x45; // IPv4, 5-word header
    packet[1] = 0; // DSCP/ECN
    packet[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    packet[4..6].copy_from_slice(&identifier.to_be_bytes()); // IP identification
    packet[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // DF
    packet[8] = 64; // TTL
    packet[9] = IPPROTO_ICMP;
    packet[12..16].copy_from_slice(&source.octets());
    packet[16..20].copy_from_slice(&destination.octets());
    let header_checksum = internet_checksum(&packet[..20]);
    packet[10..12].copy_from_slice(&header_checksum.to_be_bytes());

    packet[20] = ICMP_ECHO_REQUEST;
    packet[21] = 0;
    packet[24..26].copy_from_slice(&identifier.to_be_bytes());
    packet[26..28].copy_from_slice(&sequence.to_be_bytes());
    packet[28..].copy_from_slice(payload);
    let icmp_checksum = internet_checksum(&packet[20..]);
    packet[22..24].copy_from_slice(&icmp_checksum.to_be_bytes());

    packet
}

/// Whether `packet` is an ICMP echo reply from `expected_source` to
/// `expected_destination`.
pub fn is_echo_reply(
    packet: &[u8],
    expected_source: Ipv4Addr,
    expected_destination: Ipv4Addr,
) -> bool {
    let Ok(header) = parse_ipv4(packet) else {
        return false;
    };
    if header.protocol != IPPROTO_ICMP
        || header.source != expected_source
        || header.destination != expected_destination
    {
        return false;
    }
    let icmp_start = header.header_len;
    packet
        .get(icmp_start)
        .is_some_and(|kind| *kind == ICMP_ECHO_REPLY)
}

/// One's-complement Internet checksum (RFC 1071).
fn internet_checksum(bytes: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut chunks = bytes.chunks_exact(2);
    for chunk in &mut chunks {
        sum += u32::from(u16::from_be_bytes([chunk[0], chunk[1]]));
    }
    if let [last] = chunks.remainder() {
        sum += u32::from(u16::from_be_bytes([*last, 0]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(windows)]
fn run_windows(config_path: &Path) -> ExitCode {
    use std::time::Duration;

    use net_core::config::load_config;
    use net_core::embedded::TunProvider;
    use net_core::tun::wintun_policy::VIRTUAL_SUBNET_PREFIX_LEN;
    use net_core::tun::WintunProvider;

    let config = match load_config(config_path) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("net-engine: failed to load config: {error}");
            return ExitCode::from(crate::EXIT_USAGE);
        }
    };

    let provider = match WintunProvider::from_current_exe() {
        Ok(provider) => provider,
        Err(error) => {
            eprintln!(
                "net-engine: failed to locate {}: {error}",
                WINTUN_DLL_FILENAME
            );
            return ExitCode::from(crate::EXIT_TUN);
        }
    };

    let handle = match provider.open(&config) {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("net-engine: TUN setup failed: {error}");
            return ExitCode::from(crate::EXIT_TUN);
        }
    };

    let our_ip = config.virtual_ip.get();
    let probe_ip = probe_source(our_ip);
    let request = build_icmp_echo_request(probe_ip, our_ip, 0x504e, 1, b"p2p-net self test");

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("net-engine: failed to start runtime: {error}");
            return ExitCode::from(crate::EXIT_TUN);
        }
    };

    let round_trip = runtime.block_on(async move {
        let mut source = handle.source;
        let sink = handle.sink;
        if let Err(error) = sink.write_packet(&request).await {
            return Err(format!("write failed: {error}"));
        }
        match tokio::time::timeout(Duration::from_secs(3), source.read_packet()).await {
            Ok(Ok(reply)) if is_echo_reply(&reply, our_ip, probe_ip) => Ok(()),
            Ok(Ok(_unexpected)) => Err("received a packet that is not our echo reply".to_string()),
            Ok(Err(error)) => Err(format!("read failed: {error}")),
            Err(_) => Err("timed out waiting for the echo reply".to_string()),
        }
    });
    // The handle halves are dropped at the end of the async block, so cleanup
    // (route, session, adapter) has run by the time `block_on` returns.

    if let Err(message) = round_trip {
        eprintln!("net-engine: packet self-test failed: {message}");
        return ExitCode::from(crate::EXIT_PACKET);
    }

    match provider.adapter_exists(&config) {
        Ok(false) => {
            println!(
                "net-engine: TUN self-test passed (10.77.0.0/{}, MTU {})",
                VIRTUAL_SUBNET_PREFIX_LEN, config.mtu
            );
            ExitCode::SUCCESS
        }
        Ok(true) => {
            eprintln!("net-engine: adapter {} survived cleanup", config.tun_name);
            ExitCode::from(crate::EXIT_CLEANUP)
        }
        Err(error) => {
            eprintln!("net-engine: could not verify adapter cleanup: {error}");
            ExitCode::from(crate::EXIT_CLEANUP)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checksum_is_valid(bytes: &[u8]) -> bool {
        internet_checksum(bytes) == 0
    }

    #[test]
    fn echo_request_has_valid_ipv4_and_icmp_checksums() {
        let packet = build_icmp_echo_request(
            Ipv4Addr::new(10, 77, 0, 254),
            Ipv4Addr::new(10, 77, 0, 1),
            0x504e,
            7,
            b"hello",
        );
        let header = parse_ipv4(&packet).expect("valid IPv4");
        assert_eq!(header.protocol, IPPROTO_ICMP);
        assert_eq!(header.source, Ipv4Addr::new(10, 77, 0, 254));
        assert_eq!(header.destination, Ipv4Addr::new(10, 77, 0, 1));
        assert_eq!(header.total_len, packet.len());
        assert!(checksum_is_valid(&packet[..20]), "IPv4 checksum");
        assert!(checksum_is_valid(&packet[20..]), "ICMP checksum");
        assert_eq!(packet[20], ICMP_ECHO_REQUEST);
        assert_eq!(
            u16::from_be_bytes([packet[24], packet[25]]),
            0x504e,
            "identifier"
        );
    }

    #[test]
    fn echo_reply_classifier_checks_addresses_and_type() {
        let our_ip = Ipv4Addr::new(10, 77, 0, 1);
        let probe = Ipv4Addr::new(10, 77, 0, 254);
        let mut reply = build_icmp_echo_request(our_ip, probe, 1, 1, b"p2p");
        reply[20] = ICMP_ECHO_REPLY;
        reply[22..24].copy_from_slice(&0u16.to_be_bytes());
        let checksum = internet_checksum(&reply[20..]);
        reply[22..24].copy_from_slice(&checksum.to_be_bytes());

        assert!(is_echo_reply(&reply, our_ip, probe));
        assert!(!is_echo_reply(&reply, probe, our_ip), "wrong direction");
        let request = build_icmp_echo_request(probe, our_ip, 1, 1, b"p2p");
        assert!(
            !is_echo_reply(&request, our_ip, probe),
            "request is not reply"
        );
        assert!(!is_echo_reply(&[0u8; 8], our_ip, probe), "short packet");
    }

    #[test]
    fn probe_source_avoids_the_node_address() {
        assert_eq!(
            probe_source(Ipv4Addr::new(10, 77, 0, 1)),
            Ipv4Addr::new(10, 77, 0, 254)
        );
        assert_eq!(
            probe_source(Ipv4Addr::new(10, 77, 0, 254)),
            Ipv4Addr::new(10, 77, 0, 253)
        );
    }
}
