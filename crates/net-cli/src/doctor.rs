//! `p2p-net doctor`: read-only diagnosis of the host and the running engine
//! (SPEC §10.3; ticket 008).
//!
//! Every input is collected in [`DoctorEnv`] so tests can inject temporary
//! paths and fabricated status snapshots without root, a real TUN device or a
//! running daemon. Exit code is the highest SPEC §10.1 severity found; warnings
//! and informational checks (such as “需已连接 peer 才能验证 DATAGRAM”) do not
//! fail the command.

use std::path::{Path, PathBuf};

use net_core::actor::{PeerStatus, StatusSnapshot};
use net_core::config::{load_config, NetworkConfig, MIN_MTU};
use net_core::config_path::resolve_config_target;
use net_core::control::default_socket_path;
use net_core::domain::{Command, SessionState};
use net_core::tun::{caps_have_net_admin, interface_exists, read_cap_eff, TUN_DEV_PATH};

use crate::client::{self, ClientError};

/// Where Linux exposes the effective capability set.
const PROC_STATUS: &str = "/proc/self/status";

/// Problem severity, ordered exactly like the exit codes of SPEC §10.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Configuration error (exit code 2).
    Config = 2,
    /// TUN, permission or route problem (exit code 3).
    TunRoute = 3,
    /// No direct path (exit code 4).
    NoDirectPath = 4,
    /// Pairing or authentication failure (exit code 5).
    Pairing = 5,
    /// Session/link failure, including missing DATAGRAM support (exit code 6).
    Session = 6,
    /// Internal error (exit code 7).
    Internal = 7,
}

impl Severity {
    /// SPEC §10.1 exit code for this severity.
    pub fn code(self) -> u8 {
        self as u8
    }

    /// Map a `NetError` exit code back to the severity that produced it.
    pub fn from_exit_code(code: u8) -> Self {
        match code {
            2 => Self::Config,
            3 => Self::TunRoute,
            4 => Self::NoDirectPath,
            5 => Self::Pairing,
            6 => Self::Session,
            _ => Self::Internal,
        }
    }
}

/// Outcome of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckResult {
    /// The check passed.
    Pass,
    /// The check failed with the given severity.
    Fail(Severity),
    /// Informational note; does not change the exit code.
    Info,
}

/// One named doctor check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Stable check name shown to the user.
    pub label: &'static str,
    /// Outcome.
    pub result: CheckResult,
    /// Human-readable evidence or remedy.
    pub detail: String,
}

/// Aggregated doctor result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Checks in display order.
    pub checks: Vec<Check>,
    /// Highest severity found, as a SPEC §10.1 exit code.
    pub exit_code: u8,
}

/// What the control socket probe learned.
#[derive(Debug, Clone, PartialEq)]
pub enum DaemonProbe {
    /// No socket or no daemon to talk to.
    Unavailable(String),
    /// The daemon replied but the request failed.
    Failed {
        /// Exit code for the failure.
        exit_code: u8,
        /// Failure detail.
        detail: String,
    },
    /// A status snapshot from the running engine.
    Snapshot(StatusSnapshot),
}

/// All inputs read by [`diagnose`], injectable for tests.
#[derive(Debug, Clone)]
pub struct DoctorEnv {
    /// Path to the TUN clone device.
    pub tun_device: PathBuf,
    /// Path to a `/proc/<pid>/status`-shaped fixture.
    pub proc_status: PathBuf,
    /// Resolved configuration path, when one exists.
    pub config_path: Option<PathBuf>,
    /// Loaded configuration or its validation error.
    pub config: Option<Result<NetworkConfig, String>>,
    /// Result of the same-name interface check; `None` means it was skipped.
    pub interface_exists: Option<Result<bool, String>>,
    /// Control socket / daemon probe.
    pub daemon: DaemonProbe,
}

