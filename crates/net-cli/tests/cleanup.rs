//! `p2p-net run` cleanup on SIGINT and SIGKILL (SPEC §7.4, §10.5, §12.1;
//! ticket 007).
//!
//! The test re-execs itself inside `unshare -Urn --map-root-user`, like
//! `crates/net-core/tests/tun_kernel.rs`. It starts the real binary, waits for
//! the TUN interface, signals the process, and then asserts that neither the
//! interface nor the `10.77.0.0/24` route survives.
//!
//! - `SIGINT` runs the normal RAII path: route removed, socket removed, fd
//!   closed and the interface deleted by the kernel.
//! - `SIGKILL` cannot run cleanup; the interface (and the routes that reference
//!   it) must still disappear when the process dies and the fd closes.
//!
//! When unprivileged user namespaces, `ip` or `/dev/net/tun` are unavailable,
//! the test prints an explicit SKIP reason instead of pretending to pass.

#![cfg(target_os = "linux")]

use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Set in the re-exec'd child so it runs the real assertions.
const IN_NETNS: &str = "P2PNET_TEST_CLEANUP_IN_NETNS";
/// Name of this test as libtest knows it, for `--exact`.
const TEST_NAME: &str = "cleanup_in_userns";
const TUN_NAME: &str = "p2pnet0";
const SUBNET: &str = "10.77.0.0/24";

const CONFIG: &str = r#"
[network]
name = "cleanup-test"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[[peers]]
ip = "10.77.0.2"
"#;

#[test]
fn cleanup_in_userns() {
    if env::var_os(IN_NETNS).is_some() {
        run_inside_namespace();
    } else {
        reexec_inside_namespace();
    }
}

fn reexec_inside_namespace() {
    match Command::new("unshare").arg("--version").output() {
        Ok(_) => {}
        Err(error) => {
            eprintln!("SKIP cleanup test: `unshare` is unavailable: {error}");
            return;
        }
    }

    match Command::new("unshare")
        .args(["-Urn", "--map-root-user", "--", "true"])
        .output()
    {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            eprintln!(
                "SKIP cleanup test: unprivileged user namespaces are denied: {}",
                stderr_trim(&output)
            );
            return;
        }
        Err(error) => {
            eprintln!("SKIP cleanup test: cannot run `unshare`: {error}");
            return;
        }
    }

    let exe = env::current_exe().expect("current test executable");
    let exe = exe.to_str().expect("test executable path is UTF-8");
    eprintln!("cleanup test: re-executing inside `unshare -Urn --map-root-user`");
    let status = Command::new("unshare")
        .args(["-Urn", "--map-root-user", exe])
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
        .env(IN_NETNS, "1")
        .status()
        .expect("failed to re-exec the test inside a user namespace");
    assert!(
        status.success(),
        "cleanup test failed inside the user namespace ({status})"
    );
}

fn run_inside_namespace() {
    if !Path::new("/dev/net/tun").exists() {
        eprintln!("SKIP cleanup test: /dev/net/tun is missing");
        return;
    }
    if Command::new("ip").arg("-V").output().is_err() {
        eprintln!("SKIP cleanup test: `ip` is unavailable");
        return;
    }

    let dir = unique_dir();
    let runtime_dir = dir.join("runtime");
    fs::create_dir_all(&runtime_dir).expect("create XDG_RUNTIME_DIR");
    let config = dir.join("config.toml");
    fs::write(&config, CONFIG).expect("write config");

    sigint_cleans_up(&config, &runtime_dir);
    sigkill_leaves_nothing(&config, &runtime_dir);

    let _ = fs::remove_dir_all(&dir);
}

fn sigint_cleans_up(config: &Path, runtime_dir: &Path) {
    let mut child = spawn_run(config, runtime_dir);
    assert!(
        wait_for_interface(true, Duration::from_secs(10)),
        "TUN interface did not appear; stderr: {}",
        read_stderr(&mut child)
    );
    assert!(route_present(), "subnet route was not installed");

    send_signal(&child, libc::SIGINT);
    let status = wait_with_timeout(&mut child, Duration::from_secs(10));
    assert!(
        status.success(),
        "SIGINT should exit successfully, got {status}; stderr: {}",
        read_stderr(&mut child)
    );

    assert!(
        wait_for_interface(false, Duration::from_secs(5)),
        "interface leaked after SIGINT"
    );
    assert!(!route_present(), "subnet route leaked after SIGINT");
    let socket = runtime_dir.join("p2p-net").join("control.sock");
    assert!(
        !socket.exists(),
        "control socket leaked after SIGINT: {}",
        socket.display()
    );
}

fn sigkill_leaves_nothing(config: &Path, runtime_dir: &Path) {
    let mut child = spawn_run(config, runtime_dir);
    assert!(
        wait_for_interface(true, Duration::from_secs(10)),
        "TUN interface did not appear for the SIGKILL case; stderr: {}",
        read_stderr(&mut child)
    );
    assert!(route_present(), "subnet route was not installed");

    send_signal(&child, libc::SIGKILL);
    let status = wait_with_timeout(&mut child, Duration::from_secs(10));
    assert!(
        !status.success(),
        "SIGKILL should not be reported as a clean exit: {status}"
    );

    // No cleanup guard runs on SIGKILL; closing the TUN fd must make the
    // kernel delete the interface and every route that referenced it.
    assert!(
        wait_for_interface(false, Duration::from_secs(5)),
        "kernel did not remove the interface after SIGKILL"
    );
    assert!(
        !route_present(),
        "subnet route leaked after SIGKILL; kernel should drop routes of a deleted device"
    );
}

fn spawn_run(config: &Path, runtime_dir: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_p2p-net"))
        .args(["run", "--config"])
        .arg(config)
        .env("XDG_RUNTIME_DIR", runtime_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `p2p-net run`")
}

fn send_signal(child: &Child, signal: libc::c_int) {
    let pid = child.id() as libc::pid_t;
    // SAFETY: `pid` is the direct child we just spawned and `signal` is a
    // valid signal number.
    let result = unsafe { libc::kill(pid, signal) };
    assert_eq!(
        result,
        0,
        "kill({pid}, {signal}) failed: {}",
        std::io::Error::last_os_error()
    );
}

fn wait_with_timeout(child: &mut Child, timeout: Duration) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait on p2p-net") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("p2p-net did not exit within {timeout:?}");
        }
        sleep(Duration::from_millis(20));
    }
}

fn read_stderr(child: &mut Child) -> String {
    let mut text = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut text);
    }
    text
}

fn wait_for_interface(present: bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if interface_present() == present {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(20));
    }
}

fn interface_present() -> bool {
    Command::new("ip")
        .args(["link", "show", "dev", TUN_NAME])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn route_present() -> bool {
    let output = Command::new("ip")
        .args(["route", "show"])
        .output()
        .expect("run `ip route show`");
    String::from_utf8_lossy(&output.stdout).contains(SUBNET)
}

fn unique_dir() -> PathBuf {
    let dir = env::temp_dir().join(format!("p2p-net-cleanup-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn stderr_trim(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}
