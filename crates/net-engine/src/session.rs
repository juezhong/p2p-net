//! One GUI connection: handshake, request/response, event forwarding and the
//! three clean shutdown paths (ticket 055, SPEC §18.3.3).
//!
//! The transport is any `AsyncRead + AsyncWrite`, so the exact same code runs
//! on a Windows named pipe and on `tokio::io::duplex` in cross-platform tests.
//! The Windows-specific pieces (client PID/SID/session) enter through
//! [`ClientIdentity`], which the pipe layer fills with real OS data.

use std::fmt;
use std::io;

use async_trait::async_trait;
use net_core::domain::Command;
use net_core::embedded::{CommandResult, SequencedEvent};
use net_core::error::UiError;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader, ReadHalf, WriteHalf};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, info, warn};

use crate::protocol::{
    parse_client_line, read_frame_line, ClientFrame, FrameError, Hello, ServerFrame,
};

/// How long the GUI has to send `hello` after connecting.
pub const HELLO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const FRAME_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &ServerFrame) -> io::Result<()> {
    tokio::time::timeout(FRAME_TIMEOUT, crate::protocol::write_frame(writer, frame))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

async fn next_frame<S: AsyncRead + Unpin>(
    reader: &mut BufReader<S>,
) -> Result<Option<Vec<u8>>, FrameError> {
    reader.fill_buf().await?;
    tokio::time::timeout(FRAME_TIMEOUT, read_frame_line(reader))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// Values the pipe layer expects from the launch arguments and GUI process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeExpectations {
    /// Protocol version this engine speaks.
    pub protocol_version: u32,
    /// Nonce from `--nonce`.
    pub nonce: String,
    /// GUI pid from `--gui-pid`.
    pub gui_pid: u32,
    /// Engine package version reported in `hello_ack`.
    pub engine_version: String,
    /// 32-hex identifier of this engine process.
    pub instance_id: String,
    /// GUI caller's user SID (from the GUI process token).
    pub gui_sid: String,
    /// GUI caller's session id.
    pub gui_session: u32,
}

/// Identity of the process at the other end of the pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentity {
    /// OS process id.
    pub pid: u32,
    /// Token user SID, as an SDDL string.
    pub sid: String,
    /// Token session id.
    pub session: u32,
}

/// How a served connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeEnd {
    /// GUI sent `stop`; the caller must shut the engine down and exit 0.
    Stop,
    /// The GUI closed the pipe; clean up and exit 0.
    Disconnect,
    /// The GUI process exited; clean up and exit 0.
    GuiExit,
    /// The engine stopped unexpectedly (for example sequence exhaustion).
    RuntimeFatal,
}

impl ServeEnd {
    /// Whether this path is a normal, successful stop.
    pub fn is_clean(self) -> bool {
        !matches!(self, Self::RuntimeFatal)
    }
}

/// Handshake or pipe failure. Every variant maps to exit code 13.
#[derive(Debug)]
pub struct SessionError {
    kind: SessionErrorKind,
    detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionErrorKind {
    Io,
    LineTooLong,
    Protocol,
    Handshake,
}

impl SessionError {
    fn handshake(detail: impl Into<String>) -> Self {
        Self {
            kind: SessionErrorKind::Handshake,
            detail: detail.into(),
        }
    }

    fn protocol(detail: impl Into<String>) -> Self {
        Self {
            kind: SessionErrorKind::Protocol,
            detail: detail.into(),
        }
    }

    fn io(detail: impl Into<String>) -> Self {
        Self {
            kind: SessionErrorKind::Io,
            detail: detail.into(),
        }
    }

    /// Stable UI error for logs and (where possible) a `fatal` frame.
    pub fn ui_error(&self) -> UiError {
        let detail = Some(self.detail.clone());
        match self.kind {
            SessionErrorKind::LineTooLong => {
                UiError::new("ipc.line_too_long", "ipc", "管道帧超过 64 KiB 上限", detail)
            }
            SessionErrorKind::Protocol => UiError::new(
                "ipc.protocol_mismatch",
                "ipc",
                "管道协议不匹配或帧格式无效",
                detail,
            ),
            SessionErrorKind::Handshake => {
                UiError::new("ipc.handshake", "ipc", "管道握手校验失败", detail)
            }
            SessionErrorKind::Io => UiError::new("ipc.pipe", "ipc", "管道读写失败", detail),
        }
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.ui_error())
    }
}

