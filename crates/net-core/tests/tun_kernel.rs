//! Real-kernel TUN lifecycle test (SPEC §12.1).
//!
//! Unprivileged test runs cannot create TUN interfaces, so the test re-execs
//! itself inside `unshare -Urn --map-root-user` where the process is root in a
//! fresh user+network namespace. When the host forbids unprivileged user
//! namespaces (or `unshare`/`ip` is missing) the test prints an explicit SKIP
//! reason instead of pretending to pass. SPEC §12.1 requires this.

#![cfg(target_os = "linux")]

use std::env;
use std::net::UdpSocket;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use net_core::config::NetworkConfig;
use net_core::tun::{self, TunDevice};

/// Set in the re-exec'd child so it runs the real test body.
const IN_NETNS: &str = "P2PNET_TEST_IN_NETNS";
/// Name of this test as libtest knows it, for `--exact`.
const TEST_NAME: &str = "tun_lifecycle_in_userns";
const TUN_NAME: &str = "p2ptest0";

#[test]
fn tun_lifecycle_in_userns() {
    if env::var_os(IN_NETNS).is_some() {
        run_inside_namespace();
    } else {
        reexec_inside_namespace();
    }
}

/// Re-exec this test binary through `unshare` and fail if the child fails.
fn reexec_inside_namespace() {
    match Command::new("unshare").arg("--version").output() {
        Ok(_) => {}
        Err(err) => {
            eprintln!("SKIP kernel TUN test: `unshare` is unavailable: {err}");
            return;
        }
    }

    // Probe first so a denied user namespace is reported as a skip, not as a
    // mysterious test failure.
    match Command::new("unshare")
        .args(["-Urn", "--map-root-user", "--", "true"])
        .output()
    {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            eprintln!(
                "SKIP kernel TUN test: unprivileged user namespaces are denied: {}",
                stderr_trim(&output)
            );
            return;
        }
        Err(err) => {
            eprintln!("SKIP kernel TUN test: cannot run `unshare`: {err}");
            return;
        }
    }

    let exe = env::current_exe().expect("current test executable");
    let exe = exe.to_str().expect("test executable path is UTF-8");
    eprintln!("kernel TUN test: re-executing inside `unshare -Urn --map-root-user`");
    let status = Command::new("unshare")
        .args(["-Urn", "--map-root-user", exe])
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
        .env(IN_NETNS, "1")
        .status()
        .expect("failed to re-exec the test inside a user namespace");
    assert!(
        status.success(),
        "kernel TUN test failed inside the user namespace ({status})"
    );
}

