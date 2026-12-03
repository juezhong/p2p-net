//! Actor/CLI-level two-netns integration test for ticket 045.
//!
//! The existing `net-core/tests/netns_e2e.rs` harness calls the SDK pairing
//! API directly: it proves that data crosses a real veth + TUN, but it has no
//! actor, control socket or `p2p-net run` process, so it cannot observe
//! `GoingAway` / `PeerLeft` behaviour. This test drives the real product path:
//!
//! * the parent re-execs itself inside `unshare -Urn --map-root-user`;
//! * two holder namespaces are connected by a veth pair;
//! * one real `p2p-net run --config` process runs per namespace;
//! * `p2p-net pair/status` subprocesses drive pairing over the control socket;
//! * a graceful `SIGTERM` of B must make A close the session within 5 s with a
//!   `remote_left` reason and without entering `Reconnecting`; a second
//!   pairing after B restarts must behave identically (ticket 044 dedup);
//! * a `SIGKILL`ed B must first show `Reconnecting` (after the SDK idle
//!   detection), then — because a restarted engine cannot be recovered by the
//!   transport-level reconnect — A must enter the terminal `Failed` state with
//!   `last_failure = reconnect_exhausted` after the 60 s window, without ever
//!   fabricating `PeerLeft`, and list B as a bare `invite` candidate again
//!   (ticket 050);
//! * restarting B **without** a new pairing must not revive A from `Failed`
//!   (no false `Connected`, no `PeerLeft`), and a fresh manual `invite`/`join`
//!   must still reach `Connected` (ticket 050 acceptance 5).
//!
//! Missing tools or a denied user namespace is an explicit SKIP, never a fake
//! pass. A `SIGKILL`ed peer sends no close frame, so ticket 049 tunes the QUIC
//! idle timeout to 30 s: this test asserts that the survivor enters
//! `Reconnecting` within [`CRASH_DETECTION_BUDGET`], never `PeerLeft`, while
//! still proving it is not misclassified during the first 3 s. Crash semantics
//! are also covered at the engine level
//! (`engine::path_loss_without_a_graceful_close_still_reconnects`).

#![cfg(target_os = "linux")]

mod support;

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Name libtest knows this test by, for `--exact`.
const TEST_NAME: &str = "netns_actor";
/// Set in the re-exec'd parent so it runs the orchestration body.
const IN_NETNS: &str = "P2PNET_TEST_NETNS_ACTOR";

const VETH_A: &str = "veth-a";
const VETH_B: &str = "veth-b";
const VETH_IP_A: &str = "10.0.0.1";
const VETH_IP_B: &str = "10.0.0.2";
const VIRTUAL_IP_A: &str = "10.77.0.1";
const VIRTUAL_IP_B: &str = "10.77.0.2";
const TUN_NAME: &str = "p2pnet0";
const VIRTUAL_SUBNET: &str = "10.77.0.0/24";

const A: usize = 0;
const B: usize = 1;

/// Overall budget for the parent orchestration. The crash session waits for
/// the SDK idle timeout (120 s on the rc.10 default, reduced by ticket 049) plus
/// the 60 s terminal window before it can assert the terminal state.
const OVERALL_TIMEOUT: Duration = Duration::from_secs(420);
/// Budget for one engine to bind its control socket and TUN.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// Budget for one manual pairing handshake over the veth.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// Ticket 045 acceptance: the survivor must notice a normal exit this fast.
const OFFLINE_BUDGET: Duration = Duration::from_secs(5);
/// How long A must stay closed after the graceful leave is observed.
const POST_LEAVE_WINDOW: Duration = Duration::from_secs(2);
/// How long a crashed peer must not be misclassified as gracefully leaving.
const CRASH_WINDOW: Duration = Duration::from_secs(3);
/// Ticket 049: the survivor must reach `Reconnecting` within this budget.
/// The QUIC idle timeout is 30 s (10 s keepalive); the rest is slack for the
/// SDK worker to publish the phase change and for status polling.
const CRASH_DETECTION_BUDGET: Duration = Duration::from_secs(40);
/// After `Reconnecting` is observed, it must stay a transport failure (never
/// `PeerLeft`) for at least this long and at least [`CRASH_WINDOW`] overall.
const POST_RECONNECT_WINDOW: Duration = Duration::from_secs(2);
/// Ticket 050: after `Reconnecting`, the local 60 s terminal window must end in
/// `Failed(reconnect_exhausted)` (allow slack for polling and propagation).
const TERMINAL_WINDOW_BUDGET: Duration = Duration::from_secs(90);
/// Ticket 050 acceptance 5: after B restarts without a new pairing, A must
/// stay `Failed` for at least this long instead of falsely recovering.
const NO_FALSE_RECOVERY_WINDOW: Duration = Duration::from_secs(4);
/// Budget for an engine process to exit after a signal.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Budget for TUN/route/socket cleanup after a process exits.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-control-client invocation budget.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(15);
/// Polling interval for status snapshots (bounded loops only).
const STATUS_POLL: Duration = Duration::from_millis(50);

