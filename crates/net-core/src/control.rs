//! Local control socket shared by `run`, `pair` and `status` (SPEC §10.4, §11).
//!
//! The protocol is JSON Lines: one [`ControlRequest`] line and one
//! [`ControlResponse`] line per connection. A line longer than
//! [`MAX_CONTROL_LINE_BYTES`] is rejected without panicking. The socket lives
//! under `$XDG_RUNTIME_DIR/p2p-net/`, is created with mode 0600 in a 0700
//! directory and is removed on shutdown. It is a Unix socket only: this is not
//! a TCP service.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::OwnedReadHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

use crate::actor::StatusSnapshot;
use crate::domain::{Command, Event};
use crate::error::NetError;

/// Maximum accepted request/response line length (64 KiB, SPEC ticket 006).
pub const MAX_CONTROL_LINE_BYTES: usize = 64 * 1024;
/// Permission bits for the control directory.
pub const CONTROL_DIR_MODE: u32 = 0o700;
/// Permission bits for the control socket itself.
pub const CONTROL_SOCKET_MODE: u32 = 0o600;

/// One command sent by a CLI client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlRequest {
    /// Command to execute.
    pub command: Command,
}

impl ControlRequest {
    /// Wrap a command into a request.
    pub fn new(command: Command) -> Self {
        Self { command }
    }
}

/// Response for one [`ControlRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlResponse {
    /// `true` when the command succeeded.
    pub ok: bool,
    /// Events produced while handling the command.
    pub events: Vec<Event>,
    /// Command failure, if any.
    pub error: Option<NetError>,
    /// Status snapshot, only for `QueryStatus`.
    pub status: Option<StatusSnapshot>,
}

impl ControlResponse {
    /// Build a successful response.
    pub fn success(events: Vec<Event>, status: Option<StatusSnapshot>) -> Self {
        Self {
            ok: true,
            events,
            error: None,
            status,
        }
    }

    /// Build a failed response.
    pub fn failure(error: NetError) -> Self {
        Self {
            ok: false,
            events: Vec::new(),
            error: Some(error),
            status: None,
        }
    }
}

/// Command handler consumed by [`serve`].
#[async_trait]
pub trait ControlHandler: Send + Sync + 'static {
    /// Handle one request.
    async fn handle(&self, request: ControlRequest) -> ControlResponse;
}

/// Resolve the control socket path for a given runtime directory.
pub fn control_socket_path_in(runtime_dir: Option<&Path>) -> Option<PathBuf> {
    runtime_dir
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join("p2p-net").join("control.sock"))
}

/// Resolve the default control socket path from `$XDG_RUNTIME_DIR`.
pub fn default_socket_path() -> Option<PathBuf> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    control_socket_path_in(runtime_dir.as_deref())
}

/// Removes the socket file when dropped, if it is still a Unix socket.
#[derive(Debug)]
pub struct SocketPathGuard {
    path: PathBuf,
}

impl SocketPathGuard {
    /// Path this guard owns.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SocketPathGuard {
    fn drop(&mut self) {
        remove_socket_if_present(&self.path);
    }
}

/// Create the parent directory (0700) and bind a control socket (0600).
///
/// An existing socket file is treated as stale and replaced. Any other file at
/// the path is left untouched and reported as an error.
pub fn bind_listener(path: &Path) -> io::Result<(UnixListener, SocketPathGuard)> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "control socket path has no parent directory",
        )
    })?;
    std::fs::create_dir_all(parent)?;
    set_mode(parent, CONTROL_DIR_MODE)?;

    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            use std::os::unix::fs::FileTypeExt;
            if metadata.file_type().is_socket() {
                std::fs::remove_file(path)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "control socket path {} exists and is not a socket",
                        path.display()
                    ),
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let listener = UnixListener::bind(path)?;
    set_mode(path, CONTROL_SOCKET_MODE)?;
    Ok((
        listener,
        SocketPathGuard {
            path: path.to_path_buf(),
        },
    ))
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

