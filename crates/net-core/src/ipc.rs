//! GUI <-> engine pipe frames (SPEC §18.3.2).
//!
//! This module is shared by the privileged `net-engine` server and the Tauri
//! GUI client so the two ends cannot drift. The wire format is UTF-8 JSON
//! Lines: one JSON object per `\n`-terminated line, capped at 64 KiB. It is
//! independent of the peer wire protocol.
//!
//! Business requests reuse the shape of the Unix control socket request
//! (`{"command": ...}`), but responses deliberately do **not** carry events:
//! events have their own frame and `seq` (decimal string).
//!
//! All types are platform-neutral, so framing and handshake logic is tested on
//! Linux with `tokio::io::duplex`.

use std::fmt;
use std::io;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::domain::{Command, Event, InviteCandidate};
use crate::embedded::{EngineSnapshot, Seq};
use crate::error::UiError;

/// Exact pipe protocol version. Any wire change bumps this (SPEC §18.3.2).
pub const PIPE_PROTOCOL_VERSION: u32 = 1;

/// Prefix of the engine's named pipe (`\\.\pipe\p2p-net-<32 hex>`).
pub const PIPE_NAME_PREFIX: &str = r"\\.\pipe\p2p-net-";

/// Length in hex characters of the 128-bit pipe suffix and nonce.
pub const HEX_128_LEN: usize = 32;

/// Maximum accepted line length in bytes, excluding the terminating `\n`.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// A frame sent by the engine to the GUI.
#[allow(clippy::large_enum_variant)] // wire frames are serialized, not queued
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    /// Handshake response with the engine's process instance id.
    HelloAck {
        /// Negotiated protocol version.
        protocol_version: u32,
        /// Engine package version.
        engine_version: String,
        /// 32-hex identifier of this engine process.
        instance_id: String,
    },
    /// One command result. Never contains events.
    Response {
        /// `true` when the command succeeded.
        ok: bool,
        /// Stable UI error, if the command failed.
        error: Option<UiError>,
        /// Status snapshot, only for `QueryStatus`.
        snapshot: Option<EngineSnapshot>,
        /// Invite candidates, only for `QueryInviteCandidates`.
        invite_candidates: Option<Vec<InviteCandidate>>,
        /// Sequence of the last event produced by the command.
        event_seq: Option<Seq>,
    },
    /// One sequenced event.
    Event {
        /// Monotonic sequence number encoded as a decimal string.
        seq: Seq,
        /// Event payload.
        event: Event,
    },
    /// Fatal engine-side error; the process exits after sending it.
    Fatal {
        /// Stable UI error.
        error: UiError,
    },
}

/// A frame sent by the GUI to the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientFrame {
    /// Handshake.
    Hello(Hello),
    /// One business command.
    Request(CommandRequest),
    /// Ask the engine to stop.
    Stop,
    /// The client closed its end of the pipe.
    Eof,
}

/// Handshake request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// 128-bit nonce echoed from the launch arguments.
    pub nonce: String,
    /// GUI process id.
    pub gui_pid: u32,
    /// Protocol version the GUI speaks.
    pub protocol_version: u32,
}

impl Hello {
    /// Build the handshake for the current protocol version.
    pub fn new(nonce: impl Into<String>, gui_pid: u32) -> Self {
        Self {
            nonce: nonce.into(),
            gui_pid,
            protocol_version: PIPE_PROTOCOL_VERSION,
        }
    }
}

/// Business request; same JSON shape as the Unix control request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRequest {
    /// Command to execute.
    pub command: Command,
}

