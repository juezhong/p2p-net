//! Process-level tests for the `net-engine` skeleton (ticket 054).
//!
//! These run on Linux and CI: `--version` is the GUI preflight contract and
//! `--self-test-tun` argument validation is pure. The Windows driver self-test
//! itself is unverified here and must run elevated on a real Win10/11 x64 host.

use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_net-engine"))
        .args(args)
        .output()
        .expect("net-engine binary must run")
}

#[test]
fn version_is_the_gui_preflight_shape() {
    let output = run(&["--version"]);
    assert!(
        output.status.success(),
        "--version must not require elevation"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim(),
        format!("net-engine {} (protocol 1)", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn self_test_requires_a_config_argument() {
    let output = run(&["--self-test-tun"]);
    assert_eq!(output.status.code(), Some(2), "clap usage errors exit 2");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--config"),
        "the usage error must name --config: {stderr}"
    );
}

#[test]
fn self_test_rejects_a_relative_config_path() {
    let output = run(&["--self-test-tun", "--config", "config.toml"]);
    assert_eq!(output.status.code(), Some(2), "bad path is a usage error");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("absolute"),
        "the error must say the path is not absolute: {stderr}"
    );
}

#[test]
fn self_test_rejects_a_unc_config_path() {
    // The absolute-UNC check is platform-neutral on purpose: Windows rejects
    // UNC config paths even though Linux paths cannot express them.
    let output = run(&["--self-test-tun", "--config", "//server/share/config.toml"]);
    assert_eq!(output.status.code(), Some(2), "UNC is a usage error");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("UNC"),
        "the error must mention UNC: {stderr}"
    );
}

#[test]
fn config_without_self_test_is_rejected() {
    let output = run(&["--config", "/tmp/config.toml"]);
    assert_eq!(output.status.code(), Some(2));
}