impl DoctorEnv {
    /// Collect the real host inputs.
    pub fn production(explicit: Option<&Path>) -> Self {
        // Same resolver as `run`, `config check` and the interactive CLI:
        // env, explicit `--config`, sudo caller, then current user, with a
        // directory target normalized to `<dir>/config.toml` (ticket 018/025).
        let (config_path, config) = resolve_doctor_config(explicit);
        let interface_exists = match &config {
            Some(Ok(config)) => {
                Some(interface_exists(&config.tun_name).map_err(|error| error.to_string()))
            }
            _ => None,
        };
        Self {
            tun_device: PathBuf::from(TUN_DEV_PATH),
            proc_status: PathBuf::from(PROC_STATUS),
            config_path,
            config,
            interface_exists,
            daemon: probe_daemon(),
        }
    }
}

/// Resolve and load the configuration for the doctor.
///
/// An unsupported target (FIFO/socket/device) is surfaced as a configuration
/// error keyed by its path, so the doctor reports “路径类型不支持” instead of
/// falling back to the generic “no path” message.
fn resolve_doctor_config(
    explicit: Option<&Path>,
) -> (Option<PathBuf>, Option<Result<NetworkConfig, String>>) {
    match resolve_config_target(explicit) {
        Ok(Some(resolved)) => {
            let config = load_config(&resolved.path).map_err(|error| error.to_string());
            (Some(resolved.path), Some(config))
        }
        Ok(None) => (None, None),
        Err(error) => (
            Some(error.path().to_path_buf()),
            Some(Err(error.to_string())),
        ),
    }
}

/// Run the doctor with the real environment.
pub fn run(explicit: Option<&Path>) -> std::process::ExitCode {
    let report = diagnose(&DoctorEnv::production(explicit));
    for check in &report.checks {
        println!("{} {}: {}", marker(check.result), check.label, check.detail);
    }
    println!("doctor: 最高严重级别退出码 {}", report.exit_code);
    std::process::ExitCode::from(report.exit_code)
}

/// Evaluate every check against `env`.
pub fn diagnose(env: &DoctorEnv) -> Report {
    let checks = vec![
        config_check(env),
        tun_check(env),
        capability_check(env),
        interface_check(env),
        daemon_check(env),
        datagram_check(env),
        control_channel_check(env),
        control_replay_check(env),
    ];
    let exit_code = checks
        .iter()
        .filter_map(|check| match check.result {
            CheckResult::Fail(severity) => Some(severity.code()),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    Report { checks, exit_code }
}

fn marker(result: CheckResult) -> &'static str {
    match result {
        CheckResult::Pass => "[通过]",
        CheckResult::Fail(_) => "[失败]",
        CheckResult::Info => "[提示]",
    }
}

fn config_check(env: &DoctorEnv) -> Check {
    const LABEL: &str = "配置校验";
    if env.config_path.is_none() {
        return Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::Config),
            detail: "无法解析默认配置路径（XDG_CONFIG_HOME 与 HOME 均未设置）".to_string(),
        };
    }
    match &env.config {
        Some(Ok(config)) => Check {
            label: LABEL,
            result: CheckResult::Pass,
            detail: format!(
                "配置有效：{}（{} 个 peer）",
                config.name,
                config.peers.len()
            ),
        },
        Some(Err(error)) => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::Config),
            detail: error.clone(),
        },
        None => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::Config),
            detail: "配置尚未加载".to_string(),
        },
    }
}

fn tun_check(env: &DoctorEnv) -> Check {
    const LABEL: &str = "/dev/net/tun";
    if env.tun_device.exists() {
        Check {
            label: LABEL,
            result: CheckResult::Pass,
            detail: format!("{} 存在", env.tun_device.display()),
        }
    } else {
        Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::TunRoute),
            detail: format!(
                "{} 不存在；加载 tun 内核模块或修正设备节点",
                env.tun_device.display()
            ),
        }
    }
}