/// Framing/decoding failure.
#[derive(Debug)]
pub enum FrameError {
    /// Underlying pipe I/O failed.
    Io(io::Error),
    /// The line exceeded [`MAX_LINE_BYTES`].
    LineTooLong,
    /// The peer closed the pipe in the middle of a line.
    UnexpectedEof,
    /// The line was not valid JSON or had the wrong shape.
    Json(serde_json::Error),
    /// A frame `type` this build does not understand.
    UnknownType(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "pipe I/O error: {error}"),
            Self::LineTooLong => f.write_str("frame exceeds the 64 KiB line limit"),
            Self::UnexpectedEof => f.write_str("pipe closed in the middle of a frame"),
            Self::Json(error) => write!(f, "invalid frame JSON: {error}"),
            Self::UnknownType(kind) => write!(f, "unsupported frame type {kind:?}"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl FrameError {
    /// Stable UI error used by the client when a frame cannot be processed.
    pub fn ui_error(&self) -> UiError {
        let detail = Some(self.to_string());
        match self {
            Self::LineTooLong => {
                UiError::new("ipc.line_too_long", "ipc", "管道帧超过 64 KiB 上限", detail)
            }
            Self::Io(_) | Self::UnexpectedEof => {
                UiError::new("ipc.pipe", "ipc", "管道连接已断开", detail)
            }
            Self::Json(_) | Self::UnknownType(_) => UiError::new(
                "ipc.protocol_mismatch",
                "ipc",
                "管道协议不匹配或帧格式无效",
                detail,
            ),
        }
    }
}

/// Read one newline-terminated line, bounded by [`MAX_LINE_BYTES`].
///
/// The returned bytes exclude `\n` and an optional `\r`. `Ok(None)` means a
/// clean EOF at a line boundary. A partial line at EOF is an error.
pub async fn read_frame_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Vec<u8>>, FrameError> {
    let mut line = Vec::new();
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(FrameError::UnexpectedEof)
            };
        }
        if let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&buffer[..position]);
            reader.consume(position + 1);
            if line.len() > MAX_LINE_BYTES {
                return Err(FrameError::LineTooLong);
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
        line.extend_from_slice(buffer);
        let consumed = buffer.len();
        reader.consume(consumed);
        if line.len() > MAX_LINE_BYTES {
            return Err(FrameError::LineTooLong);
        }
    }
}

/// Write one JSON line.
pub async fn write_frame<W, T>(writer: &mut W, frame: &T) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let mut encoded = serde_json::to_vec(frame).map_err(io::Error::other)?;
    encoded.push(b'\n');
    writer.write_all(&encoded).await
}

/// Write the `hello` handshake frame.
pub async fn write_hello<W: AsyncWrite + Unpin>(writer: &mut W, hello: &Hello) -> io::Result<()> {
    write_frame(
        writer,
        &TaggedHelloRef {
            r#type: "hello",
            nonce: &hello.nonce,
            gui_pid: hello.gui_pid,
            protocol_version: hello.protocol_version,
        },
    )
    .await
}

/// Write one business request.
pub async fn write_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    command: Command,
) -> io::Result<()> {
    write_frame(writer, &CommandRequest { command }).await
}

/// Write the `stop` frame.
pub async fn write_stop<W: AsyncWrite + Unpin>(writer: &mut W) -> io::Result<()> {
    write_frame(writer, &StopRef { r#type: "stop" }).await
}

#[derive(Serialize)]
struct TaggedHelloRef<'a> {
    r#type: &'static str,
    nonce: &'a str,
    gui_pid: u32,
    protocol_version: u32,
}

#[derive(Serialize)]
struct StopRef {
    r#type: &'static str,
}

/// Decode one engine line into a [`ServerFrame`].
pub fn parse_server_line(line: &[u8]) -> Result<ServerFrame, FrameError> {
    let value: Value = serde_json::from_slice(line).map_err(FrameError::Json)?;
    serde_json::from_value(value).map_err(FrameError::Json)
}

/// Decode one client line into a [`ClientFrame`].
pub fn parse_client_line(line: &[u8]) -> Result<ClientFrame, FrameError> {
    let value: Value = serde_json::from_slice(line).map_err(FrameError::Json)?;
    match value.get("type").and_then(Value::as_str) {
        Some("hello") => {
            let hello = serde_json::from_value(value).map_err(FrameError::Json)?;
            Ok(ClientFrame::Hello(hello))
        }
        Some("stop") => Ok(ClientFrame::Stop),
        Some(other) => Err(FrameError::UnknownType(other.to_string())),
        None => {
            let request = serde_json::from_value(value).map_err(FrameError::Json)?;
            Ok(ClientFrame::Request(request))
        }
    }
}

// ---------------------------------------------------------------------------
// Client-side encoding and decoding (GUI and the test-only headless harness)
// ---------------------------------------------------------------------------

/// The GUI's `stop` frame (SPEC §18.3.2).
pub const STOP_FRAME: &str = "{\"type\":\"stop\"}\n";

/// Encode the client `hello` frame as one JSON line (without `\n`).
pub fn encode_hello(nonce: &str, gui_pid: u32, protocol_version: u32) -> String {
    #[derive(Serialize)]
    struct HelloOut<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        nonce: &'a str,
        gui_pid: u32,
        protocol_version: u32,
    }
    serde_json::to_string(&HelloOut {
        kind: "hello",
        nonce,
        gui_pid,
        protocol_version,
    })
    .expect("hello frame is always serializable")
}

