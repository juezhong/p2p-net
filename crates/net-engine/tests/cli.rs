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

/// Engine-mode arguments with one field replaced by a test value.
fn engine_args() -> Vec<String> {
    let mut args = vec![
        "--pipe",
        r"\\.\pipe\p2p-net-0123456789abcdef0123456789abcdef",
        "--nonce",
        "0123456789abcdef0123456789abcdef",
        "--gui-pid",
        "4242",
        "--protocol-version",
        "1",
        "--config",
        "/tmp/p2p-net-test/config.toml",
        "--data-dir",
        "/tmp/p2p-net-test/data",
        "--log-dir",
        "/tmp/p2p-net-test/logs",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    args.insert(0, "net-engine".to_string());
    args
}

fn run_owned(args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_net-engine"))
        .args(&args[1..])
        .output()
        .expect("net-engine binary must run")
}

#[test]
fn engine_mode_requires_every_documented_argument() {
    for index in [1usize, 3, 5, 7, 9, 11, 13] {
        // Remove one `--flag value` pair and expect the usage exit code.
        let mut args = engine_args();
        args.drain(index..index + 2);
        let output = run_owned(&args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "missing argument at {index} must exit 2"
        );
    }
}

#[test]
fn engine_mode_rejects_bad_pipe_names_and_nonces() {
    let mut args = engine_args();
    *args
        .iter_mut()
        .find(|value| value.contains("p2p-net-"))
        .unwrap() = r"\\.\pipe\other".to_string();
    assert_eq!(run_owned(&args).status.code(), Some(2));

    let mut args = engine_args();
    *args.iter_mut().find(|value| value.len() == 32).unwrap() = "zz".repeat(16);
    assert_eq!(run_owned(&args).status.code(), Some(2));
}

#[test]
fn engine_mode_rejects_a_protocol_mismatch() {
    let mut args = engine_args();
    *args.iter_mut().find(|value| *value == "1").unwrap() = "2".to_string();
    let output = run_owned(&args);
    assert_eq!(output.status.code(), Some(2));
    // On Linux the binary short-circuits before argument validation, so the
    // specific message is only asserted where engine mode actually runs.
    #[cfg(windows)]
    {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("--protocol-version"), "{stderr}");
    }
}

#[test]
fn cleanup_requires_a_tun_name() {
    let output = run(&["--cleanup"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--tun-name"), "{stderr}");
}

#[test]
fn cleanup_rejects_engine_mode_arguments() {
    let output = run(&[
        "--cleanup",
        "--tun-name",
        "p2pnet0",
        "--pipe",
        r"\\.\pipe\p2p-net-0123456789abcdef0123456789abcdef",
    ]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--pipe"), "{stderr}");
}

#[test]
fn cleanup_rejects_an_invalid_tun_name() {
    let output = run(&["--cleanup", "--tun-name", "p2p net0"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--tun-name"), "{stderr}");
}

#[cfg(not(windows))]
#[test]
fn cleanup_on_a_non_windows_host_is_explicitly_unsupported() {
    // Never touches a driver here; the mode is honest about the missing
    // Wintun backend instead of pretending cleanup succeeded.
    let output = run(&["--cleanup", "--tun-name", "p2pnet0"]);
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Windows"), "{stderr}");
}

#[cfg(not(windows))]
#[test]
fn cleanup_writes_a_failed_result_file_for_the_uninstaller() {
    // The NSIS hook reads this file because ExecShellWait cannot report the
    // elevated child's exit code. On an unsupported host it must say "failed",
    // never "ok".
    let result = std::env::temp_dir().join(format!(
        "p2p-net-cleanup-result-cli-{}.txt",
        std::process::id()
    ));
    let result_text = result.to_string_lossy().into_owned();
    let output = run(&[
        "--cleanup",
        "--tun-name",
        "p2pnet0",
        "--result-file",
        &result_text,
    ]);
    assert_eq!(output.status.code(), Some(3));
    let contents = std::fs::read_to_string(&result).expect("result file must be written");
    assert!(contents.starts_with("failed"), "{contents:?}");
    std::fs::remove_file(&result).ok();
}

#[test]
fn engine_mode_rejects_relative_and_unc_paths() {
    for path in ["relative/config.toml", r"\\server\share\config.toml"] {
        let mut args = engine_args();
        *args
            .iter_mut()
            .find(|value| value.ends_with("config.toml"))
            .unwrap() = path.to_string();
        assert_eq!(
            run_owned(&args).status.code(),
            Some(2),
            "path {path:?} must exit 2"
        );
    }
}
