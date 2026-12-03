//! Process-level smoke test for the ticket 056 headless test harness.
//!
//! Requires `test-tun` and a Windows host. The harness spawns the real
//! `net-engine.exe` (which is built with `--mock-tun` here), then drives the
//! real named pipe through online `Reserve` → `ReserveAck` →
//! `QueryInviteCandidates` → `Pair(CreateInvite)` → `stop`.
//!
//! This is **not** acceptance evidence: no Wintun driver, no UAC, no Linux
//! peer. It only proves the harness and the reserve/ack/invite command path
//! are wired together.

#![cfg(all(windows, feature = "test-tun"))]

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

fn temp_root(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "p2p-net-harness-smoke-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

#[test]
fn smoke_reserve_ack_invite_and_stop() {
    let root = temp_root("smoke");
    let output = Command::new(env!("CARGO_BIN_EXE_headless-e2e"))
        .args([
            "--role",
            "create",
            "--config",
            root.join("config.toml").to_str().expect("utf-8 path"),
            "--data-dir",
            root.join("data").to_str().expect("utf-8 path"),
            "--log-dir",
            root.join("logs").to_str().expect("utf-8 path"),
            "--engine",
            env!("CARGO_BIN_EXE_net-engine"),
            "--smoke",
        ])
        .output()
        .expect("run headless-e2e");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "harness failed: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("smoke passed"),
        "missing smoke marker: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("p2pjoin1:"),
        "online reserve emitted no credential: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("CONNECTION INVITE"),
        "CreateInvite emitted no INVITE: {stdout}\n{stderr}"
    );
    std::fs::remove_dir_all(&root).ok();
}
