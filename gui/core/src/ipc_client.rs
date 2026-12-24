//! GUI-side named-pipe client (ticket 058, SPEC §18.3).
//!
//! The transport is any `AsyncRead + AsyncWrite`, so the same driver runs on a
//! Windows named pipe ([`crate::platform::system_pipe_connector`]) and on
//! `tokio::io::duplex` in cross-platform tests.
//!
//! Behaviour enforced here:
//!
//! * `hello` / `hello_ack` with an exact protocol match.
//! * Serial business requests with ordered cancel and stop interrupts.
//! * Events are forwarded on a broadcast channel. A sequence gap is reported
//!   (the GUI re-queries `QueryStatus` rather than replaying), and a changed
//!   `instance_id` resets the baseline.
//! * The 64 KiB line limit and malformed frames surface as stable `UiError`s.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use async_trait::async_trait;
use net_core::domain::Command;
use net_core::embedded::{CommandResult, Seq, SequencedEvent};
use net_core::error::UiError;
use net_core::ipc::{self, Hello, ServerFrame, PIPE_PROTOCOL_VERSION};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader, ReadHalf, WriteHalf};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

/// How long one request may wait for its response.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the GUI waits for `hello_ack` after connecting.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Object-safe async byte stream used for pipes and test duplexes.
pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}

/// A boxed pipe stream.
pub type BoxPipe = Box<dyn AsyncStream>;

/// Opens the client end of the engine's named pipe.
#[async_trait]
pub trait PipeConnector: Send + Sync {
    /// Connect once. The caller retries while the engine is still creating the
    /// pipe.
    async fn connect(&self, pipe_name: &str) -> io::Result<BoxPipe>;
}

/// Values announced by `hello_ack`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeInfo {
    /// Negotiated protocol version (always 1 for this build).
    pub protocol_version: u32,
    /// Engine package version.
    pub engine_version: String,
    /// 32-hex engine process identifier.
    pub instance_id: String,
}

/// Notifications the GUI reacts to while running.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// One sequenced event to render.
    Event(SequencedEvent),
    /// A sequence gap: re-query `QueryStatus` for a new baseline; no replay.
    Gap {
        /// Sequence expected next.
        expected: Seq,
        /// Sequence actually received.
        got: Seq,
    },
    /// A new engine process; reset local baselines and one-time text.
    InstanceChanged {
        /// New `instance_id`.
        instance_id: String,
        /// Snapshot baseline reported with the change.
        event_seq: Seq,
    },
}

/// Why the session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    /// Still connected.
    Open,
    /// `stop` was acknowledged; the process is cleaning up.
    StopAcknowledged,
    /// The pipe closed (engine exited or GUI side dropped the handle).
    Closed,
    /// Engine-sent `fatal` frame.
    Fatal(UiError),
    /// Framing/protocol failure.
    Protocol(UiError),
}

/// A connected, handshaken session.
pub struct ConnectedSession {
    /// Handshake details.
    pub info: HandshakeInfo,
    /// Request/stop control surface.
    pub handle: SessionHandle,
    /// Sequenced events, gaps and instance changes.
    pub events: broadcast::Receiver<SessionEvent>,
    /// End-of-session notification.
    pub end: watch::Receiver<SessionEnd>,
}

/// Cloneable request handle. The driver task lives until all handles drop.
#[derive(Clone)]
pub struct SessionHandle {
    requests: mpsc::Sender<DriverRequest>,
}

impl SessionHandle {
    /// Send a business command or interrupt one with CancelPairing.
    pub async fn request(&self, command: Command) -> Result<CommandResult, UiError> {
        self.submit(Operation::Command(command)).await
    }

    /// Acknowledgement is not proof of process exit or successful cleanup.
    pub async fn stop(&self) -> Result<(), UiError> {
        let result = self.submit(Operation::Stop).await?;
        result.error.map_or(Ok(()), Err)
    }