impl std::error::Error for SessionError {}

impl From<io::Error> for SessionError {
    fn from(error: io::Error) -> Self {
        Self::io(error.to_string())
    }
}

impl From<FrameError> for SessionError {
    fn from(error: FrameError) -> Self {
        match error {
            FrameError::LineTooLong => Self {
                kind: SessionErrorKind::LineTooLong,
                detail: "frame exceeds 64 KiB".into(),
            },
            FrameError::Io(error) => Self::io(error.to_string()),
            other => Self::protocol(other.to_string()),
        }
    }
}

/// A connected, handshaken pipe.
pub struct Session<S> {
    reader: BufReader<ReadHalf<S>>,
    writer: WriteHalf<S>,
}

/// Complete the `hello`/`hello_ack` exchange.
///
/// `client_identity` is the OS identity of the connected process. It is
/// compared with the launch arguments; a mismatch is a handshake failure.
pub async fn handshake<S, F>(
    stream: S,
    expectations: &HandshakeExpectations,
    client_identity: &ClientIdentity,
    after_hello: F,
) -> Result<Session<S>, SessionError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnOnce() -> Result<(), String>,
{
    let (read_half, write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    let line = tokio::time::timeout(HELLO_TIMEOUT, read_frame_line(&mut reader))
        .await
        .map_err(|_| SessionError::handshake("timed out waiting for hello"))??;
    let Some(line) = line else {
        return Err(SessionError::handshake("pipe closed before hello"));
    };
    let hello = match parse_client_line(&line)? {
        ClientFrame::Hello(hello) => hello,
        _ => return Err(SessionError::handshake("first frame must be hello")),
    };
    validate_hello(&hello, expectations, client_identity)?;
    // The client has now written and we have read its hello. Windows can
    // impersonate it only after that first read (SPEC §18.6.3); the engine
    // captures the caller token here, before acknowledging the handshake.
    after_hello().map_err(SessionError::handshake)?;

    let mut session = Session {
        reader,
        writer: write_half,
    };
    write_frame(
        &mut session.writer,
        &ServerFrame::HelloAck {
            protocol_version: expectations.protocol_version,
            engine_version: expectations.engine_version.clone(),
            instance_id: expectations.instance_id.clone(),
        },
    )
    .await?;
    Ok(session)
}

fn validate_hello(
    hello: &Hello,
    expectations: &HandshakeExpectations,
    client: &ClientIdentity,
) -> Result<(), SessionError> {
    if hello.protocol_version != expectations.protocol_version {
        return Err(SessionError::protocol(format!(
            "hello protocol_version {} != {}",
            hello.protocol_version, expectations.protocol_version
        )));
    }
    if hello.nonce != expectations.nonce {
        return Err(SessionError::handshake("nonce mismatch"));
    }
    if hello.gui_pid != expectations.gui_pid {
        return Err(SessionError::handshake("hello gui_pid mismatch"));
    }
    if client.pid != expectations.gui_pid {
        return Err(SessionError::handshake(format!(
            "pipe client pid {} != {}",
            client.pid, expectations.gui_pid
        )));
    }
    if client.sid != expectations.gui_sid {
        return Err(SessionError::handshake("client SID mismatch"));
    }
    if client.session != expectations.gui_session {
        return Err(SessionError::handshake("client session mismatch"));
    }
    Ok(())
}

/// Receives business commands from the pipe.
#[async_trait]
pub trait SessionHandler: Send + Sync + 'static {
    /// Execute one business command.
    async fn send(&self, command: Command) -> CommandResult;
}