#[test]
fn netns_actor() {
    support::socket_path_budget_self_check();
    if env::var_os(IN_NETNS).is_some() {
        run_parent();
    } else {
        reexec_inside_userns();
    }
}

// ---------------------------------------------------------------------------
// Parent: re-exec and orchestration
// ---------------------------------------------------------------------------

fn reexec_inside_userns() {
    for tool in ["unshare", "nsenter", "ip"] {
        if let Err(reason) = support::ensure_tool(tool) {
            eprintln!("SKIP netns actor test: {reason}");
            return;
        }
    }
    if let Err(reason) = support::userns_probe() {
        eprintln!("SKIP netns actor test: {reason}");
        return;
    }
    if !Path::new("/dev/net/tun").exists() {
        eprintln!("SKIP netns actor test: /dev/net/tun is missing");
        return;
    }

    let exe = env::current_exe().expect("current test executable");
    let exe = exe.to_str().expect("test executable path is UTF-8");
    eprintln!("netns actor test: re-executing inside `unshare -Urn --map-root-user`");
    let status = Command::new("unshare")
        .args(["-Urn", "--map-root-user", exe])
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
        .env(IN_NETNS, "1")
        .status()
        .expect("failed to re-exec the test inside a user namespace");
    assert!(
        status.success(),
        "netns actor test failed inside the user namespace ({status})"
    );
}

fn run_parent() {
    if !Path::new("/dev/net/tun").exists() {
        eprintln!("SKIP netns actor test: /dev/net/tun is missing");
        return;
    }
    if let Err(err) = parent_main() {
        panic!("{err}");
    }
}

struct Harness {
    dir: PathBuf,
    holders: Vec<support::Holder>,
    engines: Vec<support::EngineChild>,
}