/// Encode one business command as a `{"command": …}` request line (no `\n`).
pub fn encode_command(command: &Command) -> Result<String, FrameError> {
    #[derive(Serialize)]
    struct RequestOut<'a> {
        command: &'a Command,
    }
    serde_json::to_string(&RequestOut { command }).map_err(FrameError::Json)
}

/// Owned view of a decoded `UiError`, used by the client-side decoder.
///
/// This mirrors the `UiError` wire shape for callers that only display it; the
/// protocol crate's own type is deserializable too, so the view stays small.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UiErrorView {
    /// Stable machine-readable code.
    pub code: String,
    /// Coarse category.
    pub category: String,
    /// Display text.
    pub message_zh: String,
    /// Optional folded detail (already redacted).
    #[serde(default)]
    pub detail: Option<String>,
}

impl fmt::Display for UiErrorView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message_zh)?;
        if let Some(detail) = &self.detail {
            write!(f, "（{detail}）")?;
        }
        Ok(())
    }
}

/// A parsed engine → client frame.
///
/// This is the client-side counterpart of [`ServerFrame`]; the GUI and the
/// headless harness decode through the same `type` discriminant and payloads.
#[allow(clippy::large_enum_variant)] // decoded wire frames are short-lived
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Handshake response.
    HelloAck {
        /// Negotiated protocol version.
        protocol_version: u32,
        /// Engine package version.
        engine_version: String,
        /// 32-hex engine instance id.
        instance_id: String,
    },
    /// One command result (never contains events).
    Response {
        /// `true` when the command succeeded.
        ok: bool,
        /// Stable UI error, if the command failed.
        #[serde(default)]
        error: Option<UiErrorView>,
        /// Status snapshot, only for `QueryStatus`.
        #[serde(default)]
        snapshot: Option<EngineSnapshot>,
        /// Invite candidates, only for `QueryInviteCandidates`.
        #[serde(default)]
        invite_candidates: Option<Vec<InviteCandidate>>,
        /// Sequence of the last event produced by the command.
        #[serde(default)]
        event_seq: Option<Seq>,
    },
    /// One sequenced event.
    Event {
        /// Decimal-string sequence number.
        seq: Seq,
        /// Event payload.
        event: Event,
    },
    /// Fatal engine-side error.
    Fatal {
        /// Stable UI error.
        error: UiErrorView,
    },
}