fn capability_check(env: &DoctorEnv) -> Check {
    const LABEL: &str = "CAP_NET_ADMIN";
    match read_cap_eff(&env.proc_status) {
        Ok(Some(caps)) if caps_have_net_admin(caps) => Check {
            label: LABEL,
            result: CheckResult::Pass,
            detail: format!(
                "CapEff 已包含 CAP_NET_ADMIN（{}）",
                env.proc_status.display()
            ),
        },
        Ok(Some(_)) => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::TunRoute),
            detail: "CapEff 缺少 CAP_NET_ADMIN；以 root（sudo）运行，或授予 CAP_NET_ADMIN"
                .to_string(),
        },
        Ok(None) => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::TunRoute),
            detail: format!("无法从 {} 解析 CapEff", env.proc_status.display()),
        },
        Err(error) => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::TunRoute),
            detail: format!("无法读取 {}: {error}", env.proc_status.display()),
        },
    }
}

fn interface_check(env: &DoctorEnv) -> Check {
    const LABEL: &str = "同名接口";
    match (&env.config, &env.interface_exists) {
        (Some(Err(_)), _) | (None, _) => Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: "配置无效，跳过同名接口检查".to_string(),
        },
        (Some(Ok(_)), Some(Err(error))) => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::TunRoute),
            detail: error.clone(),
        },
        (Some(Ok(config)), Some(Ok(true))) => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::TunRoute),
            detail: format!(
                "接口 {} 已存在；先执行 `ip link del {}`（不会自动接管）",
                config.tun_name, config.tun_name
            ),
        },
        (Some(Ok(config)), Some(Ok(false))) => Check {
            label: LABEL,
            result: CheckResult::Pass,
            detail: format!("接口名 {} 可用", config.tun_name),
        },
        (Some(Ok(_)), None) => Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: "未执行同名接口检查".to_string(),
        },
    }
}

fn daemon_check(env: &DoctorEnv) -> Check {
    const LABEL: &str = "控制 socket";
    match &env.daemon {
        // SPEC §11: when the socket is unreachable every control subcommand
        // reports “先运行 p2p-net run” and exits 3.
        DaemonProbe::Unavailable(detail) => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::TunRoute),
            detail: detail.clone(),
        },
        DaemonProbe::Failed { exit_code, detail } => Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::from_exit_code(*exit_code)),
            detail: detail.clone(),
        },
        DaemonProbe::Snapshot(snapshot) => Check {
            label: LABEL,
            result: CheckResult::Pass,
            detail: format!(
                "守护进程可用（engine {}，{} 个 peer）",
                snapshot.engine.as_str(),
                snapshot.peers.len()
            ),
        },
    }
}

/// Report whether connected peers expose an authenticated control channel
/// (needed for peer introduction, ticket 021).
fn control_channel_check(env: &DoctorEnv) -> Check {
    const LABEL: &str = "控制通道";
    let DaemonProbe::Snapshot(snapshot) = &env.daemon else {
        return Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: "需已连接 peer 才能验证控制通道".to_string(),
        };
    };
    let connected: Vec<&PeerStatus> = snapshot
        .peers
        .iter()
        .filter(|peer| peer.state == SessionState::Connected)
        .collect();
    if connected.is_empty() {
        return Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: "需已连接 peer 才能验证控制通道".to_string(),
        };
    }
    let available: Vec<String> = connected
        .iter()
        .filter(|peer| peer.control_available)
        .map(|peer| peer.peer.to_string())
        .collect();
    if available.len() == connected.len() {
        Check {
            label: LABEL,
            result: CheckResult::Pass,
            detail: format!(
                "peer {}: 控制通道可用（可用于介绍配对）",
                available.join(", ")
            ),
        }
    } else {
        // Introduction is optional; losing it must not fail an otherwise
        // healthy session.
        Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: "部分已连接 peer 没有控制通道；介绍配对不可用，数据面不受影响".to_string(),
        }
    }
}