impl Harness {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            holders: Vec::new(),
            engines: Vec::new(),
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
        for engine in &self.engines {
            text.push_str(&format!(
                "--- engine {} (pid {}) ---\n{}\n",
                engine.role,
                engine.id(),
                support::read_log(&engine.log, &self.dir)
            ));
        }
        text
    }

    /// Kill every child and remove the run directory.
    fn cleanup(&mut self) {
        self.engines.clear();
        self.holders.clear();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn parent_main() -> Result<(), String> {
    let deadline = Instant::now() + OVERALL_TIMEOUT;
    let dir = support::unique_dir("p2pnet-netns-actor")?;
    let mut harness = Harness::new(dir.clone());
    let outcome = orchestrate(&mut harness, &dir, deadline);
    if let Err(err) = outcome {
        let diagnostics = harness.diagnostics();
        harness.cleanup();
        return Err(format!("{err}\n\nredacted diagnostics:\n{diagnostics}"));
    }
    harness.cleanup();
    Ok(())
}

fn orchestrate(harness: &mut Harness, dir: &Path, deadline: Instant) -> Result<(), String> {
    let (pid_a, pid_b) = setup_namespaces(harness, dir)?;
    let config_a = dir.join("config-a.toml");
    let config_b = dir.join("config-b.toml");
    support::write_atomic(
        &config_a,
        &config_toml("netns-actor-a", VIRTUAL_IP_A, VIRTUAL_IP_B),
    )?;
    support::write_atomic(
        &config_b,
        &config_toml("netns-actor-b", VIRTUAL_IP_B, VIRTUAL_IP_A),
    )?;
    let runtime_a = dir.join("runtime-a");
    let runtime_b = dir.join("runtime-b");
    // `default_runtime_dir` accepts an existing directory owned by the
    // effective uid; both are created under the namespace's root mapping.
    for runtime in [&runtime_a, &runtime_b] {
        support::check_socket_path(&control_socket(runtime)).map_err(|err| {
            format!("refusing to start an engine whose control socket cannot bind: {err}")
        })?;
        fs::create_dir_all(runtime)
            .map_err(|err| format!("cannot create {}: {err}", runtime.display()))?;
    }

    let exe = PathBuf::from(env!("CARGO_BIN_EXE_p2p-net"));
    harness.engines.push(support::EngineChild::spawn(
        &exe, pid_a, dir, "A", &config_a, &runtime_a,
    )?);
    wait_for_engine(&runtime_a, &mut harness.engines[A], deadline)?;
    harness.engines.push(support::EngineChild::spawn(
        &exe, pid_b, dir, "B", &config_b, &runtime_b,
    )?);
    wait_for_engine(&runtime_b, &mut harness.engines[B], deadline)?;

    // Session 1: pair, connect, then B exits normally.
    pair_nodes(dir, deadline)?;
    wait_for_connected(dir, deadline)?;
    eprintln!("netns actor: session 1 connected");
    graceful_stop_b(harness, dir, pid_b, 1)?;

    // Session 2: same config and addresses after B restarts. The second
    // `GoingAway` must not be dropped as a replay (ticket 044).
    restart_b(harness, &exe, pid_b, dir, &config_b, &runtime_b, deadline)?;
    pair_nodes(dir, deadline)?;
    wait_for_connected(dir, deadline)?;
    eprintln!("netns actor: session 2 connected");
    graceful_stop_b(harness, dir, pid_b, 2)?;

    // Session 3: SIGKILL is a crash, never a graceful leave.
    restart_b(harness, &exe, pid_b, dir, &config_b, &runtime_b, deadline)?;
    pair_nodes(dir, deadline)?;
    wait_for_connected(dir, deadline)?;
    eprintln!("netns actor: session 3 connected");
    crash_stop_b(harness, dir, pid_b, deadline)?;

    // Ticket 050 acceptance 5: restart B's engine WITHOUT any new pairing. A
    // must not mistake the new bootstrap endpoint for a recovery of the old
    // session: it stays `Failed(reconnect_exhausted)` and never fabricates a
    // `PeerLeft`.
    restart_b(harness, &exe, pid_b, dir, &config_b, &runtime_b, deadline)?;
    observe_no_false_recovery(dir, deadline)?;

    // A fresh manual pairing with the restarted engine must still work.
    pair_nodes(dir, deadline)?;
    wait_for_connected(dir, deadline)?;
    eprintln!("netns actor: session 4 re-paired after the terminal state");

    // A still stops cleanly after its peer restarted and re-paired.
    graceful_stop_a(harness, dir, pid_a)?;

    // Deleting either veth end destroys both; the holder namespaces must
    // still be alive to prove the peer end is gone.
    support::nsenter_ip(pid_a, &["link", "del", VETH_A])?;
    let leftover = support::nsenter_output(pid_b, "ip", &["link", "show", "dev", VETH_B])?;
    if leftover.status.success() {
        return Err(format!(
            "veth peer `{VETH_B}` survived deletion of `{VETH_A}`"
        ));
    }
    Ok(())
}

fn setup_namespaces(harness: &mut Harness, dir: &Path) -> Result<(u32, u32), String> {
    harness.holders.push(support::Holder::spawn(dir, "A")?);
    harness.holders.push(support::Holder::spawn(dir, "B")?);
    let pid_a = harness.holders[0].pid;
    let pid_b = harness.holders[1].pid;

    support::ip(&[
        "link", "add", VETH_A, "type", "veth", "peer", "name", VETH_B,
    ])?;
    support::ip(&["link", "set", VETH_A, "netns", &pid_a.to_string()])?;
    support::ip(&["link", "set", VETH_B, "netns", &pid_b.to_string()])?;
    for (pid, name) in [(pid_a, VETH_A), (pid_b, VETH_B)] {
        let output = support::nsenter_output(pid, "ip", &["link", "show", "dev", name])?;
        if !output.status.success() {
            return Err(format!(
                "veth end `{name}` is not in the namespace of pid {pid}"
            ));
        }
    }
    configure_namespace(pid_a, VETH_A, VETH_IP_A)?;
    configure_namespace(pid_b, VETH_B, VETH_IP_B)?;
    Ok((pid_a, pid_b))
}

fn configure_namespace(pid: u32, veth: &str, address: &str) -> Result<(), String> {
    support::nsenter_ip(pid, &["link", "set", "lo", "up"])?;
    support::nsenter_ip(pid, &["addr", "add", &format!("{address}/24"), "dev", veth])?;
    support::nsenter_ip(pid, &["link", "set", veth, "up"])?;
    Ok(())
}

fn config_toml(name: &str, virtual_ip: &str, peer_ip: &str) -> String {
    format!(
        "[network]\n\
         name = \"{name}\"\n\
         virtual_ip = \"{virtual_ip}\"\n\
         prefix_len = 24\n\
         mtu = 1160\n\
         \n\
         [tun]\n\
         name = \"{TUN_NAME}\"\n\
         \n\
         [[peers]]\n\
         ip = \"{peer_ip}\"\n"
    )
}

fn wait_for_engine(
    runtime: &Path,
    engine: &mut support::EngineChild,
    deadline: Instant,
) -> Result<(), String> {
    let socket = control_socket(runtime);
    let until = deadline.min(Instant::now() + START_TIMEOUT);
    loop {
        if let Some(status) = engine.try_wait()? {
            return Err(format!(
                "engine `{}` exited before its control socket was ready ({status})\n{}",
                engine.role,
                support::read_log(&engine.log, engine.log.parent().unwrap_or(runtime))
            ));
        }
        if socket.exists() && std::os::unix::net::UnixStream::connect(&socket).is_ok() {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(format!(
                "engine `{}` did not bind {} before the deadline",
                engine.role,
                socket.display()
            ));
        }
        std::thread::sleep(support::POLL);
    }
}

fn control_socket(runtime: &Path) -> PathBuf {
    runtime.join("p2p-net").join("control.sock")
}

fn restart_b(
    harness: &mut Harness,
    exe: &Path,
    holder_pid: u32,
    dir: &Path,
    config: &Path,
    runtime: &Path,
    deadline: Instant,
) -> Result<(), String> {
    harness.engines[B] = support::EngineChild::spawn(exe, holder_pid, dir, "B", config, runtime)?;
    wait_for_engine(runtime, &mut harness.engines[B], deadline)
}

// ---------------------------------------------------------------------------
// Pairing over the real control socket
// ---------------------------------------------------------------------------

fn pair_nodes(dir: &Path, deadline: Instant) -> Result<(), String> {
    let runtime_a = dir.join("runtime-a");
    let runtime_b = dir.join("runtime-b");

    let invite_out = run_client(
        &runtime_a,
        &["pair", VIRTUAL_IP_B, "--create"],
        None,
        deadline.min(Instant::now() + CLIENT_TIMEOUT),
    )?;
    let invite = extract_pairing_text(&invite_out, "邀请码 (INVITE):")
        .ok_or_else(|| "pair --create did not print an INVITE".to_string())?;

    let reply_out = run_client(
        &runtime_b,
        &["pair", VIRTUAL_IP_A, "--join", "-"],
        Some(&invite),
        deadline.min(Instant::now() + CLIENT_TIMEOUT),
    )?;
    let reply = extract_pairing_text(&reply_out, "回复码 (REPLY):")
        .ok_or_else(|| "pair --join did not print a REPLY".to_string())?;

    run_client(
        &runtime_a,
        &["pair", VIRTUAL_IP_B, "--reply", "-"],
        Some(&reply),
        deadline.min(Instant::now() + CLIENT_TIMEOUT),
    )?;
    // Manual pairing auto-confirms the local comparison code only when the
    // interactive flow is used; the scripted path confirms both sides. The
    // actor only answers `Pair { Confirm }` once the transport is connected,
    // so both sides must confirm concurrently instead of sequentially.
    let confirm_deadline = deadline.min(Instant::now() + CONNECT_TIMEOUT);
    let (result_a, result_b) = std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            run_client(
                &runtime_a,
                &["pair", VIRTUAL_IP_B, "--confirm"],
                None,
                confirm_deadline,
            )
        });
        let result_b = run_client(
            &runtime_b,
            &["pair", VIRTUAL_IP_A, "--confirm"],
            None,
            confirm_deadline,
        );
        let result_a = handle.join().expect("confirm thread panicked");
        (result_a, result_b)
    });
    result_b?;
    result_a?;
    Ok(())
}

