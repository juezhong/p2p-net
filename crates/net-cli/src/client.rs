//! Client side of the local control socket (`pair` and `status`, SPEC §11).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use net_core::actor::{PeerStatus, StatusSnapshot};
use net_core::config::VirtualIp;
use net_core::control::{
    default_socket_path, ControlRequest, ControlResponse, MAX_CONTROL_LINE_BYTES,
};
use net_core::domain::{Command, Event, PairAction, PairingPrompt, SessionState};
use net_core::error::NetError;

use crate::labels::{engine_state_zh, session_state_zh};

/// Message used whenever the control socket cannot be reached (SPEC §11).
const RUN_FIRST: &str = "先运行 p2p-net run";

/// Client-side control-socket failure, shared with `doctor`.
pub(crate) enum ClientError {
    /// The socket is missing or cannot be reached (SPEC §11).
    Unavailable(String),
    /// The daemon replied with something that is not a control response.
    Protocol(String),
}

/// Send one pairing step to the running engine.
pub fn pair(peer: VirtualIp, action: PairAction) -> ExitCode {
    match send(Command::Pair { peer, action }) {
        Ok(response) => report_pair(&response),
        Err(error) => report_client_error(error),
    }
}

/// List the configured peers and their current session state (SPEC §9.2).
pub fn peers() -> ExitCode {
    match send(Command::QueryStatus) {
        Ok(response) => match snapshot_or_error(&response) {
            Ok(snapshot) => {
                print!("{}", peers_report(snapshot));
                ExitCode::SUCCESS
            }
            Err(code) => code,
        },
        Err(error) => report_client_error(error),
    }
}

/// Query and print the running engine's status.
pub fn status(json: bool) -> ExitCode {
    match send(Command::QueryStatus) {
        Ok(response) => match snapshot_or_error(&response) {
            Ok(snapshot) => {
                if json {
                    match serde_json::to_string_pretty(snapshot) {
                        Ok(text) => println!("{text}"),
                        Err(error) => {
                            eprintln!("status: 无法序列化状态快照: {error}");
                            return ExitCode::from(7);
                        }
                    }
                } else {
                    print_status(snapshot);
                }
                ExitCode::SUCCESS
            }
            Err(code) => code,
        },
        Err(error) => report_client_error(error),
    }
}

