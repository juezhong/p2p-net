//! GUI <-> engine pipe frames (ticket 055, SPEC §18.3.2).
//!
//! UTF-8 JSON Lines: one JSON object per `\n`-terminated line, capped at
//! 64 KiB. The wire protocol is independent of the peer wire protocol. All
//! types here are platform-neutral so the framing and handshake logic is
//! tested on Linux with `tokio::io::duplex`.
//!
//! Business requests reuse the shape of the Unix control socket request
//! (`{"command": ...}`), but responses deliberately do **not** carry events:
//! events have their own frame and `seq` (decimal string).

use std::fmt;
use std::io;

use net_core::domain::{Command, Event, InviteCandidate};
use net_core::embedded::{EngineSnapshot, Seq};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum accepted line length in bytes, excluding the terminating `\n`.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// A frame sent by the engine to the GUI.
#[allow(clippy::large_enum_variant)] // wire frames are serialized, not queued
#[derive(Debug, Clone, Serialize)]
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
        error: Option<net_core::error::UiError>,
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
        error: net_core::error::UiError,
    },
}

/// A frame sent by the GUI to the engine.
#[derive(Debug, Clone, PartialEq)]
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Hello {
    /// 128-bit nonce echoed from the launch arguments.
    pub nonce: String,
    /// GUI process id.
    pub gui_pid: u32,
    /// Protocol version the GUI speaks.
    pub protocol_version: u32,
}

/// Business request; same JSON shape as the Unix control request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::error::UiError;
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
    }

    #[test]
    fn event_frame_encodes_seq_as_a_string() {
        let frame = ServerFrame::Event {
            seq: Seq::new(42),
            event: Event::EngineState(net_core::domain::EngineState::Running),
        };
        let value = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(value["type"], "event");
        assert_eq!(value["seq"], "42");
        assert!(value.get("event").is_some());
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
    }
}