impl<S> Session<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    /// Send a `fatal` frame (best effort) before the caller exits.
    pub async fn send_fatal(&mut self, error: UiError) {
        if let Err(write_error) = write_frame(&mut self.writer, &ServerFrame::Fatal { error }).await
        {
            debug!(error = %write_error, "failed to send fatal frame");
        }
    }

    /// Serve commands and events until stop, disconnect, GUI exit or a fatal
    /// engine condition.
    ///
    /// Only cancel and stop can interrupt a pending command. Protocol 1 has
    /// no request IDs, so even interrupted requests get a response in order.
    /// Forward events already queued at command completion before its reply.
    /// Later events cannot extend this batch. Check controls between writes.
    pub async fn serve<H>(
        self,
        handler: std::sync::Arc<H>,
        mut events: broadcast::Receiver<SequencedEvent>,
        mut gui_exit: watch::Receiver<bool>,
    ) -> Result<ServeEnd, SessionError>
    where
        H: SessionHandler,
    {
        let Session { reader, mut writer } = self;
        let (frame_tx, mut frame_rx) = mpsc::channel(4);
        let reader_task = tokio::spawn(async move {
            let mut reader = reader;
            loop {
                match next_frame(&mut reader).await {
                    Ok(Some(line)) => {
                        let parsed = parse_client_line(&line);
                        let failed = parsed.is_err();
                        if frame_tx.send(parsed).await.is_err() || failed {
                            break;
                        }
                    }
                    Ok(None) => {
                        info!(
                            event = "session_reader_eof",
                            "client closed the pipe; ending the session"
                        );
                        let _ = frame_tx.send(Ok(ClientFrame::Eof)).await;
                        break;
                    }
                    Err(error) => {
                        if frame_error_is_disconnect(&error) {
                            info!(
                                event = "session_reader_eof",
                                error = %error,
                                "client closed the pipe; ending the session"
                            );
                            let _ = frame_tx.send(Ok(ClientFrame::Eof)).await;
                        } else {
                            warn!(
                                event = "session_reader_error",
                                error = %error,
                                "frame read failed; ending the session"
                            );
                            let _ = frame_tx.send(Err(error)).await;
                        }
                        break;
                    }
                }
            }
        });

        let result = run_loop(
            handler,
            &mut events,
            &mut gui_exit,
            &mut frame_rx,
            &mut writer,
        )
        .await;
        info!(event = "session_end", outcome = ?result, "session loop returned");
        reader_task.abort();
        result
    }
}

