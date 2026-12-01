//! Client side of the local control socket (`pair` and `status`, SPEC §11).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use net_core::actor::StatusSnapshot;
use net_core::config::VirtualIp;
use net_core::control::{
    default_socket_path, ControlRequest, ControlResponse, MAX_CONTROL_LINE_BYTES,
};
use net_core::domain::{Command, EngineState, Event, PairAction, PairingPrompt, SessionState};
use net_core::error::NetError;

/// Message used whenever the control socket cannot be reached (SPEC §11).
const RUN_FIRST: &str = "先运行 p2p-net run";

enum ClientError {
    Unavailable(String),
    Protocol(String),
}

/// Send one pairing step to the running engine.
pub fn pair(peer: VirtualIp, action: PairAction) -> ExitCode {
    match send(Command::Pair { peer, action }) {
        Ok(response) => report_pair(&response),
        Err(error) => report_client_error(error),
    }
}

/// Query and print the running engine's status.
pub fn status() -> ExitCode {
    match send(Command::QueryStatus) {
        Ok(response) => {
            if let Some(error) = &response.error {
                eprintln!("{}: {error}", error.category());
                return exit_code(error);
            }
            match &response.status {
                Some(snapshot) => {
                    print_status(snapshot);
                    ExitCode::SUCCESS
                }
                None => {
                    eprintln!("status: engine returned no status snapshot");
                    ExitCode::from(7)
                }
            }
        }
        Err(error) => report_client_error(error),
    }
}

fn send(command: Command) -> Result<ControlResponse, ClientError> {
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
