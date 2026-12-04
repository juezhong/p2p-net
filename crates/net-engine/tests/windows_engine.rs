//! Process-level Windows integration for ticket 055.
//!
//! Requires the `test-tun` feature: the engine then accepts the hidden
//! `--mock-tun` (in-memory provider, no Wintun) and `--mock-unelevated`
//! (deterministic exit 10) switches. The CI runner is an elevated
//! administrator, which is exactly the "no interactive UAC" assumption in
//! SPEC §18.11.1.
//!
//! Everything here uses the real `net-engine.exe`, the real named pipe and the
//! real mutex; only the TUN driver and the interactive UAC prompt are mocked.

#![cfg(all(windows, feature = "test-tun"))]

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use net_core::config::render_config;
use net_core::config_init;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

const PROTOCOL: u32 = 1;

struct Fixture {
    root: PathBuf,
    config: PathBuf,
    data_dir: PathBuf,
    log_dir: PathBuf,
    nonce: String,
    pipe: String,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let unique = NEXT.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "p2p-net-engine-it-{tag}-{}-{unique}",
            std::process::id()
        ));
        let data_dir = root.join("data");
        let log_dir = root.join("logs");
        std::fs::create_dir_all(&data_dir).expect("data dir");
        std::fs::create_dir_all(&log_dir).expect("log dir");

        let mut config = config_init::config_for_creator();
        config.tun_name = format!(
            "p2p{:08x}",
            (std::process::id() ^ (unique as u32)) & 0x00ff_ffff
        );
        let config_path = root.join("config.toml");
        std::fs::write(&config_path, render_config(&config).expect("render config"))
            .expect("write config");

        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
            ^ ((std::process::id() as u128) << 32)
            ^ unique as u128;
        let nonce = format!("{seed:032x}");
        let pipe = format!(r"\\.\pipe\p2p-net-{seed:032x}");

        Self {
            root,
            config: config_path,
            data_dir,
            log_dir,
            nonce,
            pipe,
        }
    }

    fn args(&self, gui_pid: u32, mock_tun: bool) -> Vec<String> {
        let mut args = vec![
            "--pipe".to_string(),
            self.pipe.clone(),
            "--nonce".to_string(),
            self.nonce.clone(),
            "--gui-pid".to_string(),
            gui_pid.to_string(),
            "--protocol-version".to_string(),
            PROTOCOL.to_string(),
            "--config".to_string(),
            self.config.to_string_lossy().into_owned(),
            "--data-dir".to_string(),
            self.data_dir.to_string_lossy().into_owned(),
            "--log-dir".to_string(),
            self.log_dir.to_string_lossy().into_owned(),
        ];
        if mock_tun {
            args.push("--mock-tun".to_string());
        }
        args
    }

    fn spawn_engine(&self, gui_pid: u32) -> Child {
        Command::new(env!("CARGO_BIN_EXE_net-engine"))
            .args(self.args(gui_pid, true))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn net-engine")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).ok();
    }
}

struct PipeClient {
    reader: BufReader<ReadHalf<NamedPipeClient>>,
    writer: WriteHalf<NamedPipeClient>,
}

impl PipeClient {
    async fn connect(name: &str) -> io::Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let client = loop {
            match ClientOptions::new()
                .security_qos_flags(windows_sys::Win32::Storage::FileSystem::SECURITY_IMPERSONATION)
                .open(name)
            {
                Ok(client) => break client,
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(231) =>
                {
                    if Instant::now() >= deadline {
                        return Err(error);
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error),
            }
        };
        let (read_half, write_half) = tokio::io::split(client);
        Ok(Self {
            reader: BufReader::new(read_half),
            writer: write_half,
        })
    }

    async fn write_line(&mut self, line: &[u8]) -> io::Result<()> {
        self.writer.write_all(line).await?;
        self.writer.flush().await
    }

    async fn read_frame(&mut self) -> io::Result<Value> {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(10), self.reader.read_line(&mut line))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "frame timeout"))??;
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "pipe closed"));
        }
        serde_json::from_str(&line)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// Read until a non-event frame arrives.
    async fn read_response(&mut self) -> io::Result<Value> {
        loop {
            let frame = self.read_frame().await?;
            match frame["type"].as_str() {
                Some("event") => continue,
                Some("response") | Some("fatal") => return Ok(frame),
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unexpected frame type {other:?}"),
                    ))
                }
            }
        }
    }

    async fn handshake(&mut self, nonce: &str, pid: u32) -> io::Result<Value> {
        let hello = format!(
            "{{\"type\":\"hello\",\"nonce\":\"{nonce}\",\"gui_pid\":{pid},\"protocol_version\":{PROTOCOL}}}\n"
        );
        self.write_line(hello.as_bytes()).await?;
        let ack = self.read_frame().await?;
        assert_eq!(ack["type"], "hello_ack", "hello_ack: {ack}");
        Ok(ack)
    }
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().ok();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(-1)
}

