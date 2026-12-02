//! End-to-end checks for `p2p-net config check` (ticket 001 acceptance).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const VALID: &str = r#"
[network]
name = "home"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[[peers]]
ip = "10.77.0.2"
label = "desktop"

[log]
level = "info"
"#;

fn unique_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("p2p-net-cli-{}-{label}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_config(dir: &Path, contents: &str) -> PathBuf {
    let path = dir.join("config.toml");
    fs::write(&path, contents).expect("write config");
    path
}

fn p2p_net() -> Command {
    Command::new(env!("CARGO_BIN_EXE_p2p-net"))
}

#[test]
fn valid_config_exits_zero() {
    let dir = unique_dir("valid");
    let path = write_config(&dir, VALID);

    let output = p2p_net()
        .args(["config", "check", "--config"])
        .arg(&path)
        .output()
        .expect("run p2p-net");

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn invalid_config_exits_two_with_stable_category() {
    let dir = unique_dir("invalid");
    let invalid = VALID.replace("mtu = 1160", "mtu = 2000");
    let path = write_config(&dir, &invalid);

    let output = p2p_net()
        .args(["config", "check", "--config"])
        .arg(&path)
        .output()
        .expect("run p2p-net");

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("config"),
        "expected a stable config category, got: {stderr}"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn missing_config_file_exits_two() {
    let dir = unique_dir("missing");
    let path = dir.join("does-not-exist.toml");

    let output = p2p_net()
        .args(["config", "check", "--config"])
        .arg(&path)
        .output()
        .expect("run p2p-net");

    assert_eq!(output.status.code(), Some(2));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn default_config_path_uses_xdg_config_home() {
    let dir = unique_dir("xdg");
    let config_dir = dir.join("p2p-net");
    fs::create_dir_all(&config_dir).expect("create xdg dir");
    let path = config_dir.join("config.toml");
    fs::write(&path, VALID).expect("write config");

    let output = p2p_net()
        .args(["config", "check"])
        .env("XDG_CONFIG_HOME", &dir)
        .output()
        .expect("run p2p-net");

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}
