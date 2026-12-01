//! Client side of the local control socket (`pair` and `status`, SPEC §11).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use net_core::actor::{PeerStatus, StatusSnapshot};
use net_core::config::VirtualIp;
use net_core::control::{
    default_socket_path, ControlRequest, ControlResponse, MAX_CONTROL_LINE_BYTES,
};
use net_core::domain::{Command, EngineState, Event, PairAction, PairingPrompt, SessionState};
use net_core::error::NetError;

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
                            eprintln!("status: failed to serialize status snapshot: {error}");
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
            eprintln!("disconnect: exactly one of <PEER_IP> or --all is required");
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
        eprintln!("status: engine returned no status snapshot");
        ExitCode::from(7)
    })
}

/// Format `peers` output. Only `Connected` is a live session; every other
/// state is explicitly rendered as “未连接/未信任” so the listing never implies
/// that a configured or idle peer is trusted (SPEC §9.2).
pub(crate) fn peers_report(snapshot: &StatusSnapshot) -> String {
    let mut output = format!("engine: {}\n", engine_name(snapshot.engine));
    if snapshot.peers.is_empty() {
        output.push_str("没有配置 peer\n");
        return output;
    }
    output.push_str(&format!("已配置 peer: {}\n", snapshot.peers.len()));
    for peer in &snapshot.peers {
        output.push_str(&peer_line(peer));
        output.push('\n');
    }
    output
}

fn peer_line(peer: &PeerStatus) -> String {
    if peer.state != SessionState::Connected {
        return format!(
            "peer {}: 未连接/未信任（{}）",
            peer.peer,
            session_name(peer.state)
        );
    }

    let mut line = format!("peer {}: 已连接", peer.peer);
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

pub(crate) fn send(command: Command) -> Result<ControlResponse, ClientError> {
    let path = default_socket_path()
        .ok_or_else(|| ClientError::Unavailable("XDG_RUNTIME_DIR is not set".to_string()))?;
    let stream = UnixStream::connect(&path).map_err(|error| {
        ClientError::Unavailable(format!("cannot connect to {}: {error}", path.display()))
    })?;

    let request = ControlRequest::new(command);
    let mut line = serde_json::to_vec(&request)
        .map_err(|error| ClientError::Protocol(format!("failed to encode request: {error}")))?;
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
            "engine closed the control socket without replying".to_string(),
        ));
    }
    if response_line.len() > MAX_CONTROL_LINE_BYTES {
        return Err(ClientError::Protocol(
            "engine reply exceeded the control line limit".to_string(),
        ));
    }
    serde_json::from_str(response_line.trim_end())
        .map_err(|error| ClientError::Protocol(format!("invalid control reply: {error}")))
}

fn report_client_error(error: ClientError) -> ExitCode {
    match error {
        ClientError::Unavailable(detail) => {
            eprintln!("{RUN_FIRST} ({detail})");
            ExitCode::from(3)
        }
        ClientError::Protocol(detail) => {
            eprintln!("control protocol error: {detail}");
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
                println!("peer {peer}: {}", session_name(*state));
            }
            Event::Error(error) => eprintln!("error: {error}"),
            _ => {}
        }
    }
    ExitCode::SUCCESS
}

/// Print each pairing prompt exactly once (SPEC §9.1, §11).
fn print_prompt(prompt: &PairingPrompt) {
    match prompt {
        PairingPrompt::Invite { text, .. } => println!("INVITE:\n{text}"),
        PairingPrompt::Reply { text, .. } => println!("REPLY:\n{text}"),
        PairingPrompt::ComparisonCode { code, .. } => println!("COMPARISON CODE: {code}"),
    }
}

fn print_status(snapshot: &StatusSnapshot) {
    println!("engine: {}", engine_name(snapshot.engine));
    println!(
        "unknown-destination drops: {}",
        snapshot.drop_unknown_destination
    );
    for peer in &snapshot.peers {
        let mut line = format!("peer {}: {}", peer.peer, session_name(peer.state));
        if let Some(generation) = peer.generation {
            line.push_str(&format!(" generation={generation}"));
        }
        if let Some(rtt_ms) = peer.rtt_ms {
            line.push_str(&format!(" rtt={rtt_ms:.2}ms"));
        }
        if peer.stats.effective_mtu != 0 {
            line.push_str(&format!(" mtu={}", peer.stats.effective_mtu));
        }
        println!("{line}");
        println!(
            "  sent={} packets/{} B received={} packets/{} B",
            peer.stats.sent_packets,
            peer.stats.sent_bytes,
            peer.stats.received_packets,
            peer.stats.received_bytes
        );
        println!(
            "  drops: queue_full={} too_large={} reconnecting={}",
            peer.stats.drop_queue_full, peer.stats.drop_too_large, peer.stats.drop_reconnecting
        );
    }
}

fn exit_code(error: &NetError) -> ExitCode {
    ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(1))
}

fn session_name(state: SessionState) -> &'static str {
    match state {
        SessionState::Idle => "idle",
        SessionState::Pairing => "pairing",
        SessionState::Connecting => "connecting",
        SessionState::Connected => "connected",
        SessionState::Reconnecting => "reconnecting",
        SessionState::Failed => "failed",
        SessionState::Closed => "closed",
    }
}

fn engine_name(state: EngineState) -> &'static str {
    match state {
        EngineState::Starting => "starting",
        EngineState::Running => "running",
        EngineState::Stopping => "stopping",
        EngineState::Stopped => "stopped",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                },
                PeerStatus {
                    peer: vip("10.77.0.3"),
                    state: SessionState::Idle,
                    generation: None,
                    rtt_ms: None,
                    stats: LinkStats::default(),
                },
            ],
            drop_unknown_destination: 7,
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
                            "drop_reconnecting": 0,
                            "effective_mtu": 1160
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
                            "drop_reconnecting": 0,
                            "effective_mtu": 0
                        }
                    }
                ],
                "drop_unknown_destination": 7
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
        assert!(unconnected.contains("未连接/未信任（idle）"), "{report}");
        assert!(!unconnected.contains("已连接"), "{report}");
    }

    #[test]
    fn empty_peer_list_is_reported_explicitly() {
        let report = peers_report(&StatusSnapshot {
            engine: EngineState::Running,
            peers: Vec::new(),
            drop_unknown_destination: 0,
        });
        assert!(report.contains("没有配置 peer"), "{report}");
    }
}