/// Newest engine log tail, for a failing process-level test.
fn log_tail(dir: &Path) -> String {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return format!("<unreadable {}>", dir.display());
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().starts_with("engine-"))
                .unwrap_or(false)
        })
        .collect();
    files.sort();
    match files
        .last()
        .and_then(|path| std::fs::read_to_string(path).ok())
    {
        Some(text) => text
            .lines()
            .rev()
            .take(30)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n"),
        None => format!("<no engine log in {}>", dir.display()),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn engine_serves_a_business_command_and_stops() {
    let fixture = Fixture::new("happy");
    let pid = std::process::id();
    let mut child = fixture.spawn_engine(pid);
    let mut client = PipeClient::connect(&fixture.pipe).await.expect("connect");
    let ack = client
        .handshake(&fixture.nonce, pid)
        .await
        .expect("handshake");
    let instance_id = ack["instance_id"]
        .as_str()
        .expect("instance id")
        .to_string();
    assert_eq!(instance_id.len(), 32);
    assert_eq!(ack["protocol_version"], PROTOCOL);

    client
        .write_line(b"{\"command\":{\"type\":\"query_status\"}}\n")
        .await
        .expect("query status");
    let response = client.read_response().await.expect("response");
    assert_eq!(response["type"], "response", "{response}");
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(
        response["snapshot"]["instance_id"], instance_id,
        "the IPC snapshot id must match hello_ack"
    );
    assert!(
        response.get("events").is_none(),
        "responses must not carry events: {response}"
    );

    client
        .write_line(b"{\"command\":{\"type\":\"query_invite_candidates\"}}\n")
        .await
        .expect("invite candidates");
    let response = client.read_response().await.expect("response");
    if response["ok"] == true {
        assert!(
            response["invite_candidates"].is_array(),
            "candidates: {response}"
        );
    } else {
        // A creator with no reservation/peer has nothing to invite; the
        // documented stable error is a valid answer to the read-only query.
        assert_eq!(
            response["error"]["code"], "config.reservation_store",
            "{response}"
        );
    }

    client
        .write_line(b"{\"type\":\"stop\"}\n")
        .await
        .expect("stop");
    let response = client.read_response().await.expect("stop response");
    assert_eq!(response["type"], "response");
    assert_eq!(response["ok"], true);

    let status = wait_for_exit(&mut child, Duration::from_secs(20))
        .unwrap_or_else(|| panic!("engine did not exit; logs: {}", log_tail(&fixture.log_dir)));
    assert_eq!(exit_code(status), 0, "clean stop exits 0");
    assert!(
        log_file_contains(&fixture.log_dir, "engine_"),
        "engine wrote a log file"
    );
}

/// Helper process for the GUI-exit test: connect, handshake, then exit.
///
/// libtest runs this as a normal test when the env vars are absent.
#[test]
fn gui_helper_connects_and_exits() {
    let Ok(pipe) = std::env::var("P2P_TEST_GUI_HELPER_PIPE") else {
        return;
    };
    let nonce =
        std::env::var("P2P_TEST_GUI_HELPER_NONCE").expect("helper nonce environment variable");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("helper runtime");
    runtime.block_on(async {
        let mut client = PipeClient::connect(&pipe).await.expect("helper connect");
        client
            .handshake(&nonce, std::process::id())
            .await
            .expect("helper handshake");
    });
    // Dropping the client and returning exits this process, which is the
    // GUI-crash signal the engine watches (SPEC §18.2.3).
}

#[tokio::test(flavor = "current_thread")]
async fn gui_exit_cleans_up_and_exits_zero() {
    let fixture = Fixture::new("gui-exit");
    let helper_exe = std::env::current_exe().expect("test executable");
    let mut helper = Command::new(helper_exe)
        .args(["--exact", "gui_helper_connects_and_exits", "--nocapture"])
        .env("P2P_TEST_GUI_HELPER_PIPE", &fixture.pipe)
        .env("P2P_TEST_GUI_HELPER_NONCE", &fixture.nonce)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn GUI helper");

    let mut child = fixture.spawn_engine(helper.id());
    let status = wait_for_exit(&mut child, Duration::from_secs(30))
        .unwrap_or_else(|| panic!("engine did not exit; logs: {}", log_tail(&fixture.log_dir)));
    let _ = helper.wait();
    assert_eq!(exit_code(status), 0, "GUI exit is a clean shutdown");
}

#[tokio::test(flavor = "current_thread")]
async fn a_second_engine_hits_the_instance_mutex() {
    let fixture = Fixture::new("mutex");
    let pid = std::process::id();
    let mut first = fixture.spawn_engine(pid);
    // The mutex is taken before the pipe is created; poll the pipe so the
    // second start races a fully initialized first engine.
    let _client = PipeClient::connect(&fixture.pipe)
        .await
        .expect("first connect");

    let mut second = Command::new(env!("CARGO_BIN_EXE_net-engine"))
        .args(fixture.args(pid, true))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("second engine");
    let status = wait_for_exit(&mut second, Duration::from_secs(15)).expect("second exited");
    assert_eq!(exit_code(status), 12, "mutex conflict exits 12");
    first.kill().ok();
    let _ = first.wait();
}

#[test]
fn a_non_elevated_engine_exits_ten() {
    let fixture = Fixture::new("unelevated");
    let status = Command::new(env!("CARGO_BIN_EXE_net-engine"))
        .args(fixture.args(std::process::id(), true))
        .arg("--mock-unelevated")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run engine");
    assert_eq!(exit_code(status), 10, "non-elevated exits 10");
}

#[test]
fn a_gui_that_exits_before_connecting_is_exit_fifteen() {
    let fixture = Fixture::new("guiexit");
    // A child process stands in for the GUI; the engine only needs a live
    // process handle and its token identity.
    let mut gui = Command::new("cmd.exe")
        .args(["/C", "ping -n 60 127.0.0.1 >NUL"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fake GUI");
    let mut engine = fixture.spawn_engine(gui.id());
    // Give the engine time to open the handle and reach the accept wait.
    std::thread::sleep(Duration::from_millis(800));
    gui.kill().ok();
    let _ = gui.wait();

    let status = wait_for_exit(&mut engine, Duration::from_secs(10)).expect("engine exited");
    assert_eq!(exit_code(status), 15, "GUI exit before connect exits 15");
}

fn log_file_contains(dir: &Path, needle: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.starts_with("engine-") && name.contains(".log") {
            if let Ok(contents) = std::fs::read_to_string(&path) {
                if contents.contains(needle) && !contents.is_empty() {
                    return true;
                }
            }
        }
    }
    false
}
