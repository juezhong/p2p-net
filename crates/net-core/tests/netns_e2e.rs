//! Two-network-namespace end-to-end test (ticket 004, SPEC §12.1 / §13 M2).
//!
//! The parent re-execs itself inside `unshare -Urn --map-root-user`, creates
//! two PID-based network namespaces (kept alive by `unshare -n sleep`), joins
//! them with a veth pair and starts one node test process per namespace with
//! `nsenter -t <pid> -n`. Node A and node B then open real TUN devices,
//! exchange the `p2pnet1` pairing envelope through a shared temp directory,
//! establish real SDK DATAGRAM links over the veth, and exercise the data
//! plane with ICMP/TCP/UDP. After both nodes exit, the parent inspects each
//! namespace to prove the TUN interface and virtual-subnet route are gone.
//!
//! Missing `unshare`/`nsenter`/`ip` or a denied user namespace is reported as
//! an explicit SKIP. A failure inside the SDK over the veth is a real defect
//! and is reported as a failure, never skipped.

#![cfg(target_os = "linux")]

mod support;

use std::env;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use net_core::config::{NetworkConfig, PeerConfig, VirtualIp};
use net_core::engine::spawn_data_plane;
use net_core::link::PacketLink;
use net_core::pairing::Pairing;
use net_core::sdk_link::{transport_tuning, QuicDatagramLink};
use net_core::tun::TunDevice;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::broadcast;

/// Name libtest knows this test by, for `--exact`.
const TEST_NAME: &str = "netns_e2e";
/// Set in the re-exec'd parent so it runs the orchestration body.
const IN_NETNS: &str = "P2PNET_TEST_IN_NETNS";
/// Set in node processes to select the A/B role.
const ROLE_ENV: &str = "P2PNET_TEST_ROLE";
const DIR_ENV: &str = "P2PNET_TEST_DIR";
const VETH_ENV: &str = "P2PNET_TEST_VETH";
const VETH_IP_ENV: &str = "P2PNET_TEST_VETH_IP";
const PEER_VETH_IP_ENV: &str = "P2PNET_TEST_PEER_VETH_IP";
const VIRTUAL_IP_ENV: &str = "P2PNET_TEST_VIRTUAL_IP";
const PEER_VIRTUAL_IP_ENV: &str = "P2PNET_TEST_PEER_VIRTUAL_IP";
const TUN_NAME_ENV: &str = "P2PNET_TEST_TUN_NAME";

const VETH_A: &str = "veth-a";
const VETH_B: &str = "veth-b";
const VETH_IP_A: &str = "10.0.0.1";
const VETH_IP_B: &str = "10.0.0.2";
const VIRTUAL_IP_A: &str = "10.77.0.1";
const VIRTUAL_IP_B: &str = "10.77.0.2";
const TUN_NAME: &str = "p2pnet0";
const TUN_MTU: u16 = 1160;
/// Overall budget for the parent orchestration, including child node runs.
const OVERALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Per-step budget inside a node (pairing, data checks).
const NODE_STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// Budget for the SDK ICE/QUIC handshake over the veth.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// Budget for a single TCP/UDP data-plane exchange.
const DATA_IO_TIMEOUT: Duration = Duration::from_secs(20);
/// Budget for `ping -c 2` (each packet has its own 2 s wait).
const PING_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the server waits for the deliberately oversized datagram.
const OVERSIZE_TIMEOUT: Duration = Duration::from_secs(3);

const TCP_PORT: u16 = 9000;
const UDP_PORT: u16 = 9001;
const OVERSIZE_PORT: u16 = 9002;

/// The kernel fragments or rejects an oversized packet long before the data
/// plane can observe it; this sub-assertion is covered by the 003 component
/// test and is recorded, never faked as a drop.
const OVERSIZE_SKIP: &str =
    "skipped:not reproducible through the kernel; covered by the 003 component test";