/// Decode one engine line into a [`ServerMessage`].
pub fn parse_server_message(line: &[u8]) -> Result<ServerMessage, FrameError> {
    serde_json::from_slice(line).map_err(FrameError::Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::EngineState;
    use tokio::io::BufReader;

    async fn read_after(chunks: &[&[u8]]) -> Result<Option<Vec<u8>>, FrameError> {
        let (mut writer, reader) = tokio::io::duplex(MAX_LINE_BYTES + 16);
        let payload: Vec<u8> = chunks
            .iter()
            .flat_map(|chunk| chunk.iter().copied())
            .collect();
        tokio::spawn(async move {
            writer.write_all(&payload).await.expect("write");
        });
        let mut reader = BufReader::new(reader);
        read_frame_line(&mut reader).await
    }

    #[tokio::test]
    async fn reads_one_line_at_a_time() {
        let (mut writer, reader) = tokio::io::duplex(1024);
        writer
            .write_all(b"{\"a\":1}\n{\"b\":2}\n")
            .await
            .expect("write");
        drop(writer);
        let mut reader = BufReader::new(reader);
        assert_eq!(
            read_frame_line(&mut reader).await.expect("first").unwrap(),
            b"{\"a\":1}"
        );
        assert_eq!(
            read_frame_line(&mut reader).await.expect("second").unwrap(),
            b"{\"b\":2}"
        );
        assert!(read_frame_line(&mut reader).await.expect("eof").is_none());
    }

    #[tokio::test]
    async fn crlf_is_accepted() {
        let line = read_after(&[b"{\"type\":\"stop\"}\r\n"])
            .await
            .expect("line")
            .expect("some");
        assert_eq!(line, b"{\"type\":\"stop\"}");
    }

    #[tokio::test]
    async fn oversized_lines_are_rejected() {
        let payload = vec![b'x'; MAX_LINE_BYTES + 1];
        let error = read_after(&[&payload]).await.expect_err("too long");
        assert!(matches!(error, FrameError::LineTooLong));
    }

    #[tokio::test]
    async fn a_partial_line_at_eof_is_an_error() {
        let error = read_after(&[b"{\"type\""]).await.expect_err("partial");
        assert!(matches!(error, FrameError::UnexpectedEof));
    }

    #[test]
    fn client_frames_are_dispatched_by_shape() {
        let hello = parse_client_line(
            br#"{"type":"hello","nonce":"abc","gui_pid":7,"protocol_version":1}"#,
        )
        .expect("hello");
        assert!(matches!(
            hello,
            ClientFrame::Hello(Hello {
                gui_pid: 7,
                protocol_version: 1,
                ..
            })
        ));
        assert_eq!(
            parse_client_line(br#"{"type":"stop"}"#).expect("stop"),
            ClientFrame::Stop
        );
        let request =
            parse_client_line(br#"{"command":{"type":"query_status"}}"#).expect("request");
        assert!(matches!(
            request,
            ClientFrame::Request(CommandRequest {
                command: Command::QueryStatus
            })
        ));
        assert!(matches!(
            parse_client_line(br#"{"type":"bye"}"#).expect_err("unknown"),
            FrameError::UnknownType(kind) if kind == "bye"
        ));
        assert!(parse_client_line(b"not json").is_err());
    }

    #[test]
    fn response_has_no_events_and_encodes_seq_as_a_string() {
        let frame = ServerFrame::Response {
            ok: true,
            error: None,
            snapshot: None,
            invite_candidates: None,
            event_seq: Some(Seq::new(12)),
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(value["type"], "response");
        assert_eq!(value["ok"], true);
        assert_eq!(value["event_seq"], "12");
        assert!(
            value.get("events").is_none(),
            "responses must not carry events"
        );
        assert!(value["error"].is_null());
        assert!(value["snapshot"].is_null());
        assert!(value["invite_candidates"].is_null());

        // The GUI decodes the same frame back.
        let decoded: ServerFrame = serde_json::from_value(value).expect("deserialize");
        assert!(matches!(decoded, ServerFrame::Response { ok: true, .. }));
    }

    #[test]
    fn event_frame_encodes_seq_as_a_string() {
        let frame = ServerFrame::Event {
            seq: Seq::new(42),
            event: Event::EngineState(EngineState::Running),
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(value["type"], "event");
        assert_eq!(value["seq"], "42");
        assert!(value.get("event").is_some());
        let decoded: ServerFrame = serde_json::from_value(value).expect("deserialize");
        assert!(matches!(decoded, ServerFrame::Event { seq, .. } if seq == Seq::new(42)));
    }

    #[test]
    fn hello_ack_and_fatal_shapes_match_the_spec() {
        let ack = serde_json::to_value(ServerFrame::HelloAck {
            protocol_version: 1,
            engine_version: "0.1.0".into(),
            instance_id: "a".repeat(32),
        })
        .expect("ack");
        assert_eq!(ack["type"], "hello_ack");
        assert_eq!(ack["protocol_version"], 1);
        assert_eq!(ack["engine_version"], "0.1.0");
        assert_eq!(ack["instance_id"], "a".repeat(32));

        let fatal = serde_json::to_value(ServerFrame::Fatal {
            error: UiError::new("ipc.pipe", "ipc", "管道错误", None),
        })
        .expect("fatal");
        assert_eq!(fatal["type"], "fatal");
        assert_eq!(fatal["error"]["code"], "ipc.pipe");
        let decoded: ServerFrame = serde_json::from_value(fatal).expect("deserialize fatal");
        assert!(matches!(decoded, ServerFrame::Fatal { error } if error.code == "ipc.pipe"));
    }

    #[tokio::test]
    async fn client_writes_round_trip_through_the_engine_parser() {
        let (mut writer, reader) = tokio::io::duplex(4096);
        let hello = Hello::new("a".repeat(32), 7);
        write_hello(&mut writer, &hello).await.expect("hello");
        write_request(&mut writer, Command::QueryStatus)
            .await
            .expect("request");
        write_stop(&mut writer).await.expect("stop");
        drop(writer);

        let mut reader = BufReader::new(reader);
        let first = read_frame_line(&mut reader).await.expect("line").unwrap();
        assert!(matches!(
            parse_client_line(&first).expect("hello"),
            ClientFrame::Hello(parsed) if parsed == hello
        ));
        let second = read_frame_line(&mut reader).await.expect("line").unwrap();
        assert!(matches!(
            parse_client_line(&second).expect("request"),
            ClientFrame::Request(CommandRequest {
                command: Command::QueryStatus
            })
        ));
        let third = read_frame_line(&mut reader).await.expect("line").unwrap();
        assert_eq!(parse_client_line(&third).expect("stop"), ClientFrame::Stop);
    }
}