/// Close one peer session, or every session with `--all`, leaving the TUN and
/// the `run` process alive (SPEC §9.3, §9.5).
pub fn disconnect(peer: Option<VirtualIp>, all: bool) -> ExitCode {
    let command = match (all, peer) {
        (true, _) => Command::DisconnectAll,
        (false, Some(peer)) => Command::Disconnect { peer },
        (false, None) => {
            eprintln!("disconnect: 必须且只能指定 <PEER_IP> 或 --all 之一");
            return ExitCode::from(2);
        }
    };
    match send(command) {
        Ok(response) => {
            if let Some(error) = &response.error {
                eprintln!("{}: {error}", error.category());
                return exit_code(error);
            }
            if all {
                println!("已断开全部 peer（TUN 与 p2p-net run 保持运行）");
            } else {
                for event in &response.events {
                    if let Event::PeerState { peer, state } = event {
                        if *state == SessionState::Closed {
                            println!("peer {peer}: 已断开");
                        }
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => report_client_error(error),
    }
}

/// Extract a status snapshot or print the daemon's error.
fn snapshot_or_error(response: &ControlResponse) -> Result<&StatusSnapshot, ExitCode> {
    if let Some(error) = &response.error {
        eprintln!("{}: {error}", error.category());
        return Err(exit_code(error));
    }
    response.status.as_ref().ok_or_else(|| {
        eprintln!("status: 引擎未返回状态快照");
        ExitCode::from(7)
    })
}

/// Format `peers` output. Only `Connected` is a live session; every other
/// state is explicitly rendered as “未连接/未信任” so the listing never implies
/// that a configured or idle peer is trusted (SPEC §9.2). Temporary invitation
/// addresses are listed separately and marked as not persisted (ticket 027).
pub(crate) fn peers_report(snapshot: &StatusSnapshot) -> String {
    let mut output = format!("引擎: {}\n", engine_state_zh(snapshot.engine));
    if snapshot.peers.is_empty() {
        output.push_str("没有已持久化 peer\n");
    } else {
        output.push_str(&format!("已持久化 peer: {}\n", snapshot.peers.len()));
        for peer in &snapshot.peers {
            output.push_str(&peer_line(peer));
            output.push('\n');
        }
    }
    if !snapshot.unpersisted_peers.is_empty() {
        output.push_str(&format!(
            "已连接但未持久化: {}\n",
            snapshot.unpersisted_peers.len()
        ));
        for peer in &snapshot.unpersisted_peers {
            output.push_str(&format!(
                "peer {peer}: 已连接（地址簿未保存，后续成功写盘后会持久化）\n"
            ));
        }
    }
    if !snapshot.reservations.is_empty() {
        output.push_str(&format!(
            "待确认邀请占用地址: {}\n",
            snapshot.reservations.len()
        ));
        for reservation in &snapshot.reservations {
            output.push_str(&format!(
                "地址 {}: {}（未持久化）\n",
                reservation.peer,
                session_state_zh(reservation.state)
            ));
        }
    }
    output
}

/// Shared ` generation=… rtt=… mtu=…` suffix for peer lines.
fn peer_details(peer: &PeerStatus) -> String {
    let mut line = String::new();
    if let Some(generation) = peer.generation {
        line.push_str(&format!(" generation={generation}"));
    }
    if let Some(rtt_ms) = peer.rtt_ms {
        line.push_str(&format!(" rtt={rtt_ms:.2}ms"));
    }
    if peer.stats.effective_mtu != 0 {
        line.push_str(&format!(" mtu={}", peer.stats.effective_mtu));
    }
    line
}

fn peer_line(peer: &PeerStatus) -> String {
    if peer.state != SessionState::Connected {
        return format!(
            "peer {}: 未连接/未信任（{}）",
            peer.peer,
            session_state_zh(peer.state)
        );
    }
    format!(
        "peer {}: 已连接{}（{}）",
        peer.peer,
        peer_details(peer),
        origin_zh(peer)
    )
}

/// Human label distinguishing a manual pairing from an introduced one.
fn origin_zh(peer: &PeerStatus) -> String {
    match (peer.origin, peer.introduced_by) {
        (net_core::domain::PairingOrigin::Introduced, Some(introducer)) => {
            format!("介绍人 {introducer}，信任介绍人")
        }
        (net_core::domain::PairingOrigin::Introduced, None) => "介绍配对，信任介绍人".to_string(),
        (net_core::domain::PairingOrigin::Manual, _) => "手工配对".to_string(),
    }
}

pub(crate) fn send(command: Command) -> Result<ControlResponse, ClientError> {
    let path = default_socket_path()
        .ok_or_else(|| ClientError::Unavailable("无法确定控制 socket 路径".to_string()))?;
    let stream = UnixStream::connect(&path).map_err(|error| {
        ClientError::Unavailable(format!("无法连接 {}: {error}", path.display()))
    })?;

    let request = ControlRequest::new(command);
    let mut line = serde_json::to_vec(&request)
        .map_err(|error| ClientError::Protocol(format!("无法编码请求: {error}")))?;
    line.push(b'\n');
    let mut writer = stream
        .try_clone()
        .map_err(|error| ClientError::Unavailable(error.to_string()))?;
    writer
        .write_all(&line)
        .map_err(|error| ClientError::Unavailable(error.to_string()))?;
    writer
        .flush()
        .map_err(|error| ClientError::Unavailable(error.to_string()))?;

    let mut reader = BufReader::new(stream);
    let mut response_line = String::new();
    reader
        .read_line(&mut response_line)
        .map_err(|error| ClientError::Unavailable(error.to_string()))?;
    if response_line.is_empty() {
        return Err(ClientError::Protocol(
            "引擎未回复即关闭了控制 socket".to_string(),
        ));
    }
    if response_line.len() > MAX_CONTROL_LINE_BYTES {
        return Err(ClientError::Protocol(
            "引擎回复超过控制行长度上限".to_string(),
        ));
    }
    serde_json::from_str(response_line.trim_end())
        .map_err(|error| ClientError::Protocol(format!("无效的控制回复: {error}")))
}

fn report_client_error(error: ClientError) -> ExitCode {
    match error {
        ClientError::Unavailable(detail) => {
            eprintln!("{RUN_FIRST} ({detail})");
            ExitCode::from(3)
        }
        ClientError::Protocol(detail) => {
            eprintln!("控制协议错误: {detail}");
            ExitCode::from(7)
        }
    }
}

fn report_pair(response: &ControlResponse) -> ExitCode {
    if let Some(error) = &response.error {
        eprintln!("{}: {error}", error.category());
        return exit_code(error);
    }
    for event in &response.events {
        match event {
            Event::PairingPrompt(prompt) => print_prompt(prompt),
            Event::PeerState { peer, state } => {
                println!("peer {peer}: {}", session_state_zh(*state));
            }
            Event::Error(error) => eprintln!("错误: {error}"),
            _ => {}
        }
    }
    ExitCode::SUCCESS
}

/// Print each pairing prompt exactly once (SPEC §9.1, §11).
fn print_prompt(prompt: &PairingPrompt) {
    match prompt {
        PairingPrompt::Invite { text, .. } => println!("邀请码 (INVITE):\n{text}"),
        PairingPrompt::Reply { text, .. } => println!("回复码 (REPLY):\n{text}"),
        PairingPrompt::ComparisonCode { code, .. } => println!("比较码: {code}"),
    }
}

pub(crate) fn print_status(snapshot: &StatusSnapshot) {
    println!("引擎: {}", engine_state_zh(snapshot.engine));
    println!(
        "未知目的丢包: {}，非法包丢包: {}",
        snapshot.drop_unknown_destination, snapshot.drop_invalid
    );
    for peer in &snapshot.peers {
        println!(
            "peer {}: {}{}（{}）",
            peer.peer,
            session_state_zh(peer.state),
            peer_details(peer),
            origin_zh(peer)
        );
        println!(
            "  发送 {} 包/{} 字节，接收 {} 包/{} 字节",
            peer.stats.sent_packets,
            peer.stats.sent_bytes,
            peer.stats.received_packets,
            peer.stats.received_bytes
        );
        println!(
            "  丢包: 队列满={} 过大={} 非法={} 重连中={}",
            peer.stats.drop_queue_full,
            peer.stats.drop_too_large,
            peer.stats.drop_invalid,
            peer.stats.drop_reconnecting
        );
    }
    if !snapshot.unpersisted_peers.is_empty() {
        println!("已连接但未持久化: {}", snapshot.unpersisted_peers.len());
        for peer in &snapshot.unpersisted_peers {
            println!("peer {peer}: 已连接（地址簿未保存，后续成功写盘后会持久化）");
        }
    }
    if !snapshot.reservations.is_empty() {
        println!("待确认邀请占用地址: {}", snapshot.reservations.len());
        for reservation in &snapshot.reservations {
            println!(
                "地址 {}: {}（未持久化）",
                reservation.peer,
                session_state_zh(reservation.state)
            );
        }
    }
}

fn exit_code(error: &NetError) -> ExitCode {
    ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::domain::EngineState;
    use net_core::link::LinkStats;
    use serde_json::json;

    fn vip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid test virtual ip")
    }

    fn snapshot() -> StatusSnapshot {
        StatusSnapshot {
            engine: EngineState::Running,
            peers: vec![
                PeerStatus {
                    peer: vip("10.77.0.2"),
                    state: SessionState::Connected,
                    generation: Some(3),
                    rtt_ms: Some(12.5),
                    stats: LinkStats {
                        generation: 3,
                        effective_mtu: 1160,
                        ..LinkStats::default()
                    },
                    origin: net_core::domain::PairingOrigin::Manual,
                    introduced_by: None,
                    control_available: false,
                },
                PeerStatus {
                    peer: vip("10.77.0.3"),
                    state: SessionState::Idle,
                    generation: None,
                    rtt_ms: None,
                    stats: LinkStats::default(),
                    origin: net_core::domain::PairingOrigin::Manual,
                    introduced_by: None,
                    control_available: false,
                },
            ],
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: Vec::new(),
            drop_unknown_destination: 7,
            drop_invalid: 9,
            introduction: net_core::actor::IntroductionStatus::default(),
        }
    }

    #[test]
    fn status_snapshot_json_fields_are_stable() {
        assert_eq!(
            serde_json::to_value(snapshot()).unwrap(),
            json!({
                "engine": "running",
                "peers": [
                    {
                        "peer": "10.77.0.2",
                        "state": "connected",
                        "generation": 3,
                        "rtt_ms": 12.5,
                        "stats": {
                            "generation": 3,
                            "sent_packets": 0,
                            "sent_bytes": 0,
                            "received_packets": 0,
                            "received_bytes": 0,
                            "drop_queue_full": 0,
                            "drop_too_large": 0,
                            "drop_unknown_destination": 0,
                            "drop_invalid": 0,
                            "drop_reconnecting": 0,
                            "effective_mtu": 1160,
                            "rtt_ms": null
                        }
                    },
                    {
                        "peer": "10.77.0.3",
                        "state": "idle",
                        "generation": null,
                        "rtt_ms": null,
                        "stats": {
                            "generation": 0,
                            "sent_packets": 0,
                            "sent_bytes": 0,
                            "received_packets": 0,
                            "received_bytes": 0,
                            "drop_queue_full": 0,
                            "drop_too_large": 0,
                            "drop_unknown_destination": 0,
                            "drop_invalid": 0,
                            "drop_reconnecting": 0,
                            "effective_mtu": 0,
                            "rtt_ms": null
                        }
                    }
                ],
                "drop_unknown_destination": 7,
                "drop_invalid": 9
            })
        );
    }

    #[test]
    fn peers_report_marks_every_non_connected_peer_as_untrusted() {
        let report = peers_report(&snapshot());
        assert!(report.contains("peer 10.77.0.2: 已连接"), "{report}");
        assert!(report.contains("generation=3"), "{report}");
        assert!(report.contains("未连接/未信任"), "{report}");
        let unconnected = report
            .lines()
            .find(|line| line.contains("10.77.0.3"))
            .expect("idle peer is listed");
        assert!(unconnected.contains("未连接/未信任（空闲）"), "{report}");
        assert!(!unconnected.contains("已连接"), "{report}");
    }

    #[test]
    fn introduced_peers_are_labelled_with_the_introducer() {
        let mut snapshot = snapshot();
        snapshot.peers[0].origin = net_core::domain::PairingOrigin::Introduced;
        snapshot.peers[0].introduced_by = Some(vip("10.77.0.1"));

        let report = peers_report(&snapshot);
        assert!(report.contains("介绍人 10.77.0.1"), "{report}");
        assert!(report.contains("信任介绍人"), "{report}");
        assert!(report.contains("已连接"), "{report}");
    }

    #[test]
    fn old_status_json_without_introduction_fields_still_deserializes() {
        let value = json!({
            "engine": "running",
            "peers": [{
                "peer": "10.77.0.2",
                "state": "connected",
                "generation": null,
                "rtt_ms": null,
                "stats": {
                    "generation": 0,
                    "sent_packets": 0,
                    "sent_bytes": 0,
                    "received_packets": 0,
                    "received_bytes": 0,
                    "drop_queue_full": 0,
                    "drop_too_large": 0,
                    "drop_unknown_destination": 0,
                    "drop_invalid": 0,
                    "drop_reconnecting": 0,
                    "effective_mtu": 0,
                    "rtt_ms": null
                }
            }],
            "drop_unknown_destination": 0,
            "drop_invalid": 0
        });
        let snapshot: StatusSnapshot = serde_json::from_value(value).expect("old JSON decodes");
        assert_eq!(
            snapshot.peers[0].origin,
            net_core::domain::PairingOrigin::Manual
        );
        assert_eq!(snapshot.peers[0].introduced_by, None);
        assert!(!snapshot.peers[0].control_available);
        assert_eq!(
            snapshot.introduction,
            net_core::actor::IntroductionStatus::default()
        );
    }

    #[test]
    fn peers_report_lists_a_connected_but_unpersisted_peer() {
        let mut snapshot = snapshot();
        snapshot.unpersisted_peers = vec![vip("10.77.0.4")];

        let report = peers_report(&snapshot);

        assert!(report.contains("已连接但未持久化: 1"), "{report}");
        assert!(
            report.contains("peer 10.77.0.4: 已连接（地址簿未保存"),
            "{report}"
        );
    }

    #[test]
    fn empty_peer_list_is_reported_explicitly() {
        let report = peers_report(&StatusSnapshot {
            engine: EngineState::Running,
            peers: Vec::new(),
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: Vec::new(),
            drop_unknown_destination: 0,
            drop_invalid: 0,
            introduction: net_core::actor::IntroductionStatus::default(),
        });
        assert!(report.contains("没有已持久化 peer"), "{report}");
    }

    #[test]
    fn pending_invite_reservations_are_not_reported_as_peers() {
        let report = peers_report(&StatusSnapshot {
            engine: EngineState::Running,
            peers: Vec::new(),
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: vec![net_core::actor::ReservationStatus {
                peer: vip("10.77.0.2"),
                state: SessionState::Pairing,
            }],
            drop_unknown_destination: 0,
            drop_invalid: 0,
            introduction: net_core::actor::IntroductionStatus::default(),
        });
        assert!(report.contains("没有已持久化 peer"), "{report}");
        assert!(report.contains("待确认邀请占用地址: 1"), "{report}");
        assert!(
            report.contains("地址 10.77.0.2: 配对中（未持久化）"),
            "{report}"
        );
        assert!(!report.contains("peer 10.77.0.2"), "{report}");
    }
}
