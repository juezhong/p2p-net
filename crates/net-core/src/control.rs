//! Local control socket shared by `run`, `pair` and `status` (SPEC §10.4, §11).
//!
//! The protocol is JSON Lines: one [`ControlRequest`] line and one
//! [`ControlResponse`] line per connection. A line longer than
//! [`MAX_CONTROL_LINE_BYTES`] is rejected without panicking. The socket lives
//! under `$XDG_RUNTIME_DIR/p2p-net/`, is created with mode 0600 in a 0700
//! directory and is removed on shutdown. It is a Unix socket only: this is not
//! a TCP service.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::OwnedReadHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

use crate::actor::StatusSnapshot;
use crate::domain::{Command, Event, InviteCandidate};
use crate::error::NetError;
use crate::sys::effective_uid;

/// Maximum accepted request/response line length (64 KiB, SPEC ticket 006).
pub const MAX_CONTROL_LINE_BYTES: usize = 64 * 1024;
/// Permission bits for the control directory.
pub const CONTROL_DIR_MODE: u32 = 0o700;
/// Permission bits for the control socket itself.
pub const CONTROL_SOCKET_MODE: u32 = 0o600;

/// Prefix of the internal error produced when a request cannot be decoded.
///
/// An older engine that does not know a newer [`Command`] variant fails while
/// deserializing the request instead of returning a typed error. Clients can
/// recognise that case and suggest upgrading instead of showing the raw decode
/// error.
const INVALID_REQUEST_PREFIX: &str = "invalid control request:";

/// Whether `error` means the engine could not decode the request at all.
///
/// This is how an engine answers a [`Command`] variant it does not know (for
/// example an older engine receiving `QueryInviteCandidates`).
pub fn is_unsupported_request(error: &NetError) -> bool {
    matches!(error, NetError::Internal(message) if message.starts_with(INVALID_REQUEST_PREFIX))
}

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
    /// Invite candidates, only for `QueryInviteCandidates` (ticket 038).
    ///
    /// Omitted for every other command so existing responses stay
    /// byte-for-byte stable and older clients keep decoding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_candidates: Option<Vec<InviteCandidate>>,
}

impl ControlResponse {
    /// Build a successful response.
    pub fn success(events: Vec<Event>, status: Option<StatusSnapshot>) -> Self {
        Self {
            ok: true,
            events,
            error: None,
            status,
            invite_candidates: None,
        }
    }