    async fn submit(&self, operation: Operation) -> Result<CommandResult, UiError> {
        let (reply, response) = oneshot::channel();
        let deadline = tokio::time::Instant::now() + REQUEST_TIMEOUT;
        tokio::time::timeout_at(deadline, async {
            self.requests
                .send(DriverRequest {
                    operation,
                    reply,
                    deadline,
                })
                .await
                .map_err(|_| disconnected())?;
            response.await.map_err(|_| disconnected())?
        })
        .await
        .map_err(|_| timed_out())?
    }
}

fn timed_out() -> UiError {
    UiError::new(
        "ipc.timeout",
        "ipc",
        "引擎响应超时，结果未确认，请恢复引擎后核对状态",
        None,
    )
}

fn disconnected() -> UiError {
    UiError::new(
        "ipc.pipe",
        "ipc",
        "引擎管道已断开，请恢复引擎后核对状态",
        None,
    )
}

enum Operation {
    Command(Command),
    Stop,
}

type Reply = oneshot::Sender<Result<CommandResult, UiError>>;

struct DriverRequest {
    operation: Operation,
    reply: Reply,
    deadline: tokio::time::Instant,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Business,
    Cancel,
    Stop,
}

struct Pending {
    priority: Priority,
    reply: Reply,
    deadline: tokio::time::Instant,
}

/// Connect, write `hello`, validate `hello_ack` and spawn the session driver.
pub async fn connect_and_handshake(
    connector: &dyn PipeConnector,
    pipe_name: &str,
    nonce: &str,
    gui_pid: u32,
) -> Result<ConnectedSession, UiError> {
    let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, connector.connect(pipe_name))
        .await
        .map_err(|_| timed_out())?
        .map_err(|error| {
            UiError::new(
                "ipc.pipe",
                "ipc",
                "无法连接引擎管道",
                Some(error.to_string()),
            )
        })?;
    handshake_stream(stream, nonce, gui_pid).await
}

/// Write `hello` on an already-connected stream, validate `hello_ack` and
/// spawn the session driver.
pub async fn handshake_stream(
    stream: BoxPipe,
    nonce: &str,
    gui_pid: u32,
) -> Result<ConnectedSession, UiError> {
    let (read_half, mut write_half) = tokio::io::split(stream);
    tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        ipc::write_hello(&mut write_half, &Hello::new(nonce, gui_pid)),
    )
    .await
    .map_err(|_| timed_out())?
    .map_err(|error| {
        UiError::new(
            "ipc.pipe",
            "ipc",
            "发送管道握手失败",
            Some(error.to_string()),
        )
    })?;

    let mut reader = BufReader::new(read_half);
    let line =
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, ipc::read_frame_line(&mut reader)).await {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => {
                return Err(UiError::new(
                    "ipc.handshake",
                    "ipc",
                    "引擎在握手前关闭了管道",
                    None,
                ))
            }
            Ok(Err(error)) => return Err(error.ui_error()),
            Err(_) => {
                return Err(UiError::new(
                    "ipc.handshake",
                    "ipc",
                    "等待引擎握手超时",
                    None,
                ))
            }
        };
    let frame = ipc::parse_server_line(&line).map_err(|error| error.ui_error())?;
    let info = match frame {
        ServerFrame::HelloAck {
            protocol_version,
            engine_version,
            instance_id,
        } => {
            if protocol_version != PIPE_PROTOCOL_VERSION {
                return Err(UiError::new(
                    "ipc.protocol_mismatch",
                    "ipc",
                    "引擎管道协议与 GUI 不匹配",
                    Some(format!(
                        "engine {protocol_version} vs gui {PIPE_PROTOCOL_VERSION}"
                    )),
                ));
            }
            HandshakeInfo {
                protocol_version,
                engine_version,
                instance_id,
            }
        }
        ServerFrame::Fatal { error } => return Err(error),
        _ => {
            return Err(UiError::new(
                "ipc.protocol_mismatch",
                "ipc",
                "握手响应不是 hello_ack",
                None,
            ))
        }
    };

    let (requests_tx, requests_rx) = mpsc::channel(4);
    let (events_tx, events_rx) = broadcast::channel(256);
    let (end_tx, end_rx) = watch::channel(SessionEnd::Open);
    let driver_info = info.clone();
    tokio::spawn(drive(
        reader,
        write_half,
        driver_info,
        requests_rx,
        events_tx,
        end_tx,
    ));

    Ok(ConnectedSession {
        info,
        handle: SessionHandle {
            requests: requests_tx,
        },
        events: events_rx,
        end: end_rx,
    })
}