fn remove_socket_if_present(path: &Path) {
    use std::os::unix::fs::FileTypeExt;
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_socket() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Serve control connections forever (until the listener fails).
pub async fn serve<H: ControlHandler>(listener: UnixListener, handler: H) -> io::Result<()> {
    serve_until(listener, handler, None).await
}

/// Serve control connections until `shutdown` becomes `true`.
pub async fn serve_with_shutdown<H: ControlHandler>(
    listener: UnixListener,
    handler: H,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    serve_until(listener, handler, Some(shutdown)).await
}

async fn serve_until<H: ControlHandler>(
    listener: UnixListener,
    handler: H,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> io::Result<()> {
    let handler = Arc::new(handler);
    loop {
        let accepted = match shutdown.as_mut() {
            Some(stop) => tokio::select! {
                accepted = listener.accept() => Some(accepted),
                _ = stop.wait_for(|stop| *stop) => None,
            },
            None => Some(listener.accept().await),
        };
        let Some(accepted) = accepted else {
            return Ok(());
        };
        let (stream, _address) = accepted?;
        let handler = Arc::clone(&handler);
        tokio::spawn(handle_connection(stream, handler));
    }
}

async fn handle_connection<H: ControlHandler>(stream: UnixStream, handler: Arc<H>) {
    let (mut reader, mut writer) = stream.into_split();
    let response = match read_line(&mut reader).await {
        Ok(Some(line)) => match serde_json::from_slice::<ControlRequest>(&line) {
            Ok(request) => handler.handle(request).await,
            Err(err) => ControlResponse::failure(NetError::Internal(format!(
                "invalid control request: {err}"
            ))),
        },
        Ok(None) => return,
        Err(ReadLineError::TooLong) => ControlResponse::failure(NetError::Internal(format!(
            "control request exceeds {MAX_CONTROL_LINE_BYTES} bytes"
        ))),
        Err(ReadLineError::Io(err)) => {
            ControlResponse::failure(NetError::Internal(format!("control read error: {err}")))
        }
    };

    let mut bytes = match serde_json::to_vec(&response) {
        Ok(bytes) => bytes,
        Err(err) => {
            let fallback = ControlResponse::failure(NetError::Internal(format!(
                "control response serialization failed: {err}"
            )));
            serde_json::to_vec(&fallback).unwrap_or_default()
        }
    };
    bytes.push(b'\n');
    let _ = writer.write_all(&bytes).await;
}

enum ReadLineError {
    Io(io::Error),
    TooLong,
}

/// Read one newline-terminated line, bounded by [`MAX_CONTROL_LINE_BYTES`].
async fn read_line(reader: &mut OwnedReadHalf) -> Result<Option<Vec<u8>>, ReadLineError> {
    let mut line = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = reader.read(&mut chunk).await.map_err(ReadLineError::Io)?;
        if read == 0 {
            break;
        }
        if let Some(position) = chunk[..read].iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&chunk[..position]);
            if line.len() > MAX_CONTROL_LINE_BYTES {
                return Err(ReadLineError::TooLong);
            }
            return Ok(Some(line));
        }
        line.extend_from_slice(&chunk[..read]);
        if line.len() > MAX_CONTROL_LINE_BYTES {
            return Err(ReadLineError::TooLong);
        }
    }
    if line.is_empty() {
        Ok(None)
    } else if line.len() > MAX_CONTROL_LINE_BYTES {
        Err(ReadLineError::TooLong)
    } else {
        Ok(Some(line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::{PeerStatus, StatusSnapshot};
    use crate::config::VirtualIp;
    use crate::domain::EngineState;
    use crate::link::LinkStats;
    use serde_json::json;
    use std::time::Duration;

    struct FakeHandler;

    #[async_trait]
    impl ControlHandler for FakeHandler {
        async fn handle(&self, request: ControlRequest) -> ControlResponse {
            match request.command {
                Command::QueryStatus => ControlResponse::success(Vec::new(), Some(snapshot())),
                Command::Start => {
                    ControlResponse::success(vec![Event::EngineState(EngineState::Running)], None)
                }
                _ => ControlResponse::failure(NetError::Internal("unsupported".to_string())),
            }
        }
    }

    fn vip(addr: &str) -> VirtualIp {
        addr.parse().expect("valid test virtual ip")
    }

    fn snapshot() -> StatusSnapshot {
        StatusSnapshot {
            engine: EngineState::Running,
            peers: vec![PeerStatus {
                peer: vip("10.77.0.2"),
                state: crate::domain::SessionState::Idle,
                generation: None,
                rtt_ms: None,
                stats: LinkStats::default(),
            }],
            drop_unknown_destination: 0,
            drop_invalid: 0,
        }
    }

    fn unique_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("p2p-net-control-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    async fn request(path: &Path, bytes: &[u8]) -> io::Result<ControlResponse> {
        let stream = UnixStream::connect(path).await?;
        let (mut reader, mut writer) = stream.into_split();
        writer.write_all(bytes).await?;
        writer.shutdown().await?;
        let mut response = Vec::new();
        reader.read_to_end(&mut response).await?;
        let line = response
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        serde_json::from_slice(line).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    async fn request_command(path: &Path, command: Command) -> io::Result<ControlResponse> {
        let mut line =
            serde_json::to_vec(&ControlRequest::new(command)).expect("request serializes");
        line.push(b'\n');
        request(path, &line).await
    }

    #[tokio::test]
    async fn query_status_roundtrips_over_json_lines() {
        let dir = unique_dir("roundtrip");
        let path = dir.join("control.sock");
        let (listener, guard) = bind_listener(&path).expect("bind control socket");
        let server = tokio::spawn(serve(listener, FakeHandler));

        let response = request_command(&path, Command::QueryStatus)
            .await
            .expect("control roundtrip");
        assert!(response.ok);
        assert!(response.error.is_none());
        assert_eq!(response.status, Some(snapshot()));
        assert!(response.events.is_empty());

        server.abort();
        drop(guard);
        assert!(!path.exists(), "socket file was not removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn malformed_json_does_not_kill_the_server() {
        let dir = unique_dir("malformed");
        let path = dir.join("control.sock");
        let (listener, guard) = bind_listener(&path).expect("bind control socket");
        let server = tokio::spawn(serve(listener, FakeHandler));

        let response = request(&path, b"this is not json\n")
            .await
            .expect("server replies to malformed input");
        assert!(!response.ok);
        assert!(matches!(response.error, Some(NetError::Internal(_))));

        let response = request_command(&path, Command::Start)
            .await
            .expect("server survives malformed input");
        assert!(response.ok);
        assert_eq!(
            response.events,
            vec![Event::EngineState(EngineState::Running)]
        );

        server.abort();
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn oversized_line_is_rejected() {
        let dir = unique_dir("oversized");
        let path = dir.join("control.sock");
        let (listener, guard) = bind_listener(&path).expect("bind control socket");
        let server = tokio::spawn(serve(listener, FakeHandler));

        let payload = vec![b'x'; MAX_CONTROL_LINE_BYTES + 1];
        let response = request(&path, &payload)
            .await
            .expect("server replies to an oversized line");
        assert!(!response.ok);
        match response.error {
            Some(NetError::Internal(message)) => {
                assert!(message.contains("exceeds"), "unexpected message: {message}");
            }
            other => panic!("expected an oversized-line error, got {other:?}"),
        }

        server.abort();
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bind_creates_private_socket_and_directory() {
        use std::os::unix::fs::PermissionsExt;

        let dir = unique_dir("private");
        let path = dir.join("control.sock");
        let (_listener, guard) = bind_listener(&path).expect("bind control socket");

        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let socket_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, CONTROL_DIR_MODE, "directory mode");
        assert_eq!(socket_mode, CONTROL_SOCKET_MODE, "socket mode");

        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stale_socket_is_replaced_but_regular_files_are_not() {
        let dir = unique_dir("stale");
        let path = dir.join("control.sock");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        {
            let _stale =
                std::os::unix::net::UnixListener::bind(&path).expect("create stale socket");
        }
        assert!(path.exists());
        let (_listener, guard) = bind_listener(&path).expect("replace stale socket");
        drop(guard);

        std::fs::write(&path, b"not a socket").expect("write regular file");
        let error = bind_listener(&path).expect_err("regular files are refused");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn socket_path_uses_xdg_runtime_dir() {
        assert_eq!(
            control_socket_path_in(Some(Path::new("/run/user/1000"))),
            Some(PathBuf::from("/run/user/1000/p2p-net/control.sock"))
        );
        assert_eq!(control_socket_path_in(None), None);
        assert_eq!(control_socket_path_in(Some(Path::new(""))), None);
    }

    #[test]
    fn control_response_json_fields_are_stable() {
        let response = ControlResponse::failure(NetError::Internal("boom".to_string()));
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            json!({
                "ok": false,
                "events": [],
                "error": {"internal": "boom"},
                "status": null
            })
        );
    }

    #[tokio::test]
    async fn shutdown_stops_accepting() {
        let dir = unique_dir("shutdown");
        let path = dir.join("control.sock");
        let (listener, guard) = bind_listener(&path).expect("bind control socket");
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let server = tokio::spawn(serve_with_shutdown(listener, FakeHandler, shutdown_rx));

        shutdown_tx.send(true).expect("trigger shutdown");
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("server stopped in time")
            .expect("server task")
            .expect("server returned ok");
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