/// Surface replay drops: a legitimate control message silently rejected as a
/// replay was the rc.9 restart bug fixed by ticket 044.
fn control_replay_check(env: &DoctorEnv) -> Check {
    const LABEL: &str = "控制重放";
    match &env.daemon {
        DaemonProbe::Snapshot(snapshot) => Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: format!(
                "introduction.replays={}（已丢弃 {} 条重放控制消息）",
                snapshot.introduction.replays, snapshot.introduction.replays
            ),
        },
        _ => Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: "需运行中的引擎才能读取重放计数".to_string(),
        },
    }
}

fn datagram_check(env: &DoctorEnv) -> Check {
    const LABEL: &str = "DATAGRAM";
    let DaemonProbe::Snapshot(snapshot) = &env.daemon else {
        return Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: "需已连接 peer 才能验证 DATAGRAM".to_string(),
        };
    };

    let connected: Vec<&PeerStatus> = snapshot
        .peers
        .iter()
        .filter(|peer| peer.state == SessionState::Connected)
        .collect();
    if connected.is_empty() {
        return Check {
            label: LABEL,
            result: CheckResult::Info,
            detail: "需已连接 peer 才能验证 DATAGRAM".to_string(),
        };
    }

    let mut passed = Vec::new();
    let mut failed = Vec::new();
    for peer in connected {
        let mtu = peer.stats.effective_mtu;
        if mtu == 0 {
            failed.push(format!(
                "peer {}: DATAGRAM 不支持（有效 MTU 为 0）",
                peer.peer
            ));
        } else if mtu < MIN_MTU {
            failed.push(format!(
                "peer {}: 有效 MTU {mtu} 低于最小值 {MIN_MTU}",
                peer.peer
            ));
        } else {
            passed.push(format!("peer {}: 支持 DATAGRAM，有效 MTU {mtu}", peer.peer));
        }
    }

    if failed.is_empty() {
        Check {
            label: LABEL,
            result: CheckResult::Pass,
            detail: passed.join("；"),
        }
    } else {
        Check {
            label: LABEL,
            result: CheckResult::Fail(Severity::Session),
            detail: failed.join("；"),
        }
    }
}

