//! End-to-end checks for the ticket 018 config commands.
//!
//! These run the real `p2p-net` binary, pipe the interactive role choices, and
//! assert file modes, pending actions and non-leakage. They never touch `/etc`
//! or the real user's home: every path is injected through
//! `P2P_NET_CONFIG`/`XDG_CONFIG_HOME`.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use net_core::pairing::encode_pairing_text;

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
"#;

fn unique_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("p2p-net-cli-018-{}-{label}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn p2p_net() -> Command {
    Command::new(env!("CARGO_BIN_EXE_p2p-net"))
}

fn run_with_stdin(mut command: Command, stdin: &str) -> Output {
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn p2p-net");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for p2p-net")
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

fn invite() -> String {
    encode_pairing_text("sdk-invite", "10.77.0.1".parse().unwrap())
}

#[test]
fn config_init_creator_writes_0600_config_and_marker_without_root() {
    let dir = unique_dir("creator");
    let config = dir.join("p2p-net").join("config.toml");

    let output = run_with_stdin(
        {
            let mut command = p2p_net();
            command
                .args(["config", "init"])
                .env("P2P_NET_CONFIG", &config)
                .env_remove("SUDO_UID")
                .env_remove("SUDO_GID");
            command
        },
        "1\n",
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(config.exists());
    assert_eq!(mode(&config), 0o600);
    assert_eq!(mode(&dir.join("p2p-net")), 0o700);
    assert!(dir.join("p2p-net").join("pending-create").exists());
    let text = fs::read_to_string(&config).expect("read config");
    assert!(text.contains("10.77.0.1"), "{text}");
    assert!(!text.contains("/etc/p2p-net"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_init_joiner_writes_config_and_pending_invite() {
    let dir = unique_dir("joiner");
    let config = dir.join("p2p-net").join("config.toml");
    let invite = invite();

    let output = run_with_stdin(
        {
            let mut command = p2p_net();
            command
                .args(["config", "init"])
                .env("P2P_NET_CONFIG", &config)
                .env_remove("SUDO_UID")
                .env_remove("SUDO_GID");
            command
        },
        &format!("2\n{invite}\n"),
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = fs::read_to_string(&config).expect("read config");
    assert!(text.contains("10.77.0.2"), "{text}");
    assert!(text.contains("10.77.0.1"), "{text}");
    let pending = dir.join("p2p-net").join("pending-join.txt");
    assert_eq!(mode(&pending), 0o600);
    assert_eq!(fs::read_to_string(&pending).expect("read pending"), invite);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_init_refuses_to_overwrite_an_existing_config() {
    let dir = unique_dir("exists");
    let config = dir.join("config.toml");
    fs::write(&config, VALID).expect("pre-existing config");

    let output = run_with_stdin(
        {
            let mut command = p2p_net();
            command
                .args(["config", "init"])
                .env("P2P_NET_CONFIG", &config)
                .env_remove("SUDO_UID")
                .env_remove("SUDO_GID");
            command
        },
        "1\n",
    );

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("已存在"), "{stderr}");
    assert_eq!(fs::read_to_string(&config).expect("read"), VALID);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_show_never_leaks_the_pending_invite() {
    let dir = unique_dir("show");
    let config = dir.join("config.toml");
    fs::write(&config, VALID).expect("config");
    fs::write(dir.join("pending-join.txt"), "SECRET-INVITE-TEXT").expect("pending");

    let output = p2p_net()
        .args(["config", "show"])
        .env("P2P_NET_CONFIG", &config)
        .env_remove("SUDO_UID")
        .env_remove("SUDO_GID")
        .output()
        .expect("run p2p-net");

    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("[network]"), "{stdout}");
    assert!(!stdout.contains("SECRET-INVITE-TEXT"), "{stdout}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_path_reports_absolute_path_source_and_pending() {
    let dir = unique_dir("path");
    fs::create_dir_all(dir.join("p2p-net")).expect("config dir");
    let config = dir.join("p2p-net").join("config.toml");
    fs::write(&config, VALID).expect("config");
    let pending = dir.join("p2p-net").join("pending-join.txt");
    fs::write(&pending, "invite").expect("pending");

    let output = p2p_net()
        .args(["config", "path"])
        .env("XDG_CONFIG_HOME", &dir)
        .env_remove("P2P_NET_CONFIG")
        .env_remove("SUDO_UID")
        .env_remove("SUDO_GID")
        .output()
        .expect("run p2p-net");

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(&config.display().to_string()), "{stdout}");
    assert!(stdout.contains("当前用户"), "{stdout}");
    assert!(stdout.contains("pending-join.txt"), "{stdout}");
    assert!(!stdout.contains("/etc/p2p-net"), "{stdout}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_path_without_a_config_suggests_config_init() {
    let dir = unique_dir("path-missing");
    let config = dir.join("p2p-net").join("config.toml");

    let output = p2p_net()
        .args(["config", "path"])
        .env("P2P_NET_CONFIG", &config)
        .env_remove("SUDO_UID")
        .env_remove("SUDO_GID")
        .output()
        .expect("run p2p-net");

    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("尚未创建"), "{stdout}");
    assert!(stdout.contains("config init"), "{stdout}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_check_lets_the_environment_override_an_explicit_path() {
    let dir = unique_dir("check-env");
    let valid = dir.join("valid.toml");
    fs::write(&valid, VALID).expect("valid config");
    let invalid = dir.join("invalid.toml");
    fs::write(&invalid, VALID.replace("mtu = 1160", "mtu = 2000")).expect("invalid config");

    let output = p2p_net()
        .args(["config", "check", "--config"])
        .arg(&invalid)
        .env("P2P_NET_CONFIG", &valid)
        .env_remove("SUDO_UID")
        .env_remove("SUDO_GID")
        .output()
        .expect("run p2p-net");

    assert_eq!(
        output.status.code(),
        Some(0),
        "P2P_NET_CONFIG must win over --config; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_show_missing_file_exits_two_with_the_next_step() {
    let dir = unique_dir("show-missing");
    let config = dir.join("config.toml");

    let output = p2p_net()
        .args(["config", "show"])
        .env("P2P_NET_CONFIG", &config)
        .env_remove("SUDO_UID")
        .env_remove("SUDO_GID")
        .output()
        .expect("run p2p-net");

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("config init"), "{stderr}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_init_accepts_a_directory_target_and_reports_the_file() {
    let dir = unique_dir("dir-target");
    let requested = format!("{}/", dir.display());
    let config = dir.join("config.toml");

    let output = run_with_stdin(
        {
            let mut command = p2p_net();
            command
                .args(["config", "init", "--config", &requested])
                .env_remove("P2P_NET_CONFIG")
                .env_remove("SUDO_UID")
                .env_remove("SUDO_GID");
            command
        },
        "1\n",
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(config.is_file(), "config written into the directory");
    assert!(
        dir.join("pending-create").is_file(),
        "pending beside config"
    );
    assert!(
        stdout.contains("配置目录:") && stdout.contains("配置文件:"),
        "directory → file diagnostic missing: {stdout}"
    );
    assert!(stdout.contains(&config.display().to_string()), "{stdout}");
    assert!(!stdout.contains("已存在"), "{stdout}");
    fs::remove_dir_all(&dir).ok();
}