#[test]
fn netns_e2e() {
    match env::var(ROLE_ENV).as_deref() {
        Ok(role @ ("A" | "B")) => run_node(role),
        Ok(other) => panic!("invalid {ROLE_ENV} value: {other}"),
        Err(_) => {
            if env::var_os(IN_NETNS).is_some() {
                run_parent();
            } else {
                reexec_inside_userns();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Parent: re-exec, namespace/veth setup, node orchestration and assertions
// ---------------------------------------------------------------------------

/// Re-exec this test binary inside an unprivileged user+network namespace.
///
/// Any missing tool or denied user namespace is an explicit SKIP, per SPEC
/// §12.1. The child runs the parent body (marked by [`IN_NETNS`]).
fn reexec_inside_userns() {
    for tool in ["unshare", "nsenter", "ip"] {
        if let Err(reason) = support::ensure_tool(tool) {
            eprintln!("SKIP netns e2e test: {reason}");
            return;
        }
    }
    if let Err(reason) = support::userns_probe() {
        eprintln!("SKIP netns e2e test: {reason}");
        return;
    }

    let exe = env::current_exe().expect("current test executable");
    let exe = exe.to_str().expect("test executable path is UTF-8");
    eprintln!("netns e2e: re-executing inside `unshare -Urn --map-root-user`");
    let status = Command::new("unshare")
        .args(["-Urn", "--map-root-user", exe])
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
        .env(IN_NETNS, "1")
        .status()
        .expect("failed to re-exec the test inside a user namespace");
    assert!(
        status.success(),
        "netns e2e test failed inside the user namespace ({status})"
    );
}

fn run_parent() {
    match parent_main() {
        Ok(()) => {}
        Err(err) => panic!("netns e2e failed: {err}"),
    }
}

struct Harness {
    dir: PathBuf,
    holders: Vec<support::Holder>,
    nodes: Vec<support::NodeChild>,
}

impl Harness {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            holders: Vec::new(),
            nodes: Vec::new(),
        }
    }

    /// Redacted diagnostics for a failure (private test addresses only).
    fn diagnostics(&self) -> String {
        let mut text = String::new();
        for holder in &self.holders {
            text.push_str(&format!(
                "--- holder pid {} ---\n{}\n",
                holder.pid,
                support::read_log(&holder.log, &self.dir)
            ));
        }
        for node in &self.nodes {
            text.push_str(&format!(
                "--- node {} ---\n{}\n",
                node.role,
                support::read_log(&node.log, &self.dir)
            ));
        }
        for role in ["A", "B"] {
            let path = self.dir.join(format!("status-{role}.txt"));
            if path.exists() {
                text.push_str(&format!(
                    "--- status {role} ---\n{}\n",
                    support::read_log(&path, &self.dir)
                ));
            }
        }
        text
    }

    /// Kill every child and remove the run directory.
    fn cleanup(&mut self) {
        self.nodes.clear();
        self.holders.clear();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn parent_main() -> Result<(), String> {
    let deadline = Instant::now() + OVERALL_TIMEOUT;
    let dir = support::unique_dir("p2pnet-netns-e2e")?;
    let mut harness = Harness::new(dir.clone());
    let outcome = orchestrate(&mut harness, &dir, deadline);
    if let Err(err) = outcome {
        let diagnostics = harness.diagnostics();
        // Kill nodes/holders before printing so no child outlives the test.
        harness.cleanup();
        return Err(format!("{err}\n\nredacted diagnostics:\n{diagnostics}"));
    }
    harness.cleanup();
    Ok(())
}

fn orchestrate(harness: &mut Harness, dir: &Path, deadline: Instant) -> Result<(), String> {
    // Two namespaces kept alive by a sleep process, then a veth pair moved
    // into them. `ip netns add` is intentionally not used: it needs mount
    // permission in the initial user namespace (SPEC §12.1).
    harness.holders.push(support::Holder::spawn(dir, "A")?);
    harness.holders.push(support::Holder::spawn(dir, "B")?);
    let pid_a = harness.holders[0].pid;
    let pid_b = harness.holders[1].pid;

    support::ip(&[
        "link", "add", VETH_A, "type", "veth", "peer", "name", VETH_B,
    ])?;
    support::ip(&["link", "set", VETH_A, "netns", &pid_a.to_string()])?;
    support::ip(&["link", "set", VETH_B, "netns", &pid_b.to_string()])?;
    // Prove both ends really landed in the target namespaces before starting
    // the nodes, otherwise a node failure would be misleading.
    for (pid, name) in [(pid_a, VETH_A), (pid_b, VETH_B)] {
        let output = support::nsenter_output(pid, "ip", &["link", "show", "dev", name])?;
        if !output.status.success() {
            return Err(format!(
                "veth end `{name}` is not in the namespace of pid {pid}"
            ));
        }
    }

    let exe = env::current_exe()
        .map_err(|err| format!("cannot resolve current test executable: {err}"))?;
    let node_a = support::NodeChild::spawn(
        &exe,
        pid_a,
        dir,
        "A",
        TEST_NAME,
        &node_env(
            "A",
            VETH_A,
            VETH_IP_A,
            VETH_IP_B,
            VIRTUAL_IP_A,
            VIRTUAL_IP_B,
        ),
    )?;
    harness.nodes.push(node_a);
    let node_b = support::NodeChild::spawn(
        &exe,
        pid_b,
        dir,
        "B",
        TEST_NAME,
        &node_env(
            "B",
            VETH_B,
            VETH_IP_B,
            VETH_IP_A,
            VIRTUAL_IP_B,
            VIRTUAL_IP_A,
        ),
    )?;
    harness.nodes.push(node_b);

    for node in &mut harness.nodes {
        let status = node.wait(deadline)?;
        if !status.success() {
            return Err(format!("node `{}` failed with {status}", node.role));
        }
    }

    let status_a = read_status(dir, "A")?;
    let status_b = read_status(dir, "B")?;
    assert_node_status("A", &status_a)?;
    assert_node_status("B", &status_b)?;

    // Both sides must have displayed the same comparison code.
    let code_a = status_value(&status_a, "comparison_code")
        .filter(|code| !code.is_empty())
        .ok_or_else(|| format!("node A reported no comparison code:\n{status_a}"))?;
    let code_b = status_value(&status_b, "comparison_code")
        .filter(|code| !code.is_empty())
        .ok_or_else(|| format!("node B reported no comparison code:\n{status_b}"))?;
    if code_a != code_b {
        return Err(format!(
            "comparison codes differ between namespaces: A={code_a}, B={code_b}"
        ));
    }

    // TCP and UDP must really cross the tunnel in both directions.
    for (role, status) in [("A", &status_a), ("B", &status_b)] {
        for key in ["tcp", "udp"] {
            match status_value(status, key) {
                Some(value) if value.starts_with("ok") => {}
                other => {
                    return Err(format!(
                        "node {role} reported {key}={other:?} instead of ok:\n{status}"
                    ))
                }
            }
        }
    }

    // ICMP may only be skipped when `ping` is missing; a real ping failure is
    // an SDK defect and must fail the test.
    let icmp = status_value(&status_a, "icmp")
        .ok_or_else(|| format!("node A reported no ICMP result:\n{status_a}"))?;
    if icmp == "ok" {
        eprintln!("netns e2e: ICMP ping 10.77.0.2 across the tunnel: ok");
    } else if let Some(reason) = icmp.strip_prefix("skipped:") {
        eprintln!("netns e2e: ICMP sub-assertion SKIPPED: {reason}");
    } else {
        return Err(format!("ICMP check failed on node A: {icmp}\n{status_a}"));
    }

    // Oversize packets are fragmented/rejected by the kernel before the data
    // plane can observe a drop; the result is recorded, never asserted.
    let oversize_a = status_value(&status_a, "oversize")
        .ok_or_else(|| format!("node A reported no oversize record:\n{status_a}"))?;
    let oversize_b = status_value(&status_b, "oversize")
        .ok_or_else(|| format!("node B reported no oversize record:\n{status_b}"))?;
    if !oversize_a.starts_with(OVERSIZE_SKIP) || !oversize_b.starts_with(OVERSIZE_SKIP) {
        return Err(format!(
            "oversize sub-assertion was not recorded as a documented skip:\n\
             A: {oversize_a}\nB: {oversize_b}"
        ));
    }
    eprintln!("netns e2e: oversize sub-assertion SKIPPED: {OVERSIZE_SKIP}");
    eprintln!("netns e2e: oversize observation A[{oversize_a}] B[{oversize_b}]");

    eprintln!(
        "netns e2e: real SDK pairing over veth ok; comparison codes match ({code_a}); \
         TCP echo ok; UDP reply ok"
    );

    // Cleanup evidence: both nodes dropped their TUN device and exited, so
    // the interface and the 10.77.0.0/24 route must be gone in both netns.
    for (pid, role) in [(pid_a, "A"), (pid_b, "B")] {
        let output = support::nsenter_output(pid, "ip", &["link", "show", "dev", TUN_NAME])?;
        if output.status.success() {
            return Err(format!(
                "TUN `{TUN_NAME}` still exists in netns {role} after node exit: {}",
                String::from_utf8_lossy(&output.stdout)
            ));
        }
        let routes = support::nsenter_ip(pid, &["route", "show"])?;
        if routes.contains("10.77.0.0/24") {
            return Err(format!(
                "virtual subnet route leaked in netns {role} after node exit:\n{routes}"
            ));
        }
    }

    // Deleting either end of the veth pair destroys both. Do this while the
    // holder namespaces still exist, then confirm the peer end is gone too.
    support::nsenter_ip(pid_a, &["link", "del", VETH_A])?;
    let leftover = support::nsenter_output(pid_b, "ip", &["link", "show", "dev", VETH_B])?;
    if leftover.status.success() {
        return Err(format!(
            "veth peer `{VETH_B}` survived deletion of `{VETH_A}`"
        ));
    }

    Ok(())
}

/// Environment handed to one node role.
fn node_env(
    role: &str,
    veth: &str,
    veth_ip: &str,
    peer_veth_ip: &str,
    virtual_ip: &str,
    peer_virtual_ip: &str,
) -> Vec<(&'static str, String)> {
    let _ = role;
    vec![
        (VETH_ENV, veth.to_string()),
        (VETH_IP_ENV, veth_ip.to_string()),
        (PEER_VETH_IP_ENV, peer_veth_ip.to_string()),
        (VIRTUAL_IP_ENV, virtual_ip.to_string()),
        (PEER_VIRTUAL_IP_ENV, peer_virtual_ip.to_string()),
        (TUN_NAME_ENV, TUN_NAME.to_string()),
    ]
}

fn read_status(dir: &Path, role: &str) -> Result<String, String> {
    let path = dir.join(format!("status-{role}.txt"));
    std::fs::read_to_string(&path)
        .map_err(|err| format!("cannot read status for node {role}: {err}"))
}

/// Read one `key=value` line from a status file.
fn status_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        line.strip_prefix(key)
            .and_then(|rest| rest.strip_prefix('='))
    })
}

/// Require the common keys every node role writes.
fn assert_node_status(role: &str, text: &str) -> Result<(), String> {
    if !text.lines().any(|line| line == format!("role={role}")) {
        return Err(format!(
            "node {role} status has no matching role line:\n{text}"
        ));
    }
    if !text.lines().any(|line| line == "result=ok") {
        return Err(format!("node {role} did not report success:\n{text}"));
    }
    for key in ["veth", "pairing", "plane", "tun"] {
        if status_value(text, key) != Some("ok") {
            return Err(format!("node {role} did not report {key}=ok:\n{text}"));
        }
    }
    match status_value(text, "link_max_packet_size").and_then(|value| value.parse::<usize>().ok()) {
        Some(size) if size >= 576 => {}
        other => {
            return Err(format!(
                "node {role} reported an unusable link_max_packet_size {other:?}:\n{text}"
            ))
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Node role: runs inside one holder namespace, started through nsenter
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    A,
    B,
}

impl Role {
    fn peer(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }
}

struct NodeConfig {
    role: Role,
    dir: PathBuf,
    veth: String,
    veth_ip: String,
    peer_veth_ip: String,
    virtual_ip: VirtualIp,
    peer_virtual_ip: VirtualIp,
    tun_name: String,
}

impl NodeConfig {
    fn from_env(role: &str) -> Result<Self, String> {
        let role = match role {
            "A" => Role::A,
            "B" => Role::B,
            other => return Err(format!("invalid role `{other}`")),
        };
        Ok(Self {
            role,
            dir: PathBuf::from(required_env(DIR_ENV)?),
            veth: required_env(VETH_ENV)?,
            veth_ip: required_env(VETH_IP_ENV)?,
            peer_veth_ip: required_env(PEER_VETH_IP_ENV)?,
            virtual_ip: required_env(VIRTUAL_IP_ENV)?
                .parse()
                .map_err(|err| format!("invalid virtual IP: {err}"))?,
            peer_virtual_ip: required_env(PEER_VIRTUAL_IP_ENV)?
                .parse()
                .map_err(|err| format!("invalid peer virtual IP: {err}"))?,
            tun_name: required_env(TUN_NAME_ENV)?,
        })
    }

    fn network_config(&self) -> NetworkConfig {
        NetworkConfig {
            name: format!("netns-{}", self.role.as_str()),
            virtual_ip: self.virtual_ip,
            prefix_len: 24,
            mtu: TUN_MTU,
            tun_name: self.tun_name.clone(),
            peers: vec![PeerConfig {
                virtual_ip: self.peer_virtual_ip,
                label: None,
            }],
        }
    }

    fn status_path(&self) -> PathBuf {
        self.dir.join(format!("status-{}.txt", self.role.as_str()))
    }
}

fn required_env(name: &str) -> Result<String, String> {
    env::var(name).map_err(|_| format!("missing environment variable {name}"))
}

fn run_node(role: &str) {
    let config = match NodeConfig::from_env(role) {
        Ok(config) => config,
        Err(err) => panic!("node {role} configuration error: {err}"),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build node tokio runtime");
    let outcome = runtime.block_on(node_main(&config));
    if let Err(err) = outcome {
        let _ = support::write_atomic(
            &config.status_path(),
            &format!("role={role}\nresult=failed\nerror={err}\n"),
        );
        panic!("node {role} failed: {err}");
    }
}

async fn node_main(config: &NodeConfig) -> Result<(), String> {
    configure_links(config)?;

    // Open the real TUN device up front; the data plane owns the split halves
    // later, and dropping them at the end exercises the 002 cleanup guards.
    let tun = TunDevice::open(&config.network_config())
        .map_err(|err| format!("open TUN `{}`: {err}", config.tun_name))?;
    if tun.name() != config.tun_name {
        return Err(format!(
            "TUN name mismatch: expected `{}`, got `{}`",
            config.tun_name,
            tun.name()
        ));
    }
    if tun.mtu() != TUN_MTU {
        return Err(format!(
            "TUN MTU mismatch: expected {TUN_MTU}, got {}",
            tun.mtu()
        ));
    }

    let deadline = tokio::time::Instant::now() + NODE_STEP_TIMEOUT;

    // 1. Manual pairing (p2pnet1 envelope over real veth host candidates).
    let mut pairing = exchange_envelope(config, deadline).await?;
    let code = pairing
        .comparison_code()
        .ok_or_else(|| "pairing produced no comparison code".to_string())?
        .to_owned();
    let peer_code = exchange_codes(config, deadline, &code).await?;
    if peer_code != code {
        return Err(format!(
            "comparison codes differ: local {code}, peer {peer_code}"
        ));
    }

    // 2. Both sides call connect concurrently after the ready handshake.
    wait_ready(config, deadline, "pairing").await?;
    pairing
        .confirm()
        .map_err(|err| format!("confirmation failed: {err}"))?;
    let peer = tokio::time::timeout(CONNECT_TIMEOUT, pairing.connect(transport_tuning()))
        .await
        .map_err(|_| "timed out establishing the authenticated transport".to_string())?
        .map_err(|err| format!("Pairing::connect failed over veth: {err}"))?;

    // 3. Managed QUIC DATAGRAM link with the same tuning.
    let link_tuning = transport_tuning();
    let link = tokio::time::timeout(CONNECT_TIMEOUT, QuicDatagramLink::new(&peer, &link_tuning))
        .await
        .map_err(|_| "timed out waiting for the managed DATAGRAM link".to_string())?
        .map_err(|err| format!("QuicDatagramLink over veth failed: {err}"))?;
    let max_packet_size = link.max_packet_size();
    if max_packet_size < 576 {
        return Err(format!(
            "link reports max packet size {max_packet_size}, below the 576-byte minimum"
        ));
    }

    // 4. Data plane: TUN read half + shared write half, one peer.
    let (source, sink) = tun.into_split();
    let (events, _event_rx) = broadcast::channel(64);
    let plane = spawn_data_plane(&config.network_config(), source, sink, events);
    plane.add_peer(config.peer_virtual_ip, Box::new(link));
    wait_ready(config, deadline, "plane").await?;

    // 5. Real data-plane checks through the veth + TUN path.
    let data = run_data_checks(config).await?;

    // 6. Stop the plane, then the underlying SDK transport.
    plane.shutdown().await;
    if let Some(peer) = Arc::into_inner(peer) {
        peer.shutdown().await;
    }
    verify_tun_cleanup(config)?;

    support::write_atomic(
        &config.status_path(),
        &format!(
            "role={}\nresult=ok\nveth=ok\npairing=ok\ncomparison_code={code}\n\
             link_max_packet_size={max_packet_size}\nplane=ok\n\
             tcp={}\nudp={}\nicmp={}\noversize={}\ntun=ok\n\
             veth_ip={}\npeer_veth_ip={}\n",
            config.role.as_str(),
            data.tcp,
            data.udp,
            data.icmp,
            data.oversize,
            config.veth_ip,
            config.peer_veth_ip
        ),
    )?;
    Ok(())
}

/// Exchange the `p2pnet1` INVITE/REPLY envelope through the shared dir.
async fn exchange_envelope(
    config: &NodeConfig,
    deadline: tokio::time::Instant,
) -> Result<Pairing, String> {
    let bind: SocketAddr = format!("{}:0", config.veth_ip)
        .parse()
        .map_err(|err| format!("invalid veth bind address: {err}"))?;
    match config.role {
        Role::A => {
            let (mut pairing, invite) =
                Pairing::create_with(config.peer_virtual_ip, config.virtual_ip, &[bind], &[])
                    .await
                    .map_err(|err| format!("Pairing::create_with failed: {err}"))?;
            support::write_atomic(&config.dir.join("invite.txt"), &invite)?;
            let reply =
                support::wait_for_file_async(&config.dir.join("reply.txt"), deadline).await?;
            pairing
                .submit_reply(&reply)
                .map_err(|err| format!("Pairing::submit_reply failed: {err}"))?;
            Ok(pairing)
        }
        Role::B => {
            let invite =
                support::wait_for_file_async(&config.dir.join("invite.txt"), deadline).await?;
            let (pairing, reply) = Pairing::join_with(
                &invite,
                config.peer_virtual_ip,
                config.virtual_ip,
                &[bind],
                &[],
            )
            .await
            .map_err(|err| format!("Pairing::join_with failed: {err}"))?;
            support::write_atomic(&config.dir.join("reply.txt"), &reply)?;
            Ok(pairing)
        }
    }
}

/// Publish this side's comparison code and return the peer's.
async fn exchange_codes(
    config: &NodeConfig,
    deadline: tokio::time::Instant,
    code: &str,
) -> Result<String, String> {
    let self_path = config
        .dir
        .join(format!("code-{}.txt", config.role.as_str()));
    support::write_atomic(&self_path, code)?;
    let peer_path = config
        .dir
        .join(format!("code-{}.txt", config.role.peer().as_str()));
    let peer_code = support::wait_for_file_async(&peer_path, deadline).await?;
    Ok(peer_code.trim().to_string())
}

/// Publish a ready marker and block until the peer publishes the same one.
async fn wait_ready(
    config: &NodeConfig,
    deadline: tokio::time::Instant,
    tag: &str,
) -> Result<(), String> {
    let self_path = config
        .dir
        .join(format!("{tag}-ready-{}.txt", config.role.as_str()));
    support::write_atomic(&self_path, "1")?;
    let peer_path = config
        .dir
        .join(format!("{tag}-ready-{}.txt", config.role.peer().as_str()));
    support::wait_for_file_async(&peer_path, deadline).await?;
    Ok(())
}

/// After both halves are dropped, the TUN interface and route must be gone.
fn verify_tun_cleanup(config: &NodeConfig) -> Result<(), String> {
    let link = support::output_of("ip", &["link", "show", "dev", &config.tun_name])?;
    if link.status.success() {
        return Err(format!(
            "TUN `{}` survived after both halves were dropped",
            config.tun_name
        ));
    }
    let routes = support::ip(&["route", "show"])?;
    if routes.contains("10.77.0.0/24") {
        return Err(format!("subnet route leaked after TUN drop:\n{routes}"));
    }
    Ok(())
}

/// Results of the data-plane checks, rendered into the status file.
struct DataReport {
    tcp: String,
    udp: String,
    icmp: String,
    oversize: String,
}

async fn run_data_checks(config: &NodeConfig) -> Result<DataReport, String> {
    match config.role {
        Role::A => server_data_checks(config).await,
        Role::B => client_data_checks(config).await,
    }
}

/// Node A: listeners on the virtual IP, TCP echo, UDP reply, oversize record
/// and the ICMP ping towards node B.
async fn server_data_checks(config: &NodeConfig) -> Result<DataReport, String> {
    let local = config.virtual_ip.get();
    let tcp_listener = TcpListener::bind((local, TCP_PORT))
        .await
        .map_err(|err| format!("bind TCP {local}:{TCP_PORT}: {err}"))?;
    let udp = UdpSocket::bind((local, UDP_PORT))
        .await
        .map_err(|err| format!("bind UDP {local}:{UDP_PORT}: {err}"))?;
    let oversize = UdpSocket::bind((local, OVERSIZE_PORT))
        .await
        .map_err(|err| format!("bind UDP {local}:{OVERSIZE_PORT}: {err}"))?;
    // Only now may B start its client half.
    support::write_atomic(&config.dir.join("listeners-ready-A.txt"), "1")?;

    // TCP: accept one connection, read a length-prefixed payload and echo it.
    let (mut stream, peer) = tokio::time::timeout(DATA_IO_TIMEOUT, tcp_listener.accept())
        .await
        .map_err(|_| "TCP accept timed out (no connection crossed the tunnel)".to_string())?
        .map_err(|err| format!("TCP accept failed: {err}"))?;
    let payload = read_frame(&mut stream, "TCP request").await?;
    write_frame(&mut stream, &payload, "TCP echo").await?;
    let tcp = format!("ok:{}B from {peer}", payload.len());

    // UDP: receive one datagram and reply to its source.
    let mut buffer = [0u8; 1500];
    let (n, source) = tokio::time::timeout(DATA_IO_TIMEOUT, udp.recv_from(&mut buffer))
        .await
        .map_err(|_| "UDP recv timed out (no datagram crossed the tunnel)".to_string())?
        .map_err(|err| format!("UDP recv failed: {err}"))?;
    udp.send_to(b"p2p-net-e2e-udp-reply", source)
        .await
        .map_err(|err| format!("UDP reply to {source} failed: {err}"))?;
    let udp = format!("ok:{}B from {source}", n);

    // Oversize: merely record what the kernel does; never assert a drop.
    let mut oversize_buffer = [0u8; 4096];
    let observation = match tokio::time::timeout(
        OVERSIZE_TIMEOUT,
        oversize.recv_from(&mut oversize_buffer),
    )
    .await
    {
        Ok(Ok((n, _))) => format!("server_received={n}B"),
        Ok(Err(err)) => format!("server_error={err}"),
        Err(_) => "server_timeout".to_string(),
    };
    support::write_atomic(&config.dir.join("oversize-server-A.txt"), &observation)?;
    let oversize = format!("{OVERSIZE_SKIP}; {observation}");

    // ICMP: run ping from inside namespace A while both planes are up.
    let icmp = run_ping(config).await?;

    // Keep B's plane alive until the ICMP check has finished.
    support::write_atomic(&config.dir.join("server-done-A.txt"), "1")?;
    Ok(DataReport {
        tcp,
        udp,
        icmp,
        oversize,
    })
}

/// Node B: TCP client, UDP client and the oversized send towards node A.
async fn client_data_checks(config: &NodeConfig) -> Result<DataReport, String> {
    let deadline = tokio::time::Instant::now() + NODE_STEP_TIMEOUT;
    support::wait_for_file_async(&config.dir.join("listeners-ready-A.txt"), deadline).await?;
    let local = config.virtual_ip.get();
    let peer = config.peer_virtual_ip.get();

    // TCP through the tunnel.
    let mut stream = tokio::time::timeout(DATA_IO_TIMEOUT, TcpStream::connect((peer, TCP_PORT)))
        .await
        .map_err(|_| "TCP connect timed out".to_string())?
        .map_err(|err| format!("TCP connect to {peer}:{TCP_PORT} failed: {err}"))?;
    let request = b"p2p-net-e2e-tcp-payload";
    write_frame(&mut stream, request, "TCP request").await?;
    let echoed = read_frame(&mut stream, "TCP echo").await?;
    if echoed != request {
        return Err(format!(
            "TCP echo mismatch: sent {request:?}, received {echoed:?}"
        ));
    }
    let tcp = format!("ok:{}B", echoed.len());

    // UDP through the tunnel.
    let udp = UdpSocket::bind((local, 0))
        .await
        .map_err(|err| format!("bind UDP {local}:0: {err}"))?;
    tokio::time::timeout(
        DATA_IO_TIMEOUT,
        udp.send_to(b"p2p-net-e2e-udp-hello", (peer, UDP_PORT)),
    )
    .await
    .map_err(|_| "UDP send timed out".to_string())?
    .map_err(|err| format!("UDP send failed: {err}"))?;
    let mut reply = [0u8; 128];
    let (n, _) = tokio::time::timeout(DATA_IO_TIMEOUT, udp.recv_from(&mut reply))
        .await
        .map_err(|_| "UDP reply timed out".to_string())?
        .map_err(|err| format!("UDP reply failed: {err}"))?;
    if &reply[..n] != b"p2p-net-e2e-udp-reply" {
        return Err(format!("unexpected UDP reply: {:?}", &reply[..n]));
    }
    let udp = format!("ok:{n}B");

    // Oversize: the kernel will fragment or reject; record, never assert.
    let oversize_socket = UdpSocket::bind((local, 0))
        .await
        .map_err(|err| format!("bind UDP {local}:0: {err}"))?;
    let oversized_payload = vec![0xAB_u8; 2000];
    let observation = match oversize_socket
        .send_to(&oversized_payload, (peer, OVERSIZE_PORT))
        .await
    {
        Ok(n) => format!("client_sent={n}B"),
        Err(err) => format!("client_send_error={err}"),
    };
    let oversize = format!("{OVERSIZE_SKIP}; {observation}");

    support::write_atomic(&config.dir.join("client-results-B.txt"), "tcp=ok\nudp=ok\n")?;
    // Wait until A has completed the ICMP check (keeps B's plane alive).
    support::wait_for_file_async(&config.dir.join("server-done-A.txt"), deadline).await?;
    Ok(DataReport {
        tcp,
        udp,
        icmp: "not-asserted:checked on node A".to_string(),
        oversize,
    })
}

/// Read one length-prefixed frame from a TCP stream.
async fn read_frame(stream: &mut TcpStream, what: &str) -> Result<Vec<u8>, String> {
    tokio::time::timeout(DATA_IO_TIMEOUT, async {
        let mut length = [0u8; 4];
        stream.read_exact(&mut length).await?;
        let length = u32::from_be_bytes(length) as usize;
        if length == 0 || length > 4096 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid frame length {length}"),
            ));
        }
        let mut payload = vec![0u8; length];
        stream.read_exact(&mut payload).await?;
        Ok::<Vec<u8>, std::io::Error>(payload)
    })
    .await
    .map_err(|_| format!("{what} read timed out"))?
    .map_err(|err| format!("{what} read failed: {err}"))
}

/// Write one length-prefixed frame to a TCP stream.
async fn write_frame(stream: &mut TcpStream, payload: &[u8], what: &str) -> Result<(), String> {
    tokio::time::timeout(DATA_IO_TIMEOUT, async {
        stream
            .write_all(&(payload.len() as u32).to_be_bytes())
            .await?;
        stream.write_all(payload).await?;
        stream.flush().await?;
        Ok::<(), std::io::Error>(())
    })
    .await
    .map_err(|_| format!("{what} write timed out"))?
    .map_err(|err| format!("{what} write failed: {err}"))
}

/// Run `ping -c 2 -W 2 <peer>` from inside this node's namespace.
async fn run_ping(config: &NodeConfig) -> Result<String, String> {
    if support::find_in_path("ping").is_none() {
        return Ok("skipped:required tool `ping` is not installed".to_string());
    }
    let target = config.peer_virtual_ip.to_string();
    let mut child = Command::new("ping")
        .args(["-c", "2", "-W", "2", &target])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot start ping: {err}"))?;

    // Poll instead of blocking the runtime: node A's own data plane must keep
    // forwarding the echo requests and replies while ping waits.
    let deadline = tokio::time::Instant::now() + PING_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(err) => {
                let _ = child.kill();
                return Err(format!("cannot poll ping: {err}"));
            }
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "ping {target} did not finish within {PING_TIMEOUT:?}"
            ));
        }
        tokio::time::sleep(support::POLL).await;
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("cannot collect ping output: {err}"))?;
    if output.status.success() {
        Ok("ok".to_string())
    } else {
        Err(format!(
            "ping {target} failed ({}): {}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// Bring `lo` and the veth end up and assign the node's 10.0.0.x/24 address.
fn configure_links(config: &NodeConfig) -> Result<(), String> {
    support::ip(&["link", "set", "lo", "up"])?;
    let current = support::output_of("ip", &["link", "show", "dev", &config.veth])?;
    if !current.status.success() {
        return Err(format!(
            "veth `{}` is missing from this namespace",
            config.veth
        ));
    }
    support::ip(&[
        "addr",
        "add",
        &format!("{}/24", config.veth_ip),
        "dev",
        &config.veth,
    ])?;
    support::ip(&["link", "set", &config.veth, "up"])?;
    let addresses = support::ip(&["-br", "addr", "show", "dev", &config.veth])?;
    if !addresses.contains(&format!("{}/24", config.veth_ip)) {
        return Err(format!(
            "veth `{}` did not get {}/24:\n{addresses}",
            config.veth, config.veth_ip
        ));
    }
    Ok(())
}
