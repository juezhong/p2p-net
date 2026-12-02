//! End-to-end checks for the config commands (tickets 018/026).
//!
//! These run the real `p2p-net` binary, pipe the interactive role choices, and
//! assert file modes, the absence of any `pending-*` file, and non-leakage.
//! They never touch `/etc` or the real user's home: every path is injected
//! through `P2P_NET_CONFIG`/`XDG_CONFIG_HOME`.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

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

fn dir_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read config dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn config_init_creator_writes_only_config_toml_without_root() {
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
    assert_eq!(
        dir_entries(config.parent().unwrap()),
        vec!["config.toml".to_string()],
        "config init must not leave a pending file"
    );
    let text = fs::read_to_string(&config).expect("read config");
    assert!(text.contains("10.77.0.1"), "{text}");
    assert!(
        !text.contains("[[peers]]"),
        "the inviter starts empty: {text}"
    );
    assert!(!text.contains("/etc/p2p-net"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_init_joiner_registers_the_given_address_only() {
    let dir = unique_dir("joiner");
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
        "2\n10.77.0.3\n",
    );

    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = fs::read_to_string(&config).expect("read config");
    assert!(text.contains("10.77.0.3"), "{text}");
    assert!(!text.contains("[[peers]]"), "no roster is written: {text}");
    assert_eq!(
        dir_entries(config.parent().unwrap()),
        vec!["config.toml".to_string()],
        "config init must not leave a pending file"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_init_address_flag_skips_the_role_prompt() {
    let dir = unique_dir("address-flag");
    let config = dir.join("p2p-net").join("config.toml");

    let output = p2p_net()
        .args(["config", "init", "--address", "10.77.0.4"])
        .env("P2P_NET_CONFIG", &config)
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
    let text = fs::read_to_string(&config).expect("read config");
    assert!(text.contains("10.77.0.4"), "{text}");
    assert_eq!(dir_entries(config.parent().unwrap()), ["config.toml"]);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_init_joiner_rejects_an_invalid_address() {
    let dir = unique_dir("bad-address");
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
        "2\n10.77.0.1\n",
    );

    assert_eq!(output.status.code(), Some(2));
    assert!(!config.exists(), "an invalid address writes nothing");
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
fn config_set_address_corrects_an_empty_config_but_refuses_after_joining() {
    let dir = unique_dir("set-address");
    let config = dir.join("p2p-net").join("config.toml");

    let init = run_with_stdin(
        {
            let mut command = p2p_net();
            command
                .args(["config", "init"])
                .env("P2P_NET_CONFIG", &config)
                .env_remove("SUDO_UID")
                .env_remove("SUDO_GID");
            command
        },
        "2\n10.77.0.2\n",
    );
    assert_eq!(init.status.code(), Some(0));

    let output = p2p_net()
        .args(["config", "set-address", "10.77.0.3"])
        .env("P2P_NET_CONFIG", &config)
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
    assert!(fs::read_to_string(&config)
        .expect("read")
        .contains("10.77.0.3"));

    // Once peers exist (the node has joined), the address is settled.
    mark_joined(&config);
    let output = p2p_net()
        .args(["config", "set-address", "10.77.0.4"])
        .env("P2P_NET_CONFIG", &config)
        .env_remove("SUDO_UID")
        .env_remove("SUDO_GID")
        .output()
        .expect("run p2p-net");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("加入"), "{stderr}");
    fs::remove_dir_all(&dir).ok();
}

/// Replace the config with one that already has a peer (as a successful join
/// would), so `set-address` sees a settled network.
fn mark_joined(config: &Path) {
    fs::write(config, VALID).expect("write joined config");
}

#[test]
fn config_show_prints_only_the_configuration() {
    let dir = unique_dir("show");
    let config = dir.join("config.toml");
    fs::write(&config, VALID).expect("config");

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
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn config_path_reports_absolute_path_and_has_no_pending_mention() {
    let dir = unique_dir("path");
    fs::create_dir_all(dir.join("p2p-net")).expect("config dir");
    let config = dir.join("p2p-net").join("config.toml");
    fs::write(&config, VALID).expect("config");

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
    assert!(stdout.contains("只需移动 config.toml"), "{stdout}");
    assert!(!stdout.contains("pending"), "{stdout}");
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
    assert_eq!(
        dir_entries(&dir),
        vec!["config.toml".to_string()],
        "config init must not leave a pending file"
    );
    assert!(
        stdout.contains("配置目录:") && stdout.contains("配置文件:"),
        "directory → file diagnostic missing: {stdout}"
    );
    assert!(stdout.contains(&config.display().to_string()), "{stdout}");
    assert!(!stdout.contains("已存在"), "{stdout}");
    fs::remove_dir_all(&dir).ok();
}