/// Probe the daemon through the local control socket (SPEC §11).
fn probe_daemon() -> DaemonProbe {
    let Some(path) = default_socket_path() else {
        return DaemonProbe::Unavailable(
            "无法确定控制 socket 路径（XDG_RUNTIME_DIR、/run、TMPDIR 均不可用）".to_string(),
        );
    };
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return DaemonProbe::Unavailable(format!(
                "{} 不存在；先运行 p2p-net run",
                path.display()
            ));
        }
        Err(error) => {
            return DaemonProbe::Unavailable(format!("无法检查 {}: {error}", path.display()));
        }
        Ok(metadata) => {
            use std::os::unix::fs::FileTypeExt;
            if !metadata.file_type().is_socket() {
                return DaemonProbe::Failed {
                    exit_code: 3,
                    detail: format!("{} 存在但不是 Unix socket", path.display()),
                };
            }
        }
    }

    match client::send(Command::QueryStatus) {
        Err(ClientError::Unavailable(detail)) => DaemonProbe::Unavailable(detail),
        Err(ClientError::Protocol(detail)) => DaemonProbe::Failed {
            exit_code: 7,
            detail: format!("控制协议错误: {detail}"),
        },
        Ok(response) => {
            if let Some(error) = response.error {
                return DaemonProbe::Failed {
                    exit_code: u8::try_from(error.exit_code()).unwrap_or(1),
                    detail: format!("{}: {error}", error.category()),
                };
            }
            match response.status {
                Some(status) => DaemonProbe::Snapshot(status),
                None => DaemonProbe::Failed {
                    exit_code: 7,
                    detail: "引擎未返回状态快照".to_string(),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::PeerConfig;
    use net_core::domain::EngineState;
    use net_core::link::LinkStats;
    use std::fs;
    use std::path::Path;

    fn unique_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("p2p-net-doctor-{}-{label}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn network_config() -> NetworkConfig {
        NetworkConfig {
            name: "doctor-test".to_string(),
            virtual_ip: "10.77.0.1".parse().unwrap(),
            prefix_len: 24,
            mtu: 1160,
            tun_name: "p2pnet0".to_string(),
            peers: vec![PeerConfig {
                virtual_ip: "10.77.0.2".parse().unwrap(),
                label: None,
            }],
        }
    }

    fn env(dir: &Path, caps: &str, daemon: DaemonProbe) -> DoctorEnv {
        let tun = dir.join("tun");
        fs::write(&tun, b"").expect("write tun fixture");
        let proc_status = dir.join("status");
        fs::write(&proc_status, format!("Name:\ttest\nCapEff:\t{caps}\n"))
            .expect("write status fixture");
        let config_path = dir.join("config.toml");
        fs::write(&config_path, "# fixture\n").expect("write config fixture");
        DoctorEnv {
            tun_device: tun,
            proc_status,
            config_path: Some(config_path),
            config: Some(Ok(network_config())),
            interface_exists: Some(Ok(false)),
            daemon,
        }
    }

    fn snapshot(state: SessionState, effective_mtu: u16) -> StatusSnapshot {
        StatusSnapshot {
            engine: EngineState::Running,
            peers: vec![PeerStatus {
                peer: "10.77.0.2".parse().unwrap(),
                state,
                generation: Some(2),
                rtt_ms: Some(3.0),
                stats: LinkStats {
                    generation: 2,
                    effective_mtu,
                    ..LinkStats::default()
                },
                origin: net_core::domain::PairingOrigin::Manual,
                introduced_by: None,
                control_available: false,
                display_name: None,
                remote_left: None,
                last_failure: None,
                intent: None,
            }],
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: Vec::new(),
            reservation_error: None,
            drop_unknown_address: 0,
            drop_peer_offline: 0,
            drop_invalid: 0,
            introduction: net_core::actor::IntroductionStatus::default(),
        }
    }

    fn labels(report: &Report) -> Vec<(&'static str, CheckResult, String)> {
        report
            .checks
            .iter()
            .map(|check| (check.label, check.result, check.detail.clone()))
            .collect()
    }

    #[test]
    fn all_checks_pass_with_injected_fixtures() {
        let dir = unique_dir("all-pass");
        let env = env(
            &dir,
            "0000000000001000",
            DaemonProbe::Snapshot(snapshot(SessionState::Connected, 1160)),
        );
        let report = diagnose(&env);
        assert_eq!(report.exit_code, 0, "checks: {:?}", report.checks);
        assert!(report
            .checks
            .iter()
            .all(|check| !matches!(check.result, CheckResult::Fail(_))));
        assert!(labels(&report)
            .iter()
            .any(|(label, result, detail)| *label == "DATAGRAM"
                && *result == CheckResult::Pass
                && detail.contains("1160")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_counts_are_visible_in_the_report() {
        let dir = unique_dir("replay");
        let mut snapshot = snapshot(SessionState::Connected, 1160);
        snapshot.introduction.replays = 3;
        let env = env(&dir, "0000000000001000", DaemonProbe::Snapshot(snapshot));
        let report = diagnose(&env);
        let check = report
            .checks
            .iter()
            .find(|check| check.label == "控制重放")
            .expect("a control replay check is always present");
        assert_eq!(check.result, CheckResult::Info);
        assert!(check.detail.contains("replays=3"), "{}", check.detail);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_tun_and_capability_fail_with_exit_three() {
        let dir = unique_dir("tun-fail");
        let mut env = env(
            &dir,
            "0000000000000000",
            DaemonProbe::Unavailable("x".into()),
        );
        env.tun_device = dir.join("missing-tun");
        let report = diagnose(&env);
        assert_eq!(report.exit_code, 3);
        let checks = labels(&report);
        assert!(checks
            .iter()
            .any(|(label, result, _)| *label == "/dev/net/tun"
                && *result == CheckResult::Fail(Severity::TunRoute)));
        assert!(checks
            .iter()
            .any(|(label, result, _)| *label == "CAP_NET_ADMIN"
                && *result == CheckResult::Fail(Severity::TunRoute)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_configuration_fails_with_exit_two() {
        let dir = unique_dir("config-fail");
        let mut env = env(
            &dir,
            "0000000000001000",
            DaemonProbe::Snapshot(snapshot(SessionState::Idle, 0)),
        );
        env.config = Some(Err("invalid TOML".to_string()));
        env.interface_exists = None;
        let report = diagnose(&env);
        assert_eq!(report.exit_code, 2);
        assert!(labels(&report).iter().any(|(label, result, detail)| {
            *label == "配置校验"
                && *result == CheckResult::Fail(Severity::Config)
                && detail.contains("invalid TOML")
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn connected_peer_without_datagram_support_fails_with_exit_six() {
        let dir = unique_dir("datagram-fail");
        let env = env(
            &dir,
            "0000000000001000",
            DaemonProbe::Snapshot(snapshot(SessionState::Connected, 0)),
        );
        let report = diagnose(&env);
        assert_eq!(report.exit_code, 6);
        assert!(labels(&report).iter().any(|(label, result, detail)| {
            *label == "DATAGRAM"
                && *result == CheckResult::Fail(Severity::Session)
                && detail.contains("DATAGRAM 不支持")
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_connected_peer_marks_datagram_as_unverifiable() {
        let dir = unique_dir("datagram-skip");
        let env = env(
            &dir,
            "0000000000001000",
            DaemonProbe::Snapshot(snapshot(SessionState::Idle, 0)),
        );
        let report = diagnose(&env);
        assert_eq!(report.exit_code, 0);
        assert!(labels(&report).iter().any(|(label, result, detail)| {
            *label == "DATAGRAM"
                && *result == CheckResult::Info
                && detail.contains("需已连接 peer 才能验证 DATAGRAM")
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_interface_is_a_tun_route_failure() {
        let dir = unique_dir("interface-busy");
        let mut env = env(
            &dir,
            "0000000000001000",
            DaemonProbe::Snapshot(snapshot(SessionState::Idle, 0)),
        );
        env.interface_exists = Some(Ok(true));
        let report = diagnose(&env);
        assert_eq!(report.exit_code, 3);
        assert!(labels(&report).iter().any(|(label, result, detail)| {
            *label == "同名接口"
                && *result == CheckResult::Fail(Severity::TunRoute)
                && detail.contains("已存在")
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreachable_daemon_fails_with_exit_three() {
        let dir = unique_dir("daemon-down");
        let env = env(
            &dir,
            "0000000000001000",
            DaemonProbe::Unavailable("control.sock 不存在；先运行 p2p-net run".to_string()),
        );
        let report = diagnose(&env);
        assert_eq!(report.exit_code, 3);
        assert!(labels(&report).iter().any(|(label, result, detail)| {
            *label == "控制 socket"
                && *result == CheckResult::Fail(Severity::TunRoute)
                && detail.contains("先运行")
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cap_eff_fixture_is_read_by_the_core_helper() {
        let dir = unique_dir("cap-parse");
        let status = dir.join("status");
        fs::write(&status, "Name:\ttest\nCapEff:\t0000000000001000\n").unwrap();
        assert_eq!(read_cap_eff(&status).unwrap(), Some(0x1000));
        assert!(caps_have_net_admin(0x1000));
        fs::write(&status, "Name:\ttest\n").unwrap();
        assert_eq!(read_cap_eff(&status).unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unsupported_config_target_is_a_config_failure() {
        let dir = unique_dir("special-target");
        let fifo = dir.join("config.toml");
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("path");
        // SAFETY: `mkfifo` only reads the NUL-terminated path and mode.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let (path, config) = resolve_doctor_config(Some(&fifo));

        assert_eq!(path.as_deref(), Some(fifo.as_path()));
        let error = config
            .expect("config result present")
            .expect_err("unsupported target");
        assert!(error.contains("类型不支持"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }
}