async fn run_loop<H, W>(
    handler: std::sync::Arc<H>,
    events: &mut broadcast::Receiver<SequencedEvent>,
    gui_exit: &mut watch::Receiver<bool>,
    frames: &mut mpsc::Receiver<Result<ClientFrame, FrameError>>,
    writer: &mut W,
) -> Result<ServeEnd, SessionError>
where
    H: SessionHandler,
    W: AsyncWrite + Unpin,
{
    let mut gui_exit_disabled = false;
    let mut active = None;
    let mut completed = None;
    let mut queued_events = 0usize;
    loop {
        tokio::select! {
            biased;
            changed = gui_exit.changed(), if !gui_exit_disabled => {
                match changed {
                    Ok(()) if *gui_exit.borrow() => return Ok(ServeEnd::GuiExit),
                    Ok(()) => {}
                    Err(_) => gui_exit_disabled = true,
                }
            }
            frame = frames.recv() => {
                if (active.is_some() || completed.is_some())
                    && matches!(&frame, Some(Ok(ClientFrame::Stop | ClientFrame::Request(_))))
                {
                    if let Some(Ok(ClientFrame::Request(request))) = &frame {
                        if !matches!(request.command, Command::CancelPairing { .. }) {
                            return Err(protocol_violation(writer, "overlapping business requests").await);
                        }
                    }
                    drop(active.take());
                    completed = None;
                    queued_events = 0;
                    let interrupted = ServerFrame::Response {
                        ok: false,
                        error: Some(UiError::new("ipc.busy", "ipc", "等待已中断，原操作结果未确认，请刷新状态核对", None)),
                        snapshot: None,
                        invite_candidates: None,
                        event_seq: None,
                    };
                    if write_frame(writer, &interrupted).await.is_err() {
                        return Ok(ServeEnd::Disconnect);
                    }
                }
                match frame {
                    None => return Ok(ServeEnd::Disconnect),
                    Some(Ok(ClientFrame::Eof)) => return Ok(ServeEnd::Disconnect),
                    Some(Ok(ClientFrame::Stop)) => {
                        let response = ServerFrame::Response {
                            ok: true,
                            error: None,
                            snapshot: None,
                            invite_candidates: None,
                            event_seq: None,
                        };
                        if write_frame(writer, &response).await.is_err() {
                            return Ok(ServeEnd::Disconnect);
                        }
                        return Ok(ServeEnd::Stop);
                    }
                    Some(Ok(ClientFrame::Hello(_))) => {
                        return Err(protocol_violation(
                            writer,
                            "hello repeated after the handshake",
                        )
                        .await)
                    }
                    Some(Ok(ClientFrame::Request(request))) => {
                        active = Some(Box::pin(tokio::time::timeout(COMMAND_TIMEOUT, handler.send(request.command))));
                    }
                    Some(Err(FrameError::LineTooLong)) => {
                        return Err(SessionError {
                            kind: SessionErrorKind::LineTooLong,
                            detail: "frame exceeds 64 KiB".into(),
                        })
                    }
                    Some(Err(error)) => {
                        // An I/O failure means the pipe is gone; writing a
                        // fatal frame would only block on a dead handle.
                        if let FrameError::Io(io_error) = &error {
                            return Err(SessionError::io(io_error.to_string()));
                        }
                        return Err(protocol_violation(writer, &error.to_string()).await);
                    }
                }
            }
            result = async { active.as_mut().unwrap().await }, if active.is_some() => {
                active = None;
                let Ok(result) = result else {
                    return Err(SessionError::io("command timed out; outcome unknown"));
                };
                queued_events = events.len();
                completed = Some(response_frame(result));
            }
            _ = std::future::ready(()), if completed.is_some() && queued_events == 0 => {
                let response = completed.take().unwrap();
                if write_frame(writer, &response).await.is_err() {
                    return Ok(ServeEnd::Disconnect);
                }
            }
            event = events.recv() => {
                match event {
                    Ok(event) => {
                        queued_events = queued_events.saturating_sub(1);
                        if write_event(writer, event).await.is_err() {
                            return Ok(ServeEnd::Disconnect);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        queued_events = queued_events.saturating_sub(skipped as usize);
                        warn!(skipped, "event stream lagged; GUI must resnapshot");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        let _ = write_frame(
                            writer,
                            &ServerFrame::Fatal {
                                error: runtime_fatal_error(),
                            },
                        )
                        .await;
                        return Ok(ServeEnd::RuntimeFatal);
                    }
                }
            }
        }
    }
}

fn response_frame(result: CommandResult) -> ServerFrame {
    ServerFrame::Response {
        ok: result.error.is_none(),
        error: result.error,
        snapshot: result.snapshot,
        invite_candidates: result.invite_candidates,
        event_seq: result.event_seq,
    }
}

async fn write_event<W: AsyncWrite + Unpin>(
    writer: &mut W,
    event: SequencedEvent,
) -> io::Result<()> {
    write_frame(
        writer,
        &ServerFrame::Event {
            seq: event.seq,
            event: event.event,
        },
    )
    .await
}

/// True when a frame read failed because the peer closed the pipe.
///
/// Windows named-pipe reads surface a client disconnect as `BrokenPipe`
/// (109), `ERROR_NO_DATA` (232) or `ERROR_PIPE_NOT_CONNECTED` (233) instead of
/// a clean EOF; both forms are the documented disconnect path.
fn frame_error_is_disconnect(error: &FrameError) -> bool {
    match error {
        FrameError::UnexpectedEof => true,
        FrameError::Io(io_error) => {
            matches!(
                io_error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::ConnectionReset
            ) || matches!(io_error.raw_os_error(), Some(109) | Some(232) | Some(233))
        }
        _ => false,
    }
}

async fn protocol_violation<W: AsyncWrite + Unpin>(writer: &mut W, detail: &str) -> SessionError {
    let error = SessionError::protocol(detail);
    let _ = write_frame(
        writer,
        &ServerFrame::Fatal {
            error: error.ui_error(),
        },
    )
    .await;
    error
}

fn runtime_fatal_error() -> UiError {
    UiError::new(
        "engine.runtime_fatal",
        "engine",
        "引擎发生致命错误，已停止",
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::domain::{EngineState, Event};
    use net_core::embedded::Seq;
    use serde_json::Value;
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    const SID: &str = "S-1-5-21-1111-2222-3333-1001";
    const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

    fn expectations() -> HandshakeExpectations {
        HandshakeExpectations {
            protocol_version: 1,
            nonce: NONCE.into(),
            gui_pid: 4242,
            engine_version: "0.1.0".into(),
            instance_id: INSTANCE.into(),
            gui_sid: SID.into(),
            gui_session: 1,
        }
    }

    fn identity() -> ClientIdentity {
        ClientIdentity {
            pid: 4242,
            sid: SID.into(),
            session: 1,
        }
    }

    struct FakeHandler {
        sends: AtomicUsize,
        result: Mutex<CommandResult>,
    }

    #[async_trait]
    impl SessionHandler for FakeHandler {
        async fn send(&self, _command: Command) -> CommandResult {
            self.sends.fetch_add(1, Ordering::SeqCst);
            self.result.lock().expect("lock").clone()
        }
    }

    fn fake(result: CommandResult) -> Arc<FakeHandler> {
        Arc::new(FakeHandler {
            sends: AtomicUsize::new(0),
            result: Mutex::new(result),
        })
    }

    fn empty_result() -> CommandResult {
        CommandResult {
            error: None,
            snapshot: None,
            invite_candidates: None,
            event_seq: None,
        }
    }

    fn hello_line(nonce: &str, pid: u32, version: u32) -> Vec<u8> {
        format!(
            "{{\"type\":\"hello\",\"nonce\":\"{nonce}\",\"gui_pid\":{pid},\"protocol_version\":{version}}}\n"
        )
        .into_bytes()
    }

    struct TestClient {
        reader: BufReader<tokio::io::ReadHalf<DuplexStream>>,
        writer: tokio::io::WriteHalf<DuplexStream>,
    }

    impl TestClient {
        async fn read(&mut self) -> Value {
            let mut line = String::new();
            let read = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                self.reader.read_line(&mut line),
            )
            .await
            .expect("frame timeout")
            .expect("read");
            assert!(read > 0, "unexpected EOF");
            serde_json::from_str(&line).expect("JSON frame")
        }

        async fn write_line(&mut self, line: &[u8]) {
            self.writer.write_all(line).await.expect("write frame");
        }
    }

    struct Server {
        client: TestClient,
        task: tokio::task::JoinHandle<Result<ServeEnd, SessionError>>,
        gui_tx: watch::Sender<bool>,
        event_tx: broadcast::Sender<SequencedEvent>,
    }

    impl Server {
        async fn stop(self) {
            let Server {
                client,
                task,
                gui_tx,
                event_tx,
            } = self;
            // Close every path into the session before awaiting it, otherwise
            // the serve loop can wait forever for one of them.
            drop(client);
            drop(gui_tx);
            drop(event_tx);
            let _ = task.await;
        }
    }

    async fn spawn_server(handler: Arc<impl SessionHandler>) -> Server {
        spawn_with_events(|_| handler).await
    }

    async fn spawn_with_events<H: SessionHandler>(
        make_handler: impl FnOnce(broadcast::Sender<SequencedEvent>) -> Arc<H>,
    ) -> Server {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (gui_tx, gui_rx) = watch::channel(false);
        let (event_tx, event_rx) = broadcast::channel(16);
        let handler = make_handler(event_tx.clone());
        let task = tokio::spawn(async move {
            let session = handshake(server, &expectations(), &identity(), || Ok(())).await?;
            session.serve(handler, event_rx, gui_rx).await
        });
        let (read_half, mut write_half) = tokio::io::split(client);
        write_half
            .write_all(&hello_line(NONCE, 4242, 1))
            .await
            .expect("hello");
        let mut reader = BufReader::new(read_half);
        let mut ack = String::new();
        reader.read_line(&mut ack).await.expect("ack");
        let ack: Value = serde_json::from_str(&ack).expect("ack JSON");
        assert_eq!(ack["type"], "hello_ack");
        assert_eq!(ack["instance_id"], INSTANCE);
        Server {
            client: TestClient {
                reader,
                writer: write_half,
            },
            task,
            gui_tx,
            event_tx,
        }
    }

    #[tokio::test]
    async fn handshake_success_reports_protocol_and_instance_id() {
        let server = spawn_server(fake(empty_result())).await;
        server.stop().await;
    }

    #[tokio::test]
    async fn handshake_rejects_a_wrong_nonce() {
        let (mut client, server) = tokio::io::duplex(1 << 16);
        let task = tokio::spawn(async move {
            handshake(server, &expectations(), &identity(), || Ok(()))
                .await
                .err()
        });
        client
            .write_all(&hello_line("ffffffffffffffffffffffffffffffff", 4242, 1))
            .await
            .expect("hello");
        let error = task.await.expect("task").expect("handshake error");
        assert!(error.to_string().contains("ipc.handshake"), "{error}");
    }

    #[tokio::test]
    async fn handshake_rejects_a_protocol_mismatch() {
        let (mut client, server) = tokio::io::duplex(1 << 16);
        let task = tokio::spawn(async move {
            handshake(server, &expectations(), &identity(), || Ok(()))
                .await
                .err()
        });
        client
            .write_all(&hello_line(NONCE, 4242, 2))
            .await
            .expect("hello");
        let error = task.await.expect("task").expect("handshake error");
        assert!(
            error.to_string().contains("ipc.protocol_mismatch"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn handshake_rejects_a_pid_or_identity_mismatch() {
        let (mut client, server) = tokio::io::duplex(1 << 16);
        let task = tokio::spawn(async move {
            handshake(server, &expectations(), &identity(), || Ok(()))
                .await
                .err()
        });
        client
            .write_all(&hello_line(NONCE, 9999, 1))
            .await
            .expect("hello");
        assert!(task
            .await
            .expect("task")
            .expect("error")
            .to_string()
            .contains("pid"));

        let (mut client, server) = tokio::io::duplex(1 << 16);
        let wrong = ClientIdentity {
            sid: "S-1-5-21-9".into(),
            ..identity()
        };
        let task = tokio::spawn(async move {
            handshake(server, &expectations(), &wrong, || Ok(()))
                .await
                .err()
        });
        client
            .write_all(&hello_line(NONCE, 4242, 1))
            .await
            .expect("hello");
        assert!(task
            .await
            .expect("task")
            .expect("error")
            .to_string()
            .contains("SID"));
    }

    #[tokio::test]
    async fn handshake_rejects_an_oversized_line() {
        let (mut client, server) = tokio::io::duplex(crate::protocol::MAX_LINE_BYTES + 32);
        let task = tokio::spawn(async move {
            handshake(server, &expectations(), &identity(), || Ok(()))
                .await
                .err()
        });
        tokio::spawn(async move {
            let payload = vec![b'x'; crate::protocol::MAX_LINE_BYTES + 1];
            let _ = client.write_all(&payload).await;
        });
        let error = task.await.expect("task").expect("error");
        assert!(error.to_string().contains("ipc.line_too_long"), "{error}");
    }

    #[tokio::test]
    async fn query_status_response_is_a_response_frame_without_events() {
        let handler = fake(CommandResult {
            event_seq: Some(Seq::new(12)),
            ..empty_result()
        });
        let mut server = spawn_server(Arc::clone(&handler)).await;
        server
            .client
            .write_line(b"{\"command\":{\"type\":\"query_status\"}}\n")
            .await;
        let response = server.client.read().await;
        assert_eq!(response["type"], "response");
        assert_eq!(response["ok"], true);
        assert_eq!(response["event_seq"], "12");
        assert!(response.get("events").is_none());
        // `tokio::io::split` halves share the duplex stream, so close both.
        drop(server.client);
        assert_eq!(
            server.task.await.expect("task").expect("serve"),
            ServeEnd::Disconnect
        );
        assert_eq!(handler.sends.load(Ordering::SeqCst), 1);
    }

    struct ReserveHandler(broadcast::Sender<SequencedEvent>);

    #[async_trait]
    impl SessionHandler for ReserveHandler {
        async fn send(&self, command: Command) -> CommandResult {
            assert!(matches!(command, Command::Reserve));
            self.0
                .send(SequencedEvent {
                    seq: Seq::new(1),
                    event: Event::EngineState(EngineState::Running),
                })
                .unwrap();
            self.0
                .send(SequencedEvent {
                    seq: Seq::new(2),
                    event: Event::JoinCredential {
                        inviter: "10.77.0.1".parse().unwrap(),
                        assigned: "10.77.0.2".parse().unwrap(),
                        credential: "p2pjoin1:test".into(),
                    },
                })
                .unwrap();
            CommandResult {
                event_seq: Some(Seq::new(2)),
                ..empty_result()
            }
        }
    }

    #[tokio::test]
    async fn reserve_delivers_join_credential_before_response_in_same_poll() {
        let mut server = spawn_with_events(|events| Arc::new(ReserveHandler(events))).await;
        server
            .client
            .write_line(b"{\"command\":{\"type\":\"reserve\"}}\n")
            .await;
        assert_eq!(server.client.read().await["type"], "event");
        let credential = server.client.read().await;
        assert_eq!(credential["seq"], "2");
        assert!(credential["event"].get("JoinCredential").is_some());
        let response = server.client.read().await;
        assert_eq!(response["type"], "response");
        assert_eq!(response["event_seq"], "2");
        server.stop().await;
    }

    struct Blocked(tokio::sync::Notify);

    #[async_trait]
    impl SessionHandler for Blocked {
        async fn send(&self, command: Command) -> CommandResult {
            match command {
                Command::QueryStatus => {
                    self.0.notify_one();
                    std::future::pending().await
                }
                Command::CancelPairing { .. } => CommandResult {
                    event_seq: Some(Seq::new(9)),
                    ..empty_result()
                },
                _ => panic!("unexpected command"),
            }
        }
    }

    async fn blocked_server() -> Server {
        let handler = Arc::new(Blocked(tokio::sync::Notify::new()));
        let mut server = spawn_server(Arc::clone(&handler)).await;
        server
            .client
            .write_line(b"{\"command\":{\"type\":\"query_status\"}}\n")
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(2), handler.0.notified())
            .await
            .unwrap();
        server
    }

    #[tokio::test]
    async fn cancel_interrupts_blocked_handler_in_reply_order() {
        let mut server = blocked_server().await;
        server
            .client
            .write_line(b"{\"command\":{\"type\":\"cancel_pairing\",\"peer\":\"10.77.0.2\"}}\n")
            .await;
        assert_eq!(server.client.read().await["ok"], false);
        assert_eq!(server.client.read().await["event_seq"], "9");
        server.stop().await;
    }

    #[tokio::test]
    async fn stop_interrupts_blocked_handler_in_reply_order() {
        let mut server = blocked_server().await;
        server.client.write_line(b"{\"type\":\"stop\"}\n").await;
        assert_eq!(server.client.read().await["ok"], false);
        assert_eq!(server.client.read().await["ok"], true);
        assert_eq!(server.task.await.unwrap().unwrap(), ServeEnd::Stop);
    }

    #[tokio::test]
    async fn continuous_events_do_not_starve_cancel_or_stop() {
        let mut server = blocked_server().await;
        let events = server.event_tx.clone();
        let producer = tokio::spawn(async move {
            for sequence in 1.. {
                if events
                    .send(SequencedEvent {
                        seq: Seq::new(sequence),
                        event: Event::EngineState(EngineState::Running),
                    })
                    .is_err()
                {
                    break;
                }
                if sequence % 16 == 0 {
                    tokio::task::yield_now().await;
                }
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            assert_eq!(server.client.read().await["type"], "event");
            server
                .client
                .write_line(b"{\"command\":{\"type\":\"cancel_pairing\",\"peer\":\"10.77.0.2\"}}\n")
                .await;
            for expected in [false, true, true] {
                let reply = loop {
                    let frame = server.client.read().await;
                    if frame["type"] != "event" {
                        break frame;
                    }
                };
                assert_eq!(reply["type"], "response");
                assert_eq!(reply["ok"], expected);
                if reply["event_seq"] == "9" {
                    server.client.write_line(b"{\"type\":\"stop\"}\n").await;
                }
            }
            assert_eq!(server.task.await.unwrap().unwrap(), ServeEnd::Stop);
            producer.await.unwrap();
        })
        .await
        .expect("events starved a control command");
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_handler_has_a_deadline_even_without_an_interrupt() {
        let server = blocked_server().await;
        let end = tokio::time::timeout(std::time::Duration::from_secs(31), server.task)
            .await
            .unwrap()
            .unwrap();
        assert!(end.is_err());
    }

    #[tokio::test]
    async fn disconnect_interrupts_blocked_handler() {
        let server = blocked_server().await;
        drop(server.client);
        let end = tokio::time::timeout(std::time::Duration::from_secs(2), server.task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(end.unwrap(), ServeEnd::Disconnect);
    }

    #[tokio::test]
    async fn stop_is_intercepted_and_not_sent_to_the_engine() {
        let handler = fake(empty_result());
        let mut server = spawn_server(Arc::clone(&handler)).await;
        server.client.write_line(b"{\"type\":\"stop\"}\n").await;
        let response = server.client.read().await;
        assert_eq!(response["type"], "response");
        assert_eq!(response["ok"], true);
        assert_eq!(
            server.task.await.expect("task").expect("serve"),
            ServeEnd::Stop
        );
        assert_eq!(handler.sends.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn events_are_forwarded_with_a_string_seq() {
        let mut server = spawn_server(fake(empty_result())).await;
        server
            .event_tx
            .send(SequencedEvent {
                seq: Seq::new(7),
                event: Event::EngineState(EngineState::Running),
            })
            .expect("event");
        let event = server.client.read().await;
        assert_eq!(event["type"], "event");
        assert_eq!(event["seq"], "7");
        assert_eq!(event["event"]["EngineState"], "running");
        server.stop().await;
    }

    #[tokio::test]
    async fn gui_exit_ends_the_session_cleanly() {
        let server = spawn_server(fake(empty_result())).await;
        server.gui_tx.send(true).expect("gui exit");
        assert_eq!(
            server.task.await.expect("task").expect("serve"),
            ServeEnd::GuiExit
        );
    }

    #[tokio::test]
    async fn client_disconnect_ends_the_session() {
        let server = spawn_server(fake(empty_result())).await;
        let Server { client, task, .. } = server;
        drop(client);
        assert_eq!(
            task.await.expect("task").expect("serve"),
            ServeEnd::Disconnect
        );
    }

    #[tokio::test]
    async fn closed_event_stream_is_a_runtime_fatal() {
        let mut server = spawn_server(fake(empty_result())).await;
        drop(server.event_tx);
        let frame = server.client.read().await;
        assert_eq!(frame["type"], "fatal");
        assert_eq!(frame["error"]["code"], "engine.runtime_fatal");
        assert_eq!(
            server.task.await.expect("task").expect("serve"),
            ServeEnd::RuntimeFatal
        );
    }

    #[tokio::test]
    async fn malformed_frames_get_a_protocol_fatal_and_exit_error() {
        let mut server = spawn_server(fake(empty_result())).await;
        server.client.write_line(b"not json\n").await;
        let frame = server.client.read().await;
        assert_eq!(frame["type"], "fatal");
        assert_eq!(frame["error"]["code"], "ipc.protocol_mismatch");
        let error = server
            .task
            .await
            .expect("task")
            .expect_err("protocol error");
        assert!(error.to_string().contains("ipc.protocol_mismatch"));
    }

    #[tokio::test]
    async fn oversized_request_lines_disconnect_without_a_response() {
        let mut server = spawn_server(fake(empty_result())).await;
        let payload = vec![b'x'; crate::protocol::MAX_LINE_BYTES + 1];
        server.client.write_line(&payload).await;
        let error = server.task.await.expect("task").expect_err("line too long");
        assert!(error.to_string().contains("ipc.line_too_long"));
        let kind = server.client.reader.fill_buf().await;
        assert!(matches!(kind, Ok([]) | Err(_)));
    }

    #[test]
    fn io_errors_are_classified_as_pipe_errors() {
        let error = SessionError::from(io::Error::new(ErrorKind::BrokenPipe, "gone"));
        assert_eq!(error.ui_error().code, "ipc.pipe");
    }
}