    /// Build a failed response.
    pub fn failure(error: NetError) -> Self {
        Self {
            ok: false,
            events: Vec::new(),
            error: Some(error),
            status: None,
            invite_candidates: None,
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

/// Resolve the default runtime directory for the control socket.
///
/// Precedence:
/// 1. a non-empty `$XDG_RUNTIME_DIR`;
/// 2. `/run` when running as root (socket becomes `/run/p2p-net/control.sock`);
/// 3. `/run/user/<uid>` when it already exists and is owned by the user;
/// 4. `$TMPDIR` (or `/tmp`) plus `p2p-net-<uid>`.
///
/// An existing candidate must be a directory owned by the effective uid;
/// otherwise it is skipped so a stale directory owned by another user cannot
/// capture the socket. Missing directories are accepted because the caller
/// creates them with mode 0700.
pub fn default_runtime_dir() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let tmpdir = std::env::var_os("TMPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let euid = effective_uid();
    let run_user_exists = PathBuf::from(format!("/run/user/{euid}")).exists();
    runtime_dir_from(xdg.as_deref(), euid, &tmpdir, run_user_exists, |path| {
        runtime_dir_usable(path, euid)
    })
}

/// Resolve the default control socket path.
pub fn default_socket_path() -> Option<PathBuf> {
    control_socket_path_in(default_runtime_dir().as_deref())
}

fn runtime_dir_usable(path: &Path, euid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;

    match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata.is_dir() && metadata.uid() == euid,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// Pure precedence resolver. `run_user_exists` is injected so the priority
/// order can be tested without depending on the host's `/run/user` layout.
fn runtime_dir_from(
    xdg: Option<&Path>,
    euid: u32,
    tmpdir: &Path,
    run_user_exists: bool,
    usable: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(dir) = xdg {
        if usable(dir) {
            return Some(dir.to_path_buf());
        }
    }
    if euid == 0 {
        let run = Path::new("/run");
        if usable(run) {
            return Some(run.to_path_buf());
        }
    }
    let run_user = PathBuf::from(format!("/run/user/{euid}"));
    if run_user_exists && usable(&run_user) {
        return Some(run_user);
    }
    let tmp = tmpdir.join(format!("p2p-net-{euid}"));
    if usable(&tmp) {
        return Some(tmp);
    }
    None
}

/// Removes the socket file when dropped, if it is still the same socket this
/// guard bound.
///
/// The guard records the bound socket's `(device, inode)`; a later engine's
/// socket at the same path has different metadata and is left alone. It also
/// holds an exclusive `flock` on a sibling `control.lock` file for its whole
/// lifetime, so two engines can never own the same control path concurrently.
#[derive(Debug)]
pub struct SocketPathGuard {
    path: PathBuf,
    /// Hard link that pins the inode this guard bound, so the inode cannot be
    /// reused by a later socket at the same path while the guard exists.
    token: PathBuf,
    device: u64,
    inode: u64,
    /// Released (and therefore unlocks) when the guard is dropped.
    _lock: File,
}

impl SocketPathGuard {
    /// Path this guard owns.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SocketPathGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};

        if let Ok(metadata) = std::fs::symlink_metadata(&self.path) {
            if metadata.file_type().is_socket()
                && metadata.dev() == self.device
                && metadata.ino() == self.inode
            {
                let _ = std::fs::remove_file(&self.path);
            }
        }
        // The token link keeps the inode alive until here; drop it last so an
        // external replacement could not reuse the inode before the check.
        let _ = std::fs::remove_file(&self.token);
    }
}

/// Acquire the exclusive engine lock next to the control socket.
///
/// `flock(LOCK_EX | LOCK_NB)` is atomic and released automatically when the
/// process exits, so a crashed engine never leaves a stale lock behind.
fn acquire_engine_lock(path: &Path) -> io::Result<File> {
    let lock_path = path.with_file_name("control.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(CONTROL_SOCKET_MODE)
        .open(&lock_path)?;
    // SAFETY: `flock` only reads the file descriptor and scalar flags.
    let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(lock);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("已有引擎持有控制 socket {}", path.display()),
        ))
    } else {
        Err(error)
    }
}

/// Create the parent directory (0700) and bind a control socket (0600).
///
/// A live engine is detected before anything is removed: an exclusive lock
/// plus a connect probe refuse a second engine instead of stealing its socket.
/// A stale socket file (no listener) is replaced. Any other file at the path is
/// left untouched and reported as an error.
pub fn bind_listener(path: &Path) -> io::Result<(UnixListener, SocketPathGuard)> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "控制 socket 路径没有父目录"))?;
    std::fs::create_dir_all(parent)?;
    set_mode(parent, CONTROL_DIR_MODE)?;

    // Hold the lock before touching the path. Two simultaneous `run` starts
    // race here; exactly one wins and the other is refused.
    let lock = acquire_engine_lock(path)?;

    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_socket() {
                // With the exclusive lock held this should already be stale,
                // but probe anyway so an older engine without the lock is
                // never silently displaced.
                if std::os::unix::net::UnixStream::connect(path).is_ok() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("控制 socket {} 正在被另一个引擎使用", path.display()),
                    ));
                }
                std::fs::remove_file(path)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("控制 socket 路径 {} 已存在且不是 socket", path.display()),
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let listener = UnixListener::bind(path)?;
    set_mode(path, CONTROL_SOCKET_MODE)?;
    // Pin the bound inode with an internal hard link. If an external actor
    // replaces the socket later, its inode differs (ours cannot be reused
    // while the token exists), so `Drop` only removes our own socket.
    let token = path.with_file_name(format!(".control.sock.owner.{}", std::process::id()));
    let _ = std::fs::remove_file(&token);
    std::fs::hard_link(path, &token)?;
    let metadata = std::fs::symlink_metadata(&token)?;
    Ok((
        listener,
        SocketPathGuard {
            path: path.to_path_buf(),
            token,
            device: metadata.dev(),
            inode: metadata.ino(),
            _lock: lock,
        },
    ))
}

fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// A transient `accept()` failure that must not stop the server.
fn is_transient_accept_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
    )
}

/// Source of accepted control connections.
///
/// Abstracted so tests can inject a transient `accept()` error without a real
/// kernel fault; production uses a [`UnixListener`].
#[async_trait]
trait Acceptor: Send + Sync {
    async fn accept(&self) -> io::Result<UnixStream>;
}

struct ListenerAcceptor(UnixListener);

#[async_trait]
impl Acceptor for ListenerAcceptor {
    async fn accept(&self) -> io::Result<UnixStream> {
        self.0.accept().await.map(|(stream, _address)| stream)
    }
}

/// Serve control connections forever (until the listener fails).
pub async fn serve<H: ControlHandler>(listener: UnixListener, handler: H) -> io::Result<()> {
    serve_acceptor(ListenerAcceptor(listener), handler, None).await
}

/// Serve control connections until `shutdown` becomes `true`.
pub async fn serve_with_shutdown<H: ControlHandler>(
    listener: UnixListener,
    handler: H,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    serve_acceptor(ListenerAcceptor(listener), handler, Some(shutdown)).await
}

async fn serve_acceptor<H: ControlHandler, A: Acceptor>(
    acceptor: A,
    handler: H,
    mut shutdown: Option<watch::Receiver<bool>>,
) -> io::Result<()> {
    let handler = Arc::new(handler);
    loop {
        let accepted = match shutdown.as_mut() {
            Some(stop) => tokio::select! {
                accepted = acceptor.accept() => Some(accepted),
                _ = stop.wait_for(|stop| *stop) => None,
            },
            None => Some(acceptor.accept().await),
        };
        let Some(accepted) = accepted else {
            return Ok(());
        };
        let stream = match accepted {
            Ok(stream) => stream,
            Err(error) if is_transient_accept_error(&error) => continue,
            Err(error) => return Err(error),
        };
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
                "{INVALID_REQUEST_PREFIX} {err}"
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
    use crate::domain::{EngineState, InviteCandidateKind, SessionState};
    use crate::link::LinkStats;
    use crate::reservation::ReservationState;
    use serde_json::json;
    use std::time::Duration;

    struct FakeHandler;

    /// Returns one injected `EINTR` before delegating to a real listener.
    struct FlakyAcceptor {
        inner: UnixListener,
        failures: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl Acceptor for FlakyAcceptor {
        async fn accept(&self) -> io::Result<UnixStream> {
            use std::sync::atomic::Ordering;
            if self.failures.swap(0, Ordering::SeqCst) > 0 {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            self.inner.accept().await.map(|(stream, _address)| stream)
        }
    }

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
                origin: crate::domain::PairingOrigin::Manual,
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
            introduction: crate::actor::IntroductionStatus::default(),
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

    #[test]
    fn unsupported_request_detection_covers_only_decode_failures() {
        assert!(is_unsupported_request(&NetError::Internal(
            "invalid control request: unknown variant `query_invite_candidates`".to_string()
        )));
        assert!(!is_unsupported_request(&NetError::Internal(
            "engine actor stopped".to_string()
        )));
        assert!(!is_unsupported_request(&NetError::Config(
            crate::error::ConfigError::Reservation("no candidates".to_string())
        )));
    }

    #[test]
    fn invite_candidate_responses_are_additive_and_optional() {
        let response = ControlResponse {
            ok: true,
            events: Vec::new(),
            error: None,
            status: None,
            invite_candidates: Some(vec![InviteCandidate {
                peer: vip("10.77.0.2"),
                kind: InviteCandidateKind::Reservation,
                reservation: Some(ReservationState::Acknowledged),
                session: SessionState::Idle,
                label: Some("fedora-vm".to_string()),
            }]),
        };
        let value = serde_json::to_value(&response).expect("response serializes");
        assert_eq!(value["invite_candidates"][0]["peer"], "10.77.0.2");
        assert_eq!(value["invite_candidates"][0]["kind"], "reservation");
        assert_eq!(
            serde_json::from_value::<ControlResponse>(value).expect("response decodes"),
            response
        );

        // Older responses without the field keep decoding, and ordinary
        // responses omit it.
        let legacy: ControlResponse = serde_json::from_value(json!({
            "ok": true,
            "events": [],
            "error": null,
            "status": null
        }))
        .expect("legacy response decodes");
        assert!(legacy.invite_candidates.is_none());

        let ordinary = ControlResponse::success(Vec::new(), None);
        let value = serde_json::to_value(ordinary).expect("ordinary response serializes");
        assert!(
            value.get("invite_candidates").is_none(),
            "empty candidate sets must be omitted: {value}"
        );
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
    fn runtime_dir_prefers_xdg() {
        let xdg = Path::new("/run/user/1000");
        assert_eq!(
            runtime_dir_from(Some(xdg), 1000, Path::new("/tmp"), true, |_| true),
            Some(xdg.to_path_buf())
        );
    }

    #[test]
    fn xdg_unusable_falls_back_to_run_user() {
        let xdg = Path::new("/run/user/1000");
        let run_user = Path::new("/run/user/2000");
        assert_eq!(
            runtime_dir_from(Some(xdg), 2000, Path::new("/tmp"), true, |path| {
                path == run_user
            }),
            Some(run_user.to_path_buf())
        );
    }

    #[test]
    fn missing_run_user_falls_back_to_tmp() {
        let xdg = Path::new("/run/user/1000");
        let tmp = Path::new("/tmp/p2p-net-2000");
        assert_eq!(
            runtime_dir_from(Some(xdg), 2000, Path::new("/tmp"), false, |path| {
                path == tmp
            }),
            Some(tmp.to_path_buf())
        );
    }

    #[test]
    fn root_runtime_dir_yields_run_p2p_net_socket() {
        let runtime = runtime_dir_from(None, 0, Path::new("/tmp"), false, |path| {
            path == Path::new("/run")
        })
        .expect("root runtime dir");
        assert_eq!(runtime, PathBuf::from("/run"));
        assert_eq!(
            control_socket_path_in(Some(&runtime)),
            Some(PathBuf::from("/run/p2p-net/control.sock"))
        );
    }

    #[test]
    fn root_falls_back_when_run_is_unusable() {
        let tmp = Path::new("/tmp/p2p-net-0");
        assert_eq!(
            runtime_dir_from(None, 0, Path::new("/tmp"), false, |path| path == tmp),
            Some(tmp.to_path_buf())
        );
    }

    #[test]
    fn non_root_runtime_dir_uses_per_uid_tmp() {
        let uid = 4242;
        assert_eq!(
            runtime_dir_from(None, uid, Path::new("/tmp"), false, |path| {
                path == Path::new("/tmp/p2p-net-4242")
            }),
            Some(PathBuf::from("/tmp/p2p-net-4242"))
        );
    }

    #[test]
    fn unresolvable_runtime_dirs_are_rejected() {
        assert_eq!(
            runtime_dir_from(None, 4242, Path::new("/tmp"), true, |_| false),
            None
        );
    }

    #[test]
    fn runtime_dir_usable_accepts_missing_and_rejects_regular_files() {
        let dir = unique_dir("usable-kind");
        let missing = dir.join("missing");
        assert!(!missing.exists());
        assert!(runtime_dir_usable(&missing, effective_uid()));

        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("file");
        std::fs::write(&file, b"x").expect("write regular file");
        assert!(!runtime_dir_usable(&file, effective_uid()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_dir_usable_rejects_a_directory_owned_by_another_euid() {
        let dir = unique_dir("usable-owner");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let euid = effective_uid();
        assert!(runtime_dir_usable(&dir, euid));
        assert!(!runtime_dir_usable(&dir, euid.wrapping_add(1)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_runtime_dir_always_resolves() {
        // Missing candidates are accepted, so the per-uid tmp fallback always
        // names a path and the default resolution must never be empty. On a
        // host without XDG_RUNTIME_DIR (such as the sudo acceptance run) this
        // exercises the /run or TMPDIR fallback.
        assert!(default_runtime_dir().is_some());
        assert!(default_socket_path().is_some());
    }

    #[test]
    fn default_socket_path_has_the_p2p_net_control_sock_shape() {
        let path = default_socket_path().expect("runtime dir fallback always yields a path");
        let parent = path.parent().expect("socket path has a parent");
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("control.sock")
        );
        assert_eq!(
            parent.file_name().and_then(|name| name.to_str()),
            Some("p2p-net")
        );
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
    async fn a_live_engine_socket_is_never_replaced() {
        let dir = unique_dir("live-refuse");
        let path = dir.join("control.sock");
        let (listener, guard) = bind_listener(&path).expect("first engine binds");
        let server = tokio::spawn(serve(listener, FakeHandler));

        let error = bind_listener(&path).expect_err("a second engine must be refused");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");

        // The first engine's socket is still reachable, not unlinked.
        let response = request_command(&path, Command::Start)
            .await
            .expect("first engine still serves");
        assert!(response.ok);

        server.abort();
        drop(guard);
        assert!(!path.exists(), "the owning guard removes its own socket");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_engine_starts_create_exactly_one_owner() {
        let dir = unique_dir("concurrent-bind");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("control.sock");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));

        let start = |path: PathBuf, barrier: Arc<tokio::sync::Barrier>| {
            tokio::spawn(async move {
                barrier.wait().await;
                // Keep the guard alive until both tasks have attempted the
                // lock, so the second one really races against a held lock.
                bind_listener(&path)
            })
        };
        let left = start(path.clone(), Arc::clone(&barrier));
        let right = start(path.clone(), barrier);
        let left = left.await.expect("left task");
        let right = right.await.expect("right task");

        let successes = [left.is_ok(), right.is_ok()]
            .iter()
            .filter(|success| **success)
            .count();
        assert_eq!(
            successes, 1,
            "exactly one concurrent engine may own the socket: left={left:?} right={right:?}"
        );
        for error in [left.as_ref().err(), right.as_ref().err()]
            .into_iter()
            .flatten()
        {
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");
        }
        drop(left);
        drop(right);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_guard_only_removes_the_socket_it_created() {
        let dir = unique_dir("guard-owner");
        let path = dir.join("control.sock");
        let (listener, guard) = bind_listener(&path).expect("bind");
        drop(listener);
        std::fs::remove_file(&path).expect("remove own socket");
        // Simulate a later engine publishing its socket at the same path.
        let replacement = std::os::unix::net::UnixListener::bind(&path).expect("replacement");

        drop(guard);

        assert!(
            path.exists(),
            "dropping an old guard must not delete a later engine's socket"
        );
        drop(replacement);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn transient_accept_errors_do_not_stop_the_server() {
        use std::sync::atomic::AtomicUsize;

        let dir = unique_dir("accept-retry");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("control.sock");
        let listener = UnixListener::bind(&path).expect("bind");
        let acceptor = FlakyAcceptor {
            inner: listener,
            failures: AtomicUsize::new(1),
        };
        let server = tokio::spawn(serve_acceptor(acceptor, FakeHandler, None));

        let response = request_command(&path, Command::Start)
            .await
            .expect("server keeps serving after a transient accept error");
        assert!(response.ok);

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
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