async fn drive(
    mut reader: BufReader<ReadHalf<BoxPipe>>,
    mut writer: WriteHalf<BoxPipe>,
    info: HandshakeInfo,
    mut requests: mpsc::Receiver<DriverRequest>,
    events: broadcast::Sender<SessionEvent>,
    end: watch::Sender<SessionEnd>,
) {
    let mut pending = VecDeque::<Pending>::new();
    let mut last_seq: Option<Seq> = None;
    let mut instance_id = info.instance_id;
    let final_end = 'session: loop {
        let read = async {
            reader.fill_buf().await?;
            tokio::time::timeout(REQUEST_TIMEOUT, ipc::read_frame_line(&mut reader))
                .await
                .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
        };
        tokio::pin!(read);
        let line = loop {
            let deadline = pending.front().map(|request| request.deadline);
            tokio::select! {
                _ = async { tokio::time::sleep_until(deadline.unwrap()).await }, if deadline.is_some() => {
                    fail_pending(&mut pending, timed_out());
                    break 'session SessionEnd::Closed;
                }
                line = &mut read => break line,
                request = requests.recv() => {
                    let Some(request) = request else {
                        break 'session SessionEnd::Closed;
                    };
                    let priority = match request.operation {
                        Operation::Command(Command::CancelPairing { .. }) => Priority::Cancel,
                        Operation::Command(_) => Priority::Business,
                        Operation::Stop => Priority::Stop,
                    };
                    if pending.back().is_some_and(|last| last.priority >= priority) {
                        let _ = request.reply.send(Err(UiError::new("ipc.busy", "ipc", "已有在途请求", None)));
                        continue;
                    }
                    if request.reply.is_closed() {
                        continue;
                    }
                    let write = async {
                        match request.operation {
                            Operation::Command(command) => ipc::write_request(&mut writer, command).await,
                            Operation::Stop => ipc::write_stop(&mut writer).await,
                        }
                    };
                    pending.push_back(Pending { priority, reply: request.reply, deadline: request.deadline });
                    match tokio::time::timeout_at(deadline.unwrap_or(request.deadline), write).await {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => break 'session SessionEnd::Closed,
                        Err(_) => {
                            fail_pending(&mut pending, timed_out());
                            break 'session SessionEnd::Closed;
                        }
                    }
                }
            }
        };
        match line {
            Ok(Some(line)) => {
                let frame = match ipc::parse_server_line(&line) {
                    Ok(frame) => frame,
                    Err(error) => {
                        let ui = error.ui_error();
                        fail_pending(&mut pending, ui.clone());
                        break SessionEnd::Protocol(ui);
                    }
                };
                match frame {
                    ServerFrame::HelloAck { .. } => {
                        let ui = UiError::new(
                            "ipc.protocol_mismatch",
                            "ipc",
                            "握手后重复收到 hello_ack",
                            None,
                        );
                        fail_pending(&mut pending, ui.clone());
                        break SessionEnd::Protocol(ui);
                    }
                    ServerFrame::Event { seq, event } => {
                        match last_seq {
                            None => {
                                last_seq = seq.checked_next();
                                let _ =
                                    events.send(SessionEvent::Event(SequencedEvent { seq, event }));
                            }
                            Some(expected) if seq == expected => {
                                last_seq = seq.checked_next();
                                let _ =
                                    events.send(SessionEvent::Event(SequencedEvent { seq, event }));
                            }
                            Some(expected) if seq < expected => {
                                // Stale duplicate; never replay.
                            }
                            Some(expected) => {
                                last_seq = seq.checked_next();
                                let _ = events.send(SessionEvent::Gap { expected, got: seq });
                                let _ =
                                    events.send(SessionEvent::Event(SequencedEvent { seq, event }));
                            }
                        }
                    }
                    ServerFrame::Response {
                        ok,
                        error,
                        snapshot,
                        invite_candidates,
                        event_seq,
                    } => {
                        let Some(request) = pending.pop_front() else {
                            break SessionEnd::Protocol(UiError::new(
                                "ipc.protocol_mismatch",
                                "ipc",
                                "收到没有对应请求的引擎回复",
                                None,
                            ));
                        };
                        let stopping = request.priority == Priority::Stop;
                        if ok == error.is_some()
                            || (stopping
                                && (snapshot.is_some()
                                    || invite_candidates.is_some()
                                    || event_seq.is_some()))
                        {
                            let ui = UiError::new(
                                "ipc.protocol_mismatch",
                                "ipc",
                                "引擎回复不匹配，操作结果未确认",
                                None,
                            );
                            let _ = request.reply.send(Err(ui.clone()));
                            fail_pending(&mut pending, ui.clone());
                            break SessionEnd::Protocol(ui);
                        }
                        if let Some(snapshot) = snapshot.as_ref() {
                            if snapshot.instance_id != instance_id {
                                instance_id = snapshot.instance_id.clone();
                                let _ = events.send(SessionEvent::InstanceChanged {
                                    instance_id: instance_id.clone(),
                                    event_seq: snapshot.event_seq,
                                });
                                last_seq = snapshot.event_seq.checked_next();
                            } else if last_seq.is_none()
                                || snapshot.event_seq > last_seq.unwrap_or(Seq::ZERO)
                            {
                                last_seq = snapshot.event_seq.checked_next();
                            }
                        }
                        let _ = request.reply.send(Ok(CommandResult {
                            error,
                            snapshot,
                            invite_candidates,
                            event_seq,
                        }));
                        if stopping && ok {
                            break SessionEnd::StopAcknowledged;
                        }
                    }
                    ServerFrame::Fatal { error } => {
                        fail_pending(&mut pending, error.clone());
                        break SessionEnd::Fatal(error);
                    }
                }
            }
            Ok(None) => {
                fail_pending(&mut pending, disconnected());
                break SessionEnd::Closed;
            }
            Err(error) => {
                let ui = error.ui_error();
                fail_pending(&mut pending, ui.clone());
                break SessionEnd::Protocol(ui);
            }
        }
    };
    fail_pending(&mut pending, disconnected());
    let _ = end.send(final_end);
}

