//! `p2p-net run --dry-run` in an unprivileged user+network namespace
//! (SPEC §10.3, §12.1; ticket 006).
//!
//! The outer test re-execs itself inside `unshare -Urn --map-root-user`,
//! mirroring `crates/net-core/tests/tun_kernel.rs`. When unprivileged user
//! namespaces are unavailable the test prints an explicit SKIP reason.

#![cfg(target_os = "linux")]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Set in the re-exec'd child so it runs the real assertions.
const IN_NETNS: &str = "P2PNET_TEST_RUN_DRY_RUN_IN_NETNS";
/// Name of this test as libtest knows it, for `--exact`.
const TEST_NAME: &str = "run_dry_run_in_userns";

const VALID: &str = r#"
[network]
name = "dry-run-test"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pdry0"

[[peers]]
ip = "10.77.0.2"
"#;

#[test]
fn run_dry_run_in_userns() {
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
            eprintln!("SKIP run --dry-run test: `unshare` is unavailable: {error}");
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
                "SKIP run --dry-run test: unprivileged user namespaces are denied: {}",
                stderr_trim(&output)
            );
            return;
        }
        Err(error) => {
            eprintln!("SKIP run --dry-run test: cannot run `unshare`: {error}");
            return;
        }
    }

    let exe = env::current_exe().expect("current test executable");
    let exe = exe.to_str().expect("test executable path is UTF-8");
    eprintln!("run --dry-run test: re-executing inside `unshare -Urn --map-root-user`");
    let status = Command::new("unshare")
        .args(["-Urn", "--map-root-user", exe])
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
        .env(IN_NETNS, "1")
        .status()
        .expect("failed to re-exec the test inside a user namespace");
    assert!(
        status.success(),
        "run --dry-run test failed inside the user namespace ({status})"
    );
}

fn run_inside_namespace() {
    if !Path::new("/dev/net/tun").exists() {
        eprintln!("SKIP run --dry-run test: /dev/net/tun is missing");
        return;
    }
    if Command::new("ip").arg("-V").output().is_err() {
        eprintln!("SKIP run --dry-run test: `ip` is unavailable");
        return;
    }

    let dir = unique_dir("valid");
    let valid_path = write_config(&dir, "config.toml", VALID);

    let output = p2p_net_dry_run(&valid_path);
    assert_eq!(
        output.status.code(),
        Some(0),
        "valid config should pass preflight; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("dry run") && stdout.contains("preflight passed"),
        "unexpected stdout: {stdout}"
    );

    let invalid = VALID.replace("mtu = 1160", "mtu = 2000");
    let invalid_path = write_config(&dir, "invalid.toml", &invalid);
    let output = p2p_net_dry_run(&invalid_path);
    assert_eq!(
        output.status.code(),
        Some(2),
        "invalid MTU should exit 2; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    fs::remove_dir_all(&dir).ok();
}

fn unique_dir(label: &str) -> PathBuf {
    let dir = env::temp_dir().join(format!("p2p-net-dry-run-{}-{label}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_config(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, contents).expect("write config");
    path
}

fn p2p_net_dry_run(config: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_p2p-net"))
        .args(["run", "--dry-run", "--config"])
        .arg(config)
        .output()
        .expect("run p2p-net run --dry-run")
}

fn stderr_trim(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}