/// Runs in the child: perform the actual lifecycle assertions.
fn run_inside_namespace() {
    if !Path::new("/dev/net/tun").exists() {
        eprintln!("SKIP kernel TUN test: /dev/net/tun is missing");
        return;
    }
    if Command::new("ip").arg("-V").output().is_err() {
        eprintln!("SKIP kernel TUN test: `ip` is unavailable");
        return;
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    runtime.block_on(exercise_tun());
}

async fn exercise_tun() {
    let config = NetworkConfig {
        name: "kernel-test".to_string(),
        virtual_ip: "10.77.0.1".parse().expect("valid virtual ip"),
        prefix_len: 24,
        mtu: 1160,
        tun_name: TUN_NAME.to_string(),
        peers: Vec::new(),
    };

    tun::preflight(&config).expect("preflight without creating the device");
    let tun = TunDevice::open(&config).expect("open TUN device");
    assert_eq!(tun.name(), TUN_NAME);
    assert_eq!(tun.mtu(), 1160);

    let addresses = ip_stdout(&["-br", "addr", "show", "dev", TUN_NAME]);
    assert!(
        addresses.contains("10.77.0.1/24"),
        "address missing from `ip -br addr`: {addresses}"
    );

    let link = ip_stdout(&["link", "show", "dev", TUN_NAME]);
    assert!(
        link.contains("mtu 1160"),
        "MTU missing from `ip link show`: {link}"
    );

    let routes = ip_stdout(&["route", "show"]);
    assert!(
        routes.contains("10.77.0.0/24"),
        "subnet route missing from `ip route`: {routes}"
    );

    // The data plane consumes the two halves, never the `TunDevice` directly.
    let (mut source, sink) = tun.into_split();

    let socket = UdpSocket::bind("10.77.0.1:0").expect("bind UDP socket");
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set socket read timeout");
    let local_port = socket.local_addr().expect("socket local address").port();

    // Host -> TUN: a locally generated UDP packet must appear on the device.
    socket
        .send_to(b"from-host", "10.77.0.99:9")
        .expect("send UDP packet through the TUN route");
    let packet = tokio::time::timeout(Duration::from_secs(2), source.read_packet())
        .await
        .expect("timed out waiting for a TUN packet")
        .expect("read packet from TUN");
    assert!(
        packet.len() >= 28,
        "TUN returned a short packet ({} bytes)",
        packet.len()
    );
    assert_eq!(packet[0] >> 4, 4, "TUN packet is not IPv4: {packet:02x?}");
    assert_eq!(packet[9], 17, "TUN packet is not UDP: {packet:02x?}");
    assert_eq!(
        &packet[16..20],
        &[10, 77, 0, 99],
        "TUN packet has the wrong destination"
    );
    assert!(
        contains(&packet, b"from-host"),
        "UDP payload missing from the TUN packet"
    );

    // TUN -> host: write a constructed IPv4/UDP packet; the socket must get it.
    let reply = build_udp_packet([10, 77, 0, 99], [10, 77, 0, 1], 9, local_port, b"from-tun");
    sink.write_packet(&reply)
        .await
        .expect("write packet to TUN");
    let mut buffer = [0u8; 64];
    let received = socket.recv(&mut buffer).expect("receive packet from TUN");
    assert_eq!(&buffer[..received], b"from-tun");

    // The write half still holds the device, so dropping the read half alone
    // must not clean up yet.
    drop(source);
    let link = Command::new("ip")
        .args(["link", "show", "dev", TUN_NAME])
        .output()
        .expect("run `ip link show`");
    assert!(
        link.status.success(),
        "interface disappeared before the last half was dropped"
    );

    // Dropping the last half runs the guards: route, rp_filter and fd close.
    drop(sink);
    let link = Command::new("ip")
        .args(["link", "show", "dev", TUN_NAME])
        .output()
        .expect("run `ip link show`");
    assert!(
        !link.status.success(),
        "interface still exists after drop: {}",
        String::from_utf8_lossy(&link.stdout)
    );
    let routes = ip_stdout(&["route", "show"]);
    assert!(
        !routes.contains("10.77.0.0/24"),
        "subnet route leaked after drop: {routes}"
    );
}

fn ip_stdout(args: &[&str]) -> String {
    let output = Command::new("ip").args(args).output().expect("run `ip`");
    assert!(
        output.status.success(),
        "`ip {}` failed: {}",
        args.join(" "),
        stderr_trim(&output)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_trim(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Build one complete IPv4/UDP packet (header checksum valid, UDP checksum
/// disabled as permitted for IPv4).
fn build_udp_packet(
    source: [u8; 4],
    destination: [u8; 4],
    source_port: u16,
    destination_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let udp_len = 8 + payload.len();
    let total_len = 20 + udp_len;
    let mut packet = vec![0u8; total_len];

    packet[0] = 0x45; // IPv4, IHL = 5 words
    packet[1] = 0;
    packet[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    packet[4..6].copy_from_slice(&0x1234_u16.to_be_bytes());
    packet[6..8].copy_from_slice(&0_u16.to_be_bytes());
    packet[8] = 64; // TTL
    packet[9] = 17; // UDP
    packet[12..16].copy_from_slice(&source);
    packet[16..20].copy_from_slice(&destination);
    let checksum = ipv4_checksum(&packet[..20]);
    packet[10..12].copy_from_slice(&checksum.to_be_bytes());

    packet[20..22].copy_from_slice(&source_port.to_be_bytes());
    packet[22..24].copy_from_slice(&destination_port.to_be_bytes());
    packet[24..26].copy_from_slice(&(udp_len as u16).to_be_bytes());
    packet[26..28].copy_from_slice(&0_u16.to_be_bytes());
    packet[28..].copy_from_slice(payload);
    packet
}

fn ipv4_checksum(header: &[u8]) -> u16 {
    let mut sum = 0_u32;
    for chunk in header.chunks(2) {
        let word = u16::from_be_bytes([chunk[0], chunk.get(1).copied().unwrap_or(0)]);
        sum += u32::from(word);
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}