fn fail_pending(pending: &mut VecDeque<Pending>, error: UiError) {
    for request in pending.drain(..) {
        let _ = request.reply.send(Err(error.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::domain::{EngineState, Event};
    use net_core::embedded::EngineSnapshot;
    use net_core::ipc::write_frame;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, BufReader as PlainBufReader, DuplexStream};

    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

    struct OnceConnector {
        stream: Mutex<Option<BoxPipe>>,
        attempts: AtomicUsize,
    }

    #[async_trait]
    impl PipeConnector for OnceConnector {
        async fn connect(&self, _pipe: &str) -> io::Result<BoxPipe> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            self.stream
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "already connected"))
        }
    }

    fn connector(stream: DuplexStream) -> Arc<OnceConnector> {
        Arc::new(OnceConnector {
            stream: Mutex::new(Some(Box::new(stream))),
            attempts: AtomicUsize::new(0),
        })
    }

    struct FakeEngine {
        reader: PlainBufReader<tokio::io::ReadHalf<DuplexStream>>,
        writer: tokio::io::WriteHalf<DuplexStream>,
    }

    impl FakeEngine {
        async fn expect_hello(&mut self) {
            let mut line = Vec::new();
            self.reader
                .read_until(b'\n', &mut line)
                .await
                .expect("hello");
            let hello: serde_json::Value =
                serde_json::from_slice(&line[..line.len() - 1]).expect("hello JSON");
            assert_eq!(hello["type"], "hello");
            assert_eq!(hello["nonce"], NONCE);
            assert_eq!(hello["gui_pid"], 4242);
            assert_eq!(hello["protocol_version"], 1);
        }

        async fn ack(&mut self, instance: &str) {
            write_frame(
                &mut self.writer,
                &ServerFrame::HelloAck {
                    protocol_version: 1,
                    engine_version: "0.2.0".into(),
                    instance_id: instance.into(),
                },
            )
            .await
            .expect("ack");
        }

        async fn send(&mut self, frame: ServerFrame) {
            write_frame(&mut self.writer, &frame).await.expect("frame");
        }
    }

    fn snapshot(event_seq: u64, instance: &str) -> EngineSnapshot {
        let status = net_core::actor::StatusSnapshot {
            engine: EngineState::Running,
            peers: Vec::new(),
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: Vec::new(),
            reservation_error: None,
            drop_unknown_address: 0,
            drop_peer_offline: 0,
            drop_invalid: 0,
            introduction: Default::default(),
        };
        EngineSnapshot {
            status,
            event_seq: Seq::new(event_seq),
            instance_id: instance.into(),
        }
    }

    fn split_fixture() -> (DuplexStream, DuplexStream) {
        tokio::io::duplex(1 << 16)
    }

    /// Run the client handshake and the fake engine handshake concurrently.
    async fn handshake_pair(
        client: DuplexStream,
        server: DuplexStream,
    ) -> (ConnectedSession, FakeEngine, Arc<OnceConnector>) {
        let connector = connector(client);
        let server_task = tokio::spawn(async move {
            let (read_half, write_half) = tokio::io::split(server);
            let mut fake = FakeEngine {
                reader: PlainBufReader::new(read_half),
                writer: write_half,
            };
            fake.expect_hello().await;
            fake.ack(INSTANCE).await;
            fake
        });
        let session = connect_and_handshake(connector.as_ref(), "pipe", NONCE, 4242)
            .await
            .expect("handshake");
        let fake = server_task.await.expect("fake server");
        (session, fake, connector)
    }

    async fn interrupt_in_flight(stop: bool) {
        let (client, server) = split_fixture();
        let (session, mut fake, _) = handshake_pair(client, server).await;
        let handle = session.handle.clone();
        let original = tokio::spawn(async move { handle.request(Command::QueryStatus).await });
        let first = ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&first).unwrap()["command"]["type"],
            "query_status"
        );
        let interrupt = async {
            if stop {
                session.handle.stop().await
            } else {
                let result = session
                    .handle
                    .request(Command::CancelPairing {
                        peer: "10.77.0.2".parse().unwrap(),
                    })
                    .await?;
                assert_eq!(result.event_seq, Some(Seq::new(8)));
                Ok(())
            }
        };
        tokio::pin!(interrupt);
        let line = tokio::select! {
            result = &mut interrupt => panic!("interrupt returned before delivery: {result:?}"),
            line = ipc::read_frame_line(&mut fake.reader) => line.unwrap().unwrap(),
            _ = tokio::time::sleep(Duration::from_secs(1)) => panic!("interrupt blocked"),
        };
        let frame: serde_json::Value = serde_json::from_slice(&line).unwrap();
        if stop {
            assert_eq!(frame["type"], "stop");
        } else {
            assert_eq!(frame["command"]["type"], "cancel_pairing");
        }
        for sequence in [7, 8] {
            fake.send(ServerFrame::Response {
                ok: true,
                error: None,
                snapshot: None,
                invite_candidates: None,
                event_seq: if stop && sequence == 8 {
                    None
                } else {
                    Some(Seq::new(sequence))
                },
            })
            .await;
        }
        assert_eq!(
            original.await.unwrap().unwrap().event_seq,
            Some(Seq::new(7))
        );
        interrupt.await.unwrap();
    }

    #[tokio::test]
    async fn cancel_interrupts_in_flight_request() {
        interrupt_in_flight(false).await;
    }

    #[tokio::test]
    async fn stop_interrupts_in_flight_request() {
        interrupt_in_flight(true).await;
    }

    #[tokio::test]
    async fn status_response_cannot_acknowledge_stop() {
        let (client, server) = split_fixture();
        let (mut session, mut fake, _) = handshake_pair(client, server).await;
        let handle = session.handle.clone();
        let stop = tokio::spawn(async move { handle.stop().await });
        ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .unwrap();
        fake.send(ServerFrame::Response {
            ok: true,
            error: None,
            snapshot: Some(snapshot(7, INSTANCE)),
            invite_candidates: None,
            event_seq: Some(Seq::new(7)),
        })
        .await;
        assert_eq!(
            stop.await.unwrap().unwrap_err().code,
            "ipc.protocol_mismatch"
        );
        session.end.changed().await.unwrap();
        assert!(matches!(*session.end.borrow(), SessionEnd::Protocol(_)));
    }

    #[tokio::test]
    async fn rejected_stop_is_not_an_acknowledgement() {
        let (client, server) = split_fixture();
        let (session, mut fake, _) = handshake_pair(client, server).await;
        let handle = session.handle.clone();
        let stop = tokio::spawn(async move { handle.stop().await });
        ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .unwrap();
        fake.send(ServerFrame::Response {
            ok: false,
            error: Some(UiError::new("engine.busy", "engine", "停止未确认", None)),
            snapshot: None,
            invite_candidates: None,
            event_seq: None,
        })
        .await;
        assert_eq!(stop.await.unwrap().unwrap_err().code, "engine.busy");
        assert_ne!(*session.end.borrow(), SessionEnd::StopAcknowledged);
    }

    #[tokio::test(start_paused = true)]
    async fn only_partial_frames_expire_on_an_idle_pipe() {
        use tokio::io::AsyncWriteExt;
        let (client, server) = split_fixture();
        let (mut session, mut fake, _) = handshake_pair(client, server).await;
        assert!(
            tokio::time::timeout(REQUEST_TIMEOUT * 2, session.end.changed())
                .await
                .is_err()
        );
        fake.writer.write_all(b"{").await.unwrap();
        tokio::time::timeout(REQUEST_TIMEOUT * 2, session.end.changed())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(*session.end.borrow(), SessionEnd::StopAcknowledged);
    }

    #[tokio::test]
    async fn broken_pipe_fails_original_and_interrupt_without_ack() {
        let (client, server) = split_fixture();
        let (mut session, mut fake, _) = handshake_pair(client, server).await;
        let handle = session.handle.clone();
        let request = tokio::spawn(async move { handle.request(Command::QueryStatus).await });
        ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .unwrap();
        let handle = session.handle.clone();
        let stop = tokio::spawn(async move { handle.stop().await });
        ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .unwrap();
        drop(fake);
        assert_eq!(request.await.unwrap().unwrap_err().code, "ipc.pipe");
        assert_eq!(stop.await.unwrap().unwrap_err().code, "ipc.pipe");
        session.end.changed().await.unwrap();
        assert_eq!(*session.end.borrow(), SessionEnd::Closed);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_engine_expires_then_new_session_can_reconcile() {
        let (client, server) = split_fixture();
        let (mut session, mut fake, _) = handshake_pair(client, server).await;
        let handle = session.handle.clone();
        let request = tokio::spawn(async move { handle.request(Command::QueryStatus).await });
        ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.handle.stop().await.unwrap_err().code, "ipc.timeout");
        assert_eq!(request.await.unwrap().unwrap_err().code, "ipc.timeout");
        tokio::time::timeout(Duration::from_secs(1), session.end.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*session.end.borrow(), SessionEnd::Closed);
        assert!(ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .is_some());
        assert!(ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .is_none());

        let (client, server) = split_fixture();
        let (new_session, mut recovered, _) = handshake_pair(client, server).await;
        let status =
            tokio::spawn(async move { new_session.handle.request(Command::QueryStatus).await });
        ipc::read_frame_line(&mut recovered.reader)
            .await
            .unwrap()
            .unwrap();
        recovered
            .send(ServerFrame::Response {
                ok: true,
                error: None,
                snapshot: Some(snapshot(11, INSTANCE)),
                invite_candidates: None,
                event_seq: Some(Seq::new(11)),
            })
            .await;
        assert_eq!(
            status.await.unwrap().unwrap().snapshot.unwrap().event_seq,
            Seq::new(11)
        );
    }

    #[tokio::test]
    async fn handshake_request_and_events() {
        let (client, server) = split_fixture();
        let (session, mut fake, connector) = handshake_pair(client, server).await;
        assert_eq!(session.info.protocol_version, 1);
        assert_eq!(session.info.engine_version, "0.2.0");
        assert_eq!(session.info.instance_id, INSTANCE);
        assert_eq!(connector.attempts.load(Ordering::SeqCst), 1);

        let handle = session.handle.clone();
        let request = tokio::spawn(async move {
            handle
                .request(Command::QueryStatus)
                .await
                .expect("query status")
        });
        // Read the request and answer with a snapshot + one event.
        let mut line = Vec::new();
        fake.reader.read_until(b'\n', &mut line).await.unwrap();
        let wire_request: serde_json::Value =
            serde_json::from_slice(&line[..line.len() - 1]).unwrap();
        assert_eq!(wire_request["command"]["type"], "query_status");
        fake.send(ServerFrame::Event {
            seq: Seq::new(4),
            event: Event::EngineState(EngineState::Running),
        })
        .await;
        fake.send(ServerFrame::Response {
            ok: true,
            error: None,
            snapshot: Some(snapshot(3, INSTANCE)),
            invite_candidates: None,
            event_seq: Some(Seq::new(3)),
        })
        .await;
        let result = request.await.unwrap();
        assert!(result.error.is_none());
        assert_eq!(result.snapshot.unwrap().event_seq, Seq::new(3));

        let mut events = session.events;
        match events.recv().await.expect("event") {
            SessionEvent::Event(event) => assert_eq!(event.seq, Seq::new(4)),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn sequence_gap_is_reported_and_instance_change_resets_the_baseline() {
        let (client, server) = split_fixture();
        let (session, mut fake, _connector) = handshake_pair(client, server).await;
        let mut events = session.events;

        // First event establishes the baseline, then a jump is a gap.
        fake.send(ServerFrame::Event {
            seq: Seq::new(2),
            event: Event::EngineState(EngineState::Running),
        })
        .await;
        fake.send(ServerFrame::Event {
            seq: Seq::new(7),
            event: Event::EngineState(EngineState::Stopping),
        })
        .await;
        assert!(matches!(
            events.recv().await.unwrap(),
            SessionEvent::Event(event) if event.seq == Seq::new(2)
        ));
        assert_eq!(
            events.recv().await.unwrap(),
            SessionEvent::Gap {
                expected: Seq::new(3),
                got: Seq::new(7)
            }
        );
        assert!(matches!(
            events.recv().await.unwrap(),
            SessionEvent::Event(event) if event.seq == Seq::new(7)
        ));

        // A response carrying a different instance id resets the baseline and
        // notifies the GUI.
        let handle = session.handle.clone();
        let query = tokio::spawn(async move { handle.request(Command::QueryStatus).await });
        ipc::read_frame_line(&mut fake.reader)
            .await
            .unwrap()
            .unwrap();
        fake.send(ServerFrame::Response {
            ok: true,
            error: None,
            snapshot: Some(snapshot(1, "ffffffffffffffffffffffffffffffff")),
            invite_candidates: None,
            event_seq: None,
        })
        .await;
        query.await.unwrap().unwrap();
        match events.recv().await.unwrap() {
            SessionEvent::InstanceChanged {
                instance_id,
                event_seq,
            } => {
                assert_eq!(instance_id, "ffffffffffffffffffffffffffffffff");
                assert_eq!(event_seq, Seq::new(1));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn fatal_frame_ends_the_session_and_fails_the_pending_request() {
        let (client, server) = split_fixture();
        let (session, mut fake, _connector) = handshake_pair(client, server).await;
        let handle = session.handle.clone();
        let request = tokio::spawn(async move { handle.request(Command::QueryStatus).await });
        let mut line = Vec::new();
        fake.reader.read_until(b'\n', &mut line).await.unwrap();
        fake.send(ServerFrame::Fatal {
            error: UiError::new("tun.permission", "tun", "缺少权限", None),
        })
        .await;
        let error = request.await.unwrap().expect_err("fatal");
        assert_eq!(error.code, "tun.permission");
        assert_eq!(
            session.end.borrow().clone(),
            SessionEnd::Fatal(UiError::new("tun.permission", "tun", "缺少权限", None))
        );
    }

    #[tokio::test]
    async fn stop_writes_the_frame_and_waits_for_acknowledgement() {
        let (client, server) = split_fixture();
        let (session, mut fake, _connector) = handshake_pair(client, server).await;
        let handle = session.handle.clone();
        let stop = tokio::spawn(async move { handle.stop().await });
        let mut line = Vec::new();
        fake.reader.read_until(b'\n', &mut line).await.unwrap();
        let request: serde_json::Value = serde_json::from_slice(&line[..line.len() - 1]).unwrap();
        assert_eq!(request["type"], "stop");
        fake.send(ServerFrame::Response {
            ok: true,
            error: None,
            snapshot: None,
            invite_candidates: None,
            event_seq: None,
        })
        .await;
        stop.await.unwrap().expect("stop acknowledged");
        // The driver ends and drops the pipe.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(*session.end.borrow(), SessionEnd::StopAcknowledged);
    }

    #[tokio::test]
    async fn closed_pipe_fails_pending_requests_and_reports_closed() {
        let (client, server) = split_fixture();
        let (session, fake, _connector) = handshake_pair(client, server).await;
        let handle = session.handle.clone();
        let request = tokio::spawn(async move { handle.request(Command::QueryStatus).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Close both halves of the fake engine so the client sees EOF.
        drop(fake);
        let error = request.await.unwrap().expect_err("pipe closed");
        assert_eq!(error.code, "ipc.pipe");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(*session.end.borrow(), SessionEnd::Closed);
    }

    #[tokio::test]
    async fn mock_engine_drives_the_global_state_machine_to_running_and_back() {
        use crate::engine::{EnginePhase, EngineStateMachine};
        let (client, server) = split_fixture();
        let (session, mut fake, _connector) = handshake_pair(client, server).await;

        let mut machine = EngineStateMachine::new();
        machine.begin_start().expect("start");
        machine.uac_allowed();
        machine.engine_launched(4242);
        machine.hello_ack(
            session.info.engine_version.clone(),
            session.info.instance_id.clone(),
        );
        assert_eq!(machine.view().phase, EnginePhase::Starting);

        let handle = session.handle.clone();
        let request =
            tokio::spawn(
                async move { handle.request(Command::QueryStatus).await.expect("status") },
            );
        let mut line = Vec::new();
        fake.reader.read_until(b'\n', &mut line).await.unwrap();
        fake.send(ServerFrame::Response {
            ok: true,
            error: None,
            snapshot: Some(snapshot(5, INSTANCE)),
            invite_candidates: None,
            event_seq: Some(Seq::new(5)),
        })
        .await;
        let result = request.await.unwrap();
        machine.mark_running(&result.snapshot.expect("snapshot"));
        assert_eq!(machine.view().phase, EnginePhase::Running);

        // Stopping is honest: the state is only `stopped` after the process
        // exit, not when the reply arrives.
        machine.begin_stop().expect("stop");
        assert_eq!(machine.view().phase, EnginePhase::Stopping);
        let handle = session.handle.clone();
        let stop = tokio::spawn(async move { handle.stop().await });
        line.clear();
        fake.reader.read_until(b'\n', &mut line).await.unwrap();
        let stop_frame: serde_json::Value =
            serde_json::from_slice(&line[..line.len() - 1]).unwrap();
        assert_eq!(stop_frame["type"], "stop");
        fake.send(ServerFrame::Response {
            ok: true,
            error: None,
            snapshot: None,
            invite_candidates: None,
            event_seq: None,
        })
        .await;
        stop.await.unwrap().expect("stop ack");
        machine.process_exited(0);
        assert_eq!(machine.view().phase, EnginePhase::Stopped);
    }

    #[test]
    fn protocol_version_and_timeouts_are_the_documented_values() {
        assert_eq!(PIPE_PROTOCOL_VERSION, 1);
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(30));
        assert_eq!(HANDSHAKE_TIMEOUT, Duration::from_secs(5));
    }
}
