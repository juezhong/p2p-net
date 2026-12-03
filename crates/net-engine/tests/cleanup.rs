//! Process-level Windows check for `net-engine --cleanup` (ticket 062).
//!
//! Only the mutex guard is exercised here: holding
//! `Global\p2p-net-<tun_name>` must make cleanup exit 12 before it loads
//! Wintun or touches any adapter. Real adapter/driver removal is Windows
//! real-machine-only (SPEC §18.11.2).

#![cfg(windows)]

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use net_engine::platform::windows::acquire_instance_mutex;

fn unique_tun_name() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "p2p{:08x}",
        (std::process::id() as usize)
            .wrapping_mul(0x9e37_79b9)
            .wrapping_add(NEXT.fetch_add(1, Ordering::SeqCst))
    )
}

#[test]
fn cleanup_is_refused_while_an_engine_holds_the_mutex() {
    let tun_name = unique_tun_name();
    let held = acquire_instance_mutex(&tun_name).expect("hold the instance mutex");

    let output = Command::new(env!("CARGO_BIN_EXE_net-engine"))
        .args(["--cleanup", "--tun-name", &tun_name])
        .output()
        .expect("net-engine must run");

    assert_eq!(
        output.status.code(),
        Some(12),
        "a running engine must block cleanup: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("running"), "{stderr}");

    drop(held);
}