/// Return the first non-empty line after `header`, requiring the `p2pnet1:`
/// envelope prefix. The text is never written to logs or diagnostics.
fn extract_pairing_text(stdout: &str, header: &str) -> Option<String> {
    let mut lines = stdout.lines();
    while let Some(line) = lines.next() {
        if line.starts_with(header) {
            let text = lines.next()?.trim();
            if text.starts_with("p2pnet1:") {
                return Some(text.to_string());
            }
            return None;
        }
    }
    None
}

fn run_client(
    runtime: &Path,
    args: &[&str],
    stdin_text: Option<&str>,
    deadline: Instant,
) -> Result<String, String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_p2p-net"));
    command
        .args(args)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("P2P_SDK_STUN", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_text.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command
        .spawn()
        .map_err(|err| format!("cannot spawn `p2p-net {}`: {err}", args.join(" ")))?;
    if let Some(text) = stdin_text {
        let mut handle = child
            .stdin
            .take()
            .ok_or_else(|| format!("`p2p-net {}` has no stdin pipe", args.join(" ")))?;
        handle
            .write_all(text.as_bytes())
            .map_err(|err| format!("cannot write stdin for `p2p-net {}`: {err}", args.join(" ")))?;
    }
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(err) => return Err(format!("cannot poll `p2p-net {}`: {err}", args.join(" "))),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "`p2p-net {}` did not finish before the deadline",
                args.join(" ")
            ));
        }
        std::thread::sleep(support::POLL);
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("cannot collect `p2p-net {}` output: {err}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "`p2p-net {}` failed ({}): {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ---------------------------------------------------------------------------
// Status assertions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct PeerView {
    state: String,
    remote_left: Option<String>,
    /// Transport error variant from `last_failure`, when present (ticket 050).
    last_failure: Option<String>,
    generation: Option<u64>,
    drop_reconnecting: u64,
}

fn query_peer(runtime: &Path, peer_ip: &str) -> Result<PeerView, String> {
    let stdout = run_client(
        runtime,
        &["status", "--json"],
        None,
        Instant::now() + CLIENT_TIMEOUT,
    )?;
    let value: Value = serde_json::from_str(&stdout)
        .map_err(|err| format!("status --json returned invalid JSON: {err}"))?;
    peer_view(&value, peer_ip)
}

fn peer_view(value: &Value, peer_ip: &str) -> Result<PeerView, String> {
    let peers = value
        .get("peers")
        .and_then(Value::as_array)
        .ok_or_else(|| "status JSON has no `peers` array".to_string())?;
    let entry = peers
        .iter()
        .find(|peer| peer.get("peer").and_then(Value::as_str) == Some(peer_ip))
        .ok_or_else(|| format!("status JSON has no entry for peer {peer_ip}"))?;
    let state = entry
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("status entry for {peer_ip} has no `state`"))?
        .to_string();
    let remote_left = entry
        .get("remote_left")
        .and_then(Value::as_str)
        .map(str::to_string);
    let last_failure = entry
        .get("last_failure")
        .and_then(|error| error.get("transport"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let generation = entry.get("generation").and_then(Value::as_u64);
    let drop_reconnecting = entry
        .get("stats")
        .and_then(|stats| stats.get("drop_reconnecting"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Ok(PeerView {
        state,
        remote_left,
        last_failure,
        generation,
        drop_reconnecting,
    })
}

fn wait_for_connected(dir: &Path, deadline: Instant) -> Result<(), String> {
    let runtime_a = dir.join("runtime-a");
    let runtime_b = dir.join("runtime-b");
    let until = deadline.min(Instant::now() + CONNECT_TIMEOUT);
    let mut last: String;
    loop {
        match (
            query_peer(&runtime_a, VIRTUAL_IP_B),
            query_peer(&runtime_b, VIRTUAL_IP_A),
        ) {
            (Ok(a), Ok(b)) if a.state == "connected" && b.state == "connected" => {
                eprintln!(
                    "netns actor: both peers connected (A sees generation {:?}, B sees {:?})",
                    a.generation, b.generation
                );
                return Ok(());
            }
            (a, b) => last = format!("A={a:?} B={b:?}"),
        }
        if Instant::now() >= until {
            return Err(format!(
                "pairing did not reach `connected` before the deadline (last: {last})"
            ));
        }
        std::thread::sleep(STATUS_POLL);
    }
}

/// Wait up to [`OFFLINE_BUDGET`] from `started` for A to close the session and
/// retain a graceful-leave reason; then prove it stays closed.
fn wait_for_graceful_offline(
    runtime: &Path,
    peer_ip: &str,
    started: Instant,
) -> Result<(String, Duration), String> {
    let deadline = started + OFFLINE_BUDGET;
    let mut saw_reconnecting = false;
    let mut last: String;
    loop {
        match query_peer(runtime, peer_ip) {
            Ok(view) => {
                if view.state == "reconnecting" {
                    saw_reconnecting = true;
                }
                if view.state == "closed" {
                    if let Some(reason) = view.remote_left.clone() {
                        if saw_reconnecting {
                            return Err(format!(
                                "peer {peer_ip} entered `Reconnecting` before closing; \
                                 a graceful leave must not reconnect"
                            ));
                        }
                        observe_stays_closed(runtime, peer_ip)?;
                        return Ok((reason, started.elapsed()));
                    }
                }
                last = format!("{view:?}");
            }
            Err(err) => last = format!("status error: {err}"),
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "peer {peer_ip} was not closed with a graceful-leave reason within \
                 {OFFLINE_BUDGET:?} of the stop (last: {last})"
            ));
        }
        std::thread::sleep(STATUS_POLL);
    }
}

fn observe_stays_closed(runtime: &Path, peer_ip: &str) -> Result<(), String> {
    let deadline = Instant::now() + POST_LEAVE_WINDOW;
    loop {
        let view = query_peer(runtime, peer_ip)?;
        if view.state != "closed" || view.remote_left.is_none() {
            return Err(format!(
                "peer {peer_ip} left the closed state after the graceful leave: {view:?}"
            ));
        }
        if view.drop_reconnecting != 0 {
            return Err(format!(
                "peer {peer_ip} accumulated reconnect-buffer drops after a graceful \
                 leave: {view:?}"
            ));
        }
        if Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(STATUS_POLL);
    }
}

// ---------------------------------------------------------------------------
// Stopping and cleanup
// ---------------------------------------------------------------------------

fn graceful_stop_b(
    harness: &mut Harness,
    dir: &Path,
    holder_pid: u32,
    session: u8,
) -> Result<(), String> {
    let started = Instant::now();
    harness.engines[B].send_signal(libc::SIGTERM)?;
    let (reason, elapsed) =
        wait_for_graceful_offline(&dir.join("runtime-a"), VIRTUAL_IP_B, started)?;
    eprintln!(
        "netns actor: session {session}: A closed {elapsed:?} after B's SIGTERM \
         (reason={reason}, budget={OFFLINE_BUDGET:?})"
    );
    let status = harness.engines[B].wait(Instant::now() + STOP_TIMEOUT)?;
    if !status.success() {
        return Err(format!(
            "engine B did not exit successfully on SIGTERM ({status})"
        ));
    }
    verify_cleanup(dir, holder_pid, "runtime-b")
}

fn crash_stop_b(
    harness: &mut Harness,
    dir: &Path,
    holder_pid: u32,
    deadline: Instant,
) -> Result<(), String> {
    let started = Instant::now();
    harness.engines[B].send_signal(libc::SIGKILL)?;
    let status = harness.engines[B].wait(Instant::now() + STOP_TIMEOUT)?;
    if status.success() {
        return Err("SIGKILL should not be reported as a clean exit".to_string());
    }
    // A crashed peer sends no CONNECTION_CLOSE. The actor must not fabricate a
    // graceful `PeerLeft`/`Closed`; the SDK reports `Reconnecting` once the
    // QUIC idle timeout expires. Poll for the whole detection budget so the
    // 3 s "not misclassified" guarantee is preserved and ticket 049's upper
    // bound is measured, not assumed.
    let runtime_a = dir.join("runtime-a");
    let detection_deadline = started + CRASH_DETECTION_BUDGET;
    let mut last: String;
    let observed = loop {
        match query_peer(&runtime_a, VIRTUAL_IP_B) {
            Ok(view) => {
                if view.state == "closed" || view.remote_left.is_some() {
                    return Err(format!(
                        "A misclassified a crashed peer as a graceful leave: {view:?}"
                    ));
                }
                if view.state == "reconnecting" {
                    break started.elapsed();
                }
                last = format!("{view:?}");
            }
            Err(err) => last = format!("status error: {err}"),
        }
        if Instant::now() >= detection_deadline {
            return Err(format!(
                "A did not enter `Reconnecting` within {CRASH_DETECTION_BUDGET:?} \
                 of B's SIGKILL (last: {last})"
            ));
        }
        std::thread::sleep(STATUS_POLL);
    };
    eprintln!(
        "netns actor: after B's SIGKILL, A entered Reconnecting after {observed:?} \
         (budget={CRASH_DETECTION_BUDGET:?}, no false PeerLeft/Closed)"
    );

    // Once the crash is detected the peer must remain a transport failure:
    // reconnection may retry, but it must never become a graceful `PeerLeft`.
    // Also keep the original 3 s window covered even when detection is early.
    let watch_until = (started + CRASH_WINDOW).max(Instant::now() + POST_RECONNECT_WINDOW);
    loop {
        if let Ok(view) = query_peer(&runtime_a, VIRTUAL_IP_B) {
            if view.state == "closed" || view.remote_left.is_some() {
                return Err(format!(
                    "A turned a crashed peer into a graceful leave after Reconnecting: {view:?}"
                ));
            }
            if view.state == "failed" {
                return Err(format!(
                    "A failed before the 60 s terminal window was observable: {view:?}"
                ));
            }
        }
        if Instant::now() >= watch_until {
            break;
        }
        std::thread::sleep(STATUS_POLL);
    }

    // Ticket 050: the local terminal window must end in `Failed`, proving the
    // session stopped retrying instead of showing "reconnecting" forever.
    let terminal_elapsed = wait_for_terminal_after_reconnecting(dir, deadline)?;
    eprintln!(
        "netns actor: terminal Failed(reconnect_exhausted) after {terminal_elapsed:?} \
         in Reconnecting (no PeerLeft; re-invitable)"
    );

    // The kernel removes a non-persistent TUN when the process dies.
    wait_for_tun_gone(holder_pid)
}

/// After `Reconnecting` has been observed, wait for the local terminal window
/// to end in `Failed(reconnect_exhausted)` and prove the peer is still a
/// bare-`invite` candidate. Never accepts a fabricated graceful leave.
///
/// Returns the time spent in `Reconnecting` before the terminal transition.
fn wait_for_terminal_after_reconnecting(dir: &Path, deadline: Instant) -> Result<Duration, String> {
    let runtime = dir.join("runtime-a");
    let started = Instant::now();
    loop {
        if let Ok(view) = query_peer(&runtime, VIRTUAL_IP_B) {
            if view.state == "closed" || view.remote_left.is_some() {
                return Err(format!(
                    "A fabricated a graceful leave after reconnecting: {view:?}"
                ));
            }
            if view.state == "failed" {
                if view.last_failure.as_deref() != Some("reconnect_exhausted") {
                    return Err(format!(
                        "A entered a terminal state for the wrong reason: {view:?}"
                    ));
                }
                // The failed peer must be offered for manual re-pairing.
                let candidates = query_invite_candidates(&runtime)?;
                let peer: net_core::config::VirtualIp = VIRTUAL_IP_B
                    .parse()
                    .map_err(|_| "invalid test VIRTUAL_IP_B".to_string())?;
                if !candidates.iter().any(|candidate| candidate.peer == peer) {
                    return Err(format!(
                        "failed peer {VIRTUAL_IP_B} is not a bare invite candidate: {candidates:?}"
                    ));
                }
                return Ok(started.elapsed());
            }
        }
        if Instant::now() >= deadline.min(started + TERMINAL_WINDOW_BUDGET) {
            return Err(format!(
                "A did not leave `Reconnecting` for a terminal state within \
                 {TERMINAL_WINDOW_BUDGET:?}"
            ));
        }
        std::thread::sleep(STATUS_POLL);
    }
}

/// Ticket 050 acceptance 5: after B's engine restarts without a new pairing,
/// A must stay in its terminal `Failed(reconnect_exhausted)` state. A false
/// `Connected` would mean the transport-level reconnect "recovered" into a
/// session that no longer exists; a `Closed`/`remote_left` would fabricate a
/// graceful leave.
fn observe_no_false_recovery(dir: &Path, deadline: Instant) -> Result<(), String> {
    let runtime = dir.join("runtime-a");
    let started = Instant::now();
    let until = deadline.min(started + NO_FALSE_RECOVERY_WINDOW);
    loop {
        let view = query_peer(&runtime, VIRTUAL_IP_B)?;
        if view.state == "connected" {
            return Err(format!(
                "A falsely returned to `Connected` after B restarted without pairing: {view:?}"
            ));
        }
        if view.state == "closed" || view.remote_left.is_some() {
            return Err(format!(
                "A fabricated a graceful leave when B restarted without pairing: {view:?}"
            ));
        }
        if view.state != "failed" {
            return Err(format!(
                "A left the terminal `Failed` state while B restarted without pairing: {view:?}"
            ));
        }
        if view.last_failure.as_deref() != Some("reconnect_exhausted") {
            return Err(format!(
                "A lost its terminal failure reason while B restarted without pairing: {view:?}"
            ));
        }
        if Instant::now() >= until {
            break;
        }
        std::thread::sleep(STATUS_POLL);
    }
    eprintln!(
        "netns actor: B restarted without pairing; A stayed Failed(reconnect_exhausted) \
         for {NO_FALSE_RECOVERY_WINDOW:?} and never faked Connected/PeerLeft"
    );
    Ok(())
}

/// Ask the engine for bare-`invite` candidates over the real control socket.
fn query_invite_candidates(
    runtime: &Path,
) -> Result<Vec<net_core::domain::InviteCandidate>, String> {
    use std::io::{BufRead, BufReader};

    let socket = control_socket(runtime);
    let mut stream = std::os::unix::net::UnixStream::connect(&socket)
        .map_err(|err| format!("cannot connect {}: {err}", socket.display()))?;
    let request = serde_json::to_string(&net_core::control::ControlRequest::new(
        net_core::domain::Command::QueryInviteCandidates,
    ))
    .map_err(|err| format!("cannot encode candidate request: {err}"))?;
    writeln!(stream, "{request}").map_err(|err| format!("cannot send candidate request: {err}"))?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|err| format!("cannot read candidate response: {err}"))?;
    let response: net_core::control::ControlResponse = serde_json::from_str(line.trim_end())
        .map_err(|err| format!("invalid candidate response: {err}"))?;
    response.invite_candidates.ok_or_else(|| {
        format!(
            "engine returned no candidate list (error: {:?})",
            response.error
        )
    })
}

fn graceful_stop_a(harness: &mut Harness, dir: &Path, holder_pid: u32) -> Result<(), String> {
    harness.engines[A].send_signal(libc::SIGTERM)?;
    let status = harness.engines[A].wait(Instant::now() + STOP_TIMEOUT)?;
    if !status.success() {
        return Err(format!(
            "engine A did not exit successfully on SIGTERM ({status})"
        ));
    }
    verify_cleanup(dir, holder_pid, "runtime-a")
}

/// The graceful path must remove the control socket, TUN interface and virtual
/// route. (A SIGKILLed engine cannot run its socket guard; its runtime dir is
/// removed with the whole test directory.)
fn verify_cleanup(dir: &Path, holder_pid: u32, runtime_name: &str) -> Result<(), String> {
    let socket = control_socket(&dir.join(runtime_name));
    support::wait_for_path_gone(&socket, Instant::now() + CLEANUP_TIMEOUT).map_err(|err| {
        format!(
            "control socket `{}` was not removed: {err}",
            socket.display()
        )
    })?;
    wait_for_tun_gone(holder_pid)
}

fn wait_for_tun_gone(holder_pid: u32) -> Result<(), String> {
    support::wait_until(Instant::now() + CLEANUP_TIMEOUT, || {
        let link = support::nsenter_output(holder_pid, "ip", &["link", "show", "dev", TUN_NAME])?;
        if link.status.success() {
            return Ok(false);
        }
        let routes = support::nsenter_ip(holder_pid, &["route", "show"])?;
        Ok(!routes.contains(VIRTUAL_SUBNET))
    })
    .map_err(|err| format!("TUN/route cleanup did not complete: {err}"))
}
