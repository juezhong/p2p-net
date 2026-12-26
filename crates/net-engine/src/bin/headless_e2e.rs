//! **TEST HARNESS — NOT A USER-FACING CLI** (ticket 056).
//!
//! `headless-e2e` drives a real `net-engine.exe` over the real named-pipe
//! protocol and the real `net_core::embedded` configuration API. It creates or
//! joins a configuration, performs offline and/or online `reserve`/`reserve
//! ack`, generates the connection INVITE / REPLY, prints peer events, and
//! sends `stop`. It exists so the first Windows ↔ Linux v0.1.0 pairing can be
//! exercised without a GUI.
//!
//! It is hidden behind the `test-tun` feature and is not part of any release
//! artifact. Real acceptance still requires a real Windows 10/11 x64 host, a
//! real Wintun driver and a real Linux v0.1.0 peer; this binary only removes
//! the GUI from the loop.

use std::process::ExitCode;

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!(
        "headless-e2e: this test harness requires Windows \
         (named pipe + Wintun); it is not a Linux or user-facing command"
    );
    ExitCode::from(2)
}

#[cfg(windows)]
fn main() -> ExitCode {
    windows_impl::main()
}

#[cfg(windows)]
mod windows_impl {
    use std::fmt;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command as ProcessCommand, ExitCode, Stdio};
    use std::time::{Duration, Instant};

    use clap::{Parser, ValueEnum};
    use net_core::config::{NetworkConfig, VirtualIp};
    use net_core::domain::{Command, Event, InviteCandidate, PairAction, PairingPrompt};
    use net_core::embedded::EngineSnapshot;
    use net_core::reservation::OfferedReservation;
    use net_engine::harness;
    use net_engine::protocol::{self, ServerMessage, UiErrorView};
    use tokio::io::{AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
    use tokio::sync::mpsc;

    /// How long to wait for the engine's pipe to appear.
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
    /// How long the external-engine mode waits (the user has to pass UAC).
    const ATTACH_TIMEOUT: Duration = Duration::from_secs(180);
    /// How long to wait for a peer to reach `Connected`.
    const PAIR_TIMEOUT: Duration = Duration::from_secs(180);

    #[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
    enum Role {
        /// Create the network (local `.1`) and invite the Linux peer.
        Create,
        /// Join an existing network from a `p2pjoin1:` credential.
        Join,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
    enum ReserveArg {
        /// Reserve and acknowledge through the pure config API before UAC.
        Offline,
        /// Start the engine first, then `Reserve`/`ReserveAck` online.
        Online,
        /// No reservation; invite a peer already in `config.toml`.
        None,
    }

    /// Test-harness command line. Every value is an absolute path or a one-time
    /// pairing text; nothing here is a production interface.
    #[derive(Debug, Parser)]
    #[command(
        name = "headless-e2e",
        about = "TEST HARNESS (ticket 056), not a user-facing CLI"
    )]
    struct Args {
        /// Which side of the first pairing this process plays.
        #[arg(long, value_enum)]
        role: Role,
        /// Absolute `config.toml` path.
        #[arg(long)]
        config: PathBuf,
        /// Absolute data directory (required when spawning an engine).
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Absolute log directory (required when spawning an engine).
        #[arg(long)]
        log_dir: Option<PathBuf>,
        /// `net-engine.exe` path; defaults to a sibling of this harness.
        #[arg(long)]
        engine: Option<PathBuf>,
        /// Attach to an engine the user starts separately (real UAC path).
        #[arg(long)]
        no_spawn: bool,
        /// Pipe name for `--no-spawn` (`\\.\pipe\p2p-net-<32 hex>`).
        #[arg(long)]
        pipe: Option<String>,
        /// 32-hex nonce for `--no-spawn`.
        #[arg(long)]
        nonce: Option<String>,
        /// `p2pjoin1:` credential (join role, first run only).
        #[arg(long)]
        join_credential: Option<String>,
        /// Reservation mode for the create role.
        #[arg(long, value_enum, default_value = "offline")]
        reserve: ReserveArg,
        /// `p2pack1:` receipt; otherwise the harness prompts on stdin.
        #[arg(long)]
        ack_receipt: Option<String>,
        /// Explicit peer address (defaults to the only candidate).
        #[arg(long)]
        peer: Option<String>,
        /// Connection-stage `p2pnet1:` INVITE the creator sent (join role).
        #[arg(long)]
        invite: Option<String>,
        /// Connection-stage `p2pnet1:` REPLY the joiner sent (create role).
        #[arg(long)]
        reply: Option<String>,
        /// Keep printing events this many seconds after `Connected`.
        #[arg(long, default_value_t = 0)]
        duration: u64,
        /// Test only: pass `--mock-tun` to the spawned engine.
        #[arg(long)]
        mock_tun: bool,
        /// Automated smoke: online reserve+ack+invite, no real peer.
        #[arg(long)]
        smoke: bool,
    }

    /// Harness-level failure, printed once and mapped to exit code 3.
    #[derive(Debug)]
    enum HarnessError {
        Message(String),
        Engine(UiErrorView),
    }

    impl fmt::Display for HarnessError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Message(message) => f.write_str(message),
                Self::Engine(error) => write!(f, "{error}"),
            }
        }
    }

    impl From<io::Error> for HarnessError {
        fn from(error: io::Error) -> Self {
            Self::Message(format!("I/O: {error}"))
        }
    }

    impl From<protocol::FrameError> for HarnessError {
        fn from(error: protocol::FrameError) -> Self {
            Self::Message(format!("pipe protocol: {error}"))
        }
    }

    impl From<net_core::error::UiError> for HarnessError {
        fn from(error: net_core::error::UiError) -> Self {
            Self::Message(format!("{error}"))
        }
    }

    type HResult<T> = Result<T, HarnessError>;

    fn message<T>(text: impl Into<String>) -> HResult<T> {
        Err(HarnessError::Message(text.into()))
    }

    pub(super) fn main() -> ExitCode {
        let args = Args::parse();
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                eprintln!("[harness] cannot start the Tokio runtime: {error}");
                return ExitCode::from(3);
            }
        };
        match runtime.block_on(execute(args)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("[harness] error: {error}");
                ExitCode::from(3)
            }
        }
    }

    async fn execute(mut args: Args) -> HResult<()> {
        require_absolute(&args.config, "--config")?;
        let config = match args.role {
            Role::Create => {
                if args.smoke {
                    args.reserve = ReserveArg::Online;
                    args.mock_tun = true;
                }
                harness::ensure_creator_config(&args.config)?
            }
            Role::Join => {
                let credential = args.join_credential.clone().unwrap_or_default();
                if !args.config.exists() && credential.is_empty() {
                    return message(
                        "--join-credential is required when joining for the first time",
                    );
                }
                harness::ensure_joiner_config(&args.config, &credential)?
            }
        };
        print_config(&config);

        // Offline reservation runs before any elevation, exactly like the GUI
        // (SPEC §18.6.5).
        if args.role == Role::Create && args.reserve == ReserveArg::Offline {
            let offered = harness::reserve_offline(&args.config)?;
            print_credential(&offered);
            let receipt =
                choose_receipt(args.ack_receipt.as_deref(), &offered.credential, args.smoke)?;
            if let Some(receipt) = receipt {
                let reservation = harness::acknowledge_offline(&args.config, &receipt)?;
                println!(
                    "[harness] offline reserve ack: {} -> {:?}",
                    reservation.assigned, reservation.state
                );
            }
        }

        let (mut client, child) = connect_engine(&args).await?;
        // The pipe has no separate subscribe frame: holding the connection is
        // the subscription. `QueryStatus` gives the event baseline that later
        // `event` frames build on (SPEC §18.4.3).
        let baseline = client.send_command(&Command::QueryStatus).await?;
        if let Some(snapshot) = baseline.snapshot.as_ref() {
            print_status(snapshot);
        }
        let smoke_peer = if args.role == Role::Create && args.reserve == ReserveArg::Online {
            online_reserve(&mut client, args.ack_receipt.as_deref(), args.smoke).await?
        } else {
            None
        };

        if args.smoke {
            let peer = smoke_peer.ok_or_else(|| {
                HarnessError::Message("smoke requires an acknowledged online reservation".into())
            })?;
            smoke(&mut client, peer).await?;
            stop(&mut client, child).await?;
            return Ok(());
        }

        match args.role {
            Role::Create => create_flow(&mut client, &config, &args).await?,
            Role::Join => join_flow(&mut client, &config, &args).await?,
        }

        let outcome = client.send_command(&Command::QueryStatus).await?;
        if let Some(snapshot) = outcome.snapshot.as_ref() {
            print_status(snapshot);
        }

        if args.duration > 0 {
            println!(
                "[harness] connected; printing events for {} s",
                args.duration
            );
            client
                .drain_events(Duration::from_secs(args.duration))
                .await?;
        }

        stop(&mut client, child).await
    }

    fn require_absolute(path: &Path, flag: &str) -> HResult<()> {
        if path.is_absolute() {
            Ok(())
        } else {
            message(format!(
                "{flag} must be an absolute path: {}",
                path.display()
            ))
        }
    }

    fn print_config(config: &NetworkConfig) {
        println!(
            "[harness] config: local {} on {}/{}, tun {}, mtu {}, {} peer(s)",
            config.virtual_ip,
            config.virtual_ip,
            config.prefix_len,
            config.tun_name,
            config.mtu,
            config.peers.len()
        );
        for peer in &config.peers {
            println!("[harness]   peer {} ({:?})", peer.virtual_ip, peer.label);
        }
    }

    fn print_credential(offered: &OfferedReservation) {
        println!(
            "\n=== JOIN CREDENTIAL for {} (p2pjoin1:, copy once) ===\n{}\n=== END CREDENTIAL ===",
            offered.reservation.assigned, offered.credential
        );
    }

    fn choose_receipt(
        provided: Option<&str>,
        credential: &str,
        smoke: bool,
    ) -> HResult<Option<String>> {
        if let Some(receipt) = provided {
            return Ok(Some(receipt.to_string()));
        }
        if smoke {
            return Ok(Some(harness::synthetic_receipt(credential, [0x56; 8])?));
        }
        let receipt = prompt_line("paste the remote p2pack1: receipt (empty to skip ack)")?;
        if receipt.is_empty() {
            println!("[harness] no receipt supplied; an acked reservation is required for INVITE");
            Ok(None)
        } else {
            Ok(Some(receipt))
        }
    }

    async fn online_reserve(
        client: &mut Client,
        receipt: Option<&str>,
        smoke: bool,
    ) -> HResult<Option<VirtualIp>> {
        let outcome = client.send_command(&Command::Reserve).await?;
        let event = outcome
            .events
            .iter()
            .find_map(harness::join_credential)
            .ok_or_else(|| {
                HarnessError::Message("online Reserve produced no JoinCredential event".into())
            })?;
        let assigned = event.assigned;
        let credential = event.credential.to_string();
        println!(
            "\n=== JOIN CREDENTIAL (p2pjoin1:, copy once) ===\n{credential}\n=== END CREDENTIAL ==="
        );
        let receipt = choose_receipt(receipt, &credential, smoke)?;
        let Some(receipt) = receipt else {
            return Ok(Some(assigned));
        };
        client
            .send_command(&Command::ReserveAck { receipt })
            .await?;
        println!("[harness] online reserve ack accepted");
        client
            .send_command(&Command::CancelPairing { peer: assigned })
            .await?;
        Ok(Some(assigned))
    }

    async fn smoke(client: &mut Client, peer: VirtualIp) -> HResult<()> {
        let outcome = client
            .send_command(&Command::Pair {
                peer,
                action: PairAction::CreateInvite,
            })
            .await?;
        if !outcome.events.iter().any(|event| {
            matches!(
                harness::pairing_prompt(event),
                Some(PairingPrompt::Invite { .. })
            )
        }) {
            return message("smoke: CreateInvite produced no INVITE prompt");
        }
        println!("[harness] smoke passed: reserve -> ack -> invite");
        Ok(())
    }

    async fn create_flow(client: &mut Client, config: &NetworkConfig, args: &Args) -> HResult<()> {
        let peer = pick_peer(client, config, args.peer.as_deref()).await?;
        let outcome = client
            .send_command(&Command::Pair {
                peer,
                action: PairAction::CreateInvite,
            })
            .await?;
        if !outcome.events.iter().any(|event| {
            matches!(
                harness::pairing_prompt(event),
                Some(PairingPrompt::Invite { .. })
            )
        }) {
            return message("CreateInvite produced no INVITE prompt");
        }
        let reply = match args.reply.clone() {
            Some(reply) => reply,
            None => prompt_line(&format!("paste the REPLY from {peer}"))?,
        };
        if reply.is_empty() {
            return message("a REPLY is required to finish pairing");
        }
        client
            .send_command(&Command::Pair {
                peer,
                action: PairAction::SubmitReply { reply },
            })
            .await?;
        client.wait_connected(peer).await
    }

    async fn join_flow(client: &mut Client, config: &NetworkConfig, args: &Args) -> HResult<()> {
        let peer = pick_peer(client, config, args.peer.as_deref()).await?;
        let invite = match args.invite.clone() {
            Some(invite) => invite,
            None => prompt_line(&format!("paste the INVITE from {peer}"))?,
        };
        if invite.is_empty() {
            return message("an INVITE is required to join");
        }
        let outcome = client
            .send_command(&Command::Pair {
                peer,
                action: PairAction::JoinInvite { invite },
            })
            .await?;
        if !outcome.events.iter().any(|event| {
            matches!(
                harness::pairing_prompt(event),
                Some(PairingPrompt::Reply { .. })
            )
        }) {
            return message("JoinInvite produced no REPLY prompt");
        }
        client.wait_connected(peer).await
    }

    async fn pick_peer(
        client: &mut Client,
        config: &NetworkConfig,
        requested: Option<&str>,
    ) -> HResult<net_core::config::VirtualIp> {
        if let Some(text) = requested {
            return text
                .parse()
                .map_err(|_| HarnessError::Message(format!("--peer is not a virtual IP: {text}")));
        }
        let outcome = client.send_command(&Command::QueryInviteCandidates).await;
        match outcome {
            Ok(outcome) => {
                if let Some(candidate) = outcome
                    .invite_candidates
                    .as_ref()
                    .and_then(|candidates| candidates.first())
                {
                    return Ok(candidate.peer);
                }
            }
            // An empty candidate set is an actionable engine error; a joined
            // node still has the creator in its configured peer table.
            Err(error) if config.peers.is_empty() => return Err(error),
            Err(_) => {}
        }
        if let Some(peer) = config.peers.first() {
            return Ok(peer.virtual_ip);
        }
        message("no invite candidate; reserve and acknowledge an address first")
    }

    fn print_status(snapshot: &EngineSnapshot) {
        println!(
            "[harness] status: engine={}, event_seq={}, instance={}",
            snapshot.status.engine.as_str(),
            snapshot.event_seq,
            snapshot.instance_id
        );
        for peer in &snapshot.status.peers {
            println!(
                "[harness]   peer {} {:?} rtt={:?} sent={} recv={}",
                peer.peer,
                peer.state,
                peer.rtt_ms,
                peer.stats.sent_packets,
                peer.stats.received_packets
            );
        }
    }

    fn prompt_line(label: &str) -> HResult<String> {
        println!("[harness] {label}:");
        let mut line = String::new();
        let read = io::stdin().read_line(&mut line)?;
        if read == 0 {
            return message("stdin closed before a value was supplied");
        }
        Ok(line.trim().to_string())
    }

    // ------------------------------------------------------------------
    // Engine process and pipe client
    // ------------------------------------------------------------------

    async fn connect_engine(args: &Args) -> HResult<(Client, Option<Child>)> {
        if args.no_spawn {
            let pipe = args
                .pipe
                .clone()
                .ok_or_else(|| HarnessError::Message("--no-spawn requires --pipe".into()))?;
            let nonce = args
                .nonce
                .clone()
                .ok_or_else(|| HarnessError::Message("--no-spawn requires --nonce".into()))?;
            println!(
                "[harness] pid={} — start net-engine.exe with --gui-pid {} --pipe '{}' --nonce {} \
                 (elevated; the harness waits up to {} s)",
                std::process::id(),
                std::process::id(),
                pipe,
                nonce,
                ATTACH_TIMEOUT.as_secs()
            );
            let pipe = connect_pipe(&pipe, ATTACH_TIMEOUT).await?;
            let client = Client::handshake(pipe, &nonce).await?;
            return Ok((client, None));
        }

        let data_dir = args.data_dir.as_ref().ok_or_else(|| {
            HarnessError::Message("--data-dir is required when spawning an engine".into())
        })?;
        let log_dir = args.log_dir.as_ref().ok_or_else(|| {
            HarnessError::Message("--log-dir is required when spawning an engine".into())
        })?;
        require_absolute(data_dir, "--data-dir")?;
        require_absolute(log_dir, "--log-dir")?;

        // The engine rejects missing absolute directories (preflight). The
        // harness owns setup for its own temp tree; re-running is idempotent.
        let io_error = |path: &std::path::Path, error: std::io::Error| {
            HarnessError::Message(format!("create {}: {error}", path.display()))
        };
        std::fs::create_dir_all(data_dir).map_err(|error| io_error(data_dir, error))?;
        std::fs::create_dir_all(log_dir).map_err(|error| io_error(log_dir, error))?;
        if let Some(parent) = args.config.parent() {
            std::fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }

        let nonce = net_engine::platform::windows::random_instance_id()
            .map_err(|error| HarnessError::Message(format!("nonce generation: {error}")))?;
        let pipe = format!(r"\\.\pipe\p2p-net-{nonce}");
        let engine = resolve_engine(args.engine.as_deref())?;
        let mut command = ProcessCommand::new(&engine);
        command
            .arg("--pipe")
            .arg(&pipe)
            .arg("--nonce")
            .arg(&nonce)
            .arg("--gui-pid")
            .arg(std::process::id().to_string())
            .arg("--protocol-version")
            .arg(protocol_version().to_string())
            .arg("--config")
            .arg(&args.config)
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--log-dir")
            .arg(log_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        if args.mock_tun {
            command.arg("--mock-tun");
        }
        println!(
            "[harness] spawning {} (pid={}, pipe {})",
            engine.display(),
            std::process::id(),
            pipe
        );
        let mut child = command.spawn().map_err(|error| {
            HarnessError::Message(format!("spawn {}: {error}", engine.display()))
        })?;
        let pipe = connect_pipe(&pipe, CONNECT_TIMEOUT).await?;
        let client = match Client::handshake(pipe, &nonce).await {
            Ok(client) => client,
            Err(error) => {
                eprintln!("[harness] handshake failed: {error}");
                print_engine_log(log_dir);
                eprintln!("[harness] engine status: {:?}", child.try_wait());
                let _ = child.kill();
                return Err(error);
            }
        };
        Ok((client, Some(child)))
    }

    fn protocol_version() -> u32 {
        net_engine::PIPE_PROTOCOL_VERSION
    }

    fn resolve_engine(explicit: Option<&Path>) -> HResult<PathBuf> {
        if let Some(path) = explicit {
            return Ok(path.to_path_buf());
        }
        let exe = std::env::current_exe()
            .map_err(|error| HarnessError::Message(format!("current_exe: {error}")))?;
        let dir = exe
            .parent()
            .ok_or_else(|| HarnessError::Message("harness executable has no directory".into()))?;
        let sibling = dir.join("net-engine.exe");
        if sibling.exists() {
            return Ok(sibling);
        }
        if let Some(parent) = dir.parent() {
            let candidate = parent.join("net-engine.exe");
            if candidate.exists() {
                return Ok(candidate);
            }
        }
        message(format!(
            "cannot find net-engine.exe next to {}; pass --engine <absolute path>",
            exe.display()
        ))
    }

    async fn connect_pipe(name: &str, timeout: Duration) -> HResult<NamedPipeClient> {
        use windows_sys::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
        let deadline = Instant::now() + timeout;
        loop {
            match ClientOptions::new()
                .security_qos_flags(SECURITY_IMPERSONATION)
                .open(name)
            {
                Ok(client) => return Ok(client),
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(231) =>
                {
                    if Instant::now() >= deadline {
                        return message(format!(
                            "engine pipe {name} did not appear within {} s: {error}",
                            timeout.as_secs()
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => {
                    return message(format!("cannot open engine pipe {name}: {error}"));
                }
            }
        }
    }

    #[allow(clippy::large_enum_variant)] // a handful of decoded frames per run
    enum Incoming {
        Message(ServerMessage),
        Protocol(String),
        Closed,
    }

    struct CommandOutcome {
        snapshot: Option<EngineSnapshot>,
        invite_candidates: Option<Vec<InviteCandidate>>,
        events: Vec<Event>,
    }

    struct Client {
        writer: tokio::io::WriteHalf<NamedPipeClient>,
        incoming: mpsc::Receiver<Incoming>,
    }

    impl Client {
        async fn handshake(pipe: NamedPipeClient, nonce: &str) -> HResult<Self> {
            let (read_half, mut writer) = tokio::io::split(pipe);
            let hello = protocol::encode_hello(nonce, std::process::id(), protocol_version());
            writer.write_all(hello.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;

            let mut reader = BufReader::new(read_half);
            let line =
                tokio::time::timeout(CONNECT_TIMEOUT, protocol::read_frame_line(&mut reader))
                    .await
                    .map_err(|_| {
                        HarnessError::Message("timed out waiting for hello_ack".into())
                    })??;
            let Some(line) = line else {
                return message("engine closed the pipe before hello_ack");
            };
            match protocol::parse_server_message(&line)? {
                ServerMessage::HelloAck {
                    protocol_version,
                    engine_version,
                    instance_id,
                } => {
                    if protocol_version != self::protocol_version() {
                        return message(format!(
                            "protocol mismatch: engine speaks {protocol_version}, harness speaks {}",
                            self::protocol_version()
                        ));
                    }
                    println!(
                        "[harness] hello_ack: engine {engine_version}, protocol {protocol_version}, instance {instance_id}"
                    );
                }
                other => {
                    return message(format!("expected hello_ack, got {other:?}"));
                }
            }

            let (tx, rx) = mpsc::channel(64);
            tokio::spawn(async move {
                loop {
                    match protocol::read_frame_line(&mut reader).await {
                        Ok(Some(line)) => match protocol::parse_server_message(&line) {
                            Ok(message) => {
                                if tx.send(Incoming::Message(message)).await.is_err() {
                                    break;
                                }
                            }
                            Err(error) => {
                                let _ = tx.send(Incoming::Protocol(error.to_string())).await;
                                break;
                            }
                        },
                        Ok(None) => {
                            let _ = tx.send(Incoming::Closed).await;
                            break;
                        }
                        Err(error) => {
                            let _ = tx.send(Incoming::Protocol(error.to_string())).await;
                            break;
                        }
                    }
                }
            });
            Ok(Self {
                writer,
                incoming: rx,
            })
        }

        async fn send_command(&mut self, command: &Command) -> HResult<CommandOutcome> {
            let line = protocol::encode_command(command)?;
            self.writer.write_all(line.as_bytes()).await?;
            self.writer.write_all(b"\n").await?;
            self.writer.flush().await?;
            self.await_response().await
        }

        async fn await_response(&mut self) -> HResult<CommandOutcome> {
            let mut events = Vec::new();
            loop {
                match self.incoming.recv().await {
                    Some(Incoming::Message(ServerMessage::Event { event, .. })) => {
                        show_event(&event);
                        events.push(event);
                    }
                    Some(Incoming::Message(ServerMessage::Response {
                        ok,
                        error,
                        snapshot,
                        invite_candidates,
                        event_seq: _,
                    })) => {
                        if let Some(error) = error {
                            return Err(HarnessError::Engine(error));
                        }
                        if !ok {
                            return message("engine returned ok=false without an error");
                        }
                        return Ok(CommandOutcome {
                            snapshot,
                            invite_candidates,
                            events,
                        });
                    }
                    Some(Incoming::Message(ServerMessage::Fatal { error })) => {
                        return Err(HarnessError::Engine(error));
                    }
                    Some(Incoming::Message(ServerMessage::HelloAck { .. })) => {
                        return message("unexpected hello_ack after the handshake");
                    }
                    Some(Incoming::Protocol(error)) => return message(error),
                    Some(Incoming::Closed) | None => {
                        return message("engine closed the pipe before responding");
                    }
                }
            }
        }

        async fn wait_connected(&mut self, peer: net_core::config::VirtualIp) -> HResult<()> {
            let deadline = Instant::now() + PAIR_TIMEOUT;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return message(format!("timed out waiting for {peer} to connect"));
                }
                let incoming = tokio::time::timeout(remaining, self.incoming.recv())
                    .await
                    .map_err(|_| {
                        HarnessError::Message(format!("timed out waiting for {peer} to connect"))
                    })?;
                match incoming {
                    Some(Incoming::Message(ServerMessage::Event { event, .. })) => {
                        show_event(&event);
                        if harness::connected_peer(&event) == Some(peer) {
                            println!("[harness] {peer} connected");
                            return Ok(());
                        }
                        if harness::failed_peer(&event) == Some(peer) {
                            return message(format!("{peer} failed to pair"));
                        }
                    }
                    Some(Incoming::Message(ServerMessage::Response { .. })) => continue,
                    Some(Incoming::Message(ServerMessage::Fatal { error })) => {
                        return Err(HarnessError::Engine(error));
                    }
                    Some(Incoming::Message(ServerMessage::HelloAck { .. })) => continue,
                    Some(Incoming::Protocol(error)) => return message(error),
                    Some(Incoming::Closed) | None => {
                        return message("engine closed the pipe before the peer connected");
                    }
                }
            }
        }

        async fn drain_events(&mut self, duration: Duration) -> HResult<()> {
            let deadline = Instant::now() + duration;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(());
                }
                match tokio::time::timeout(remaining, self.incoming.recv()).await {
                    Ok(Some(Incoming::Message(ServerMessage::Event { event, .. }))) => {
                        show_event(&event);
                    }
                    Ok(Some(Incoming::Message(ServerMessage::Response { .. }))) => {}
                    Ok(Some(Incoming::Message(ServerMessage::Fatal { error }))) => {
                        return Err(HarnessError::Engine(error));
                    }
                    Ok(Some(Incoming::Message(ServerMessage::HelloAck { .. }))) => {}
                    Ok(Some(Incoming::Protocol(error))) => return message(error),
                    Ok(Some(Incoming::Closed)) | Ok(None) => return Ok(()),
                    Err(_) => return Ok(()),
                }
            }
        }

        /// Send `stop`, read its response, then let the pipe close.
        async fn stop(&mut self) -> HResult<()> {
            self.writer
                .write_all(protocol::STOP_FRAME.as_bytes())
                .await?;
            self.writer.flush().await?;
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return message("engine did not answer stop within 15 s");
                }
                match tokio::time::timeout(remaining, self.incoming.recv()).await {
                    Ok(Some(Incoming::Message(ServerMessage::Event { event, .. }))) => {
                        show_event(&event);
                    }
                    Ok(Some(Incoming::Message(ServerMessage::Response { .. }))) => return Ok(()),
                    Ok(Some(Incoming::Message(ServerMessage::Fatal { error }))) => {
                        return Err(HarnessError::Engine(error));
                    }
                    Ok(Some(Incoming::Message(ServerMessage::HelloAck { .. }))) => {}
                    Ok(Some(Incoming::Protocol(error))) => return message(error),
                    Ok(Some(Incoming::Closed)) | Ok(None) => return Ok(()),
                    Err(_) => return message("engine did not answer stop within 15 s"),
                }
            }
        }
    }

    async fn stop(client: &mut Client, child: Option<Child>) -> HResult<()> {
        client.stop().await?;
        if let Some(mut child) = child {
            let status = tokio::task::spawn_blocking(move || {
                wait_child(&mut child, Duration::from_secs(30))
            })
            .await
            .map_err(|error| HarnessError::Message(format!("wait task: {error}")))??;
            println!(
                "[harness] engine exited with {}",
                status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "<signal>".to_string())
            );
            if !status.success() {
                return message(format!("engine exited with {status}"));
            }
        }
        println!("[harness] stopped");
        Ok(())
    }

    /// Wait for the engine to exit, killing it only after `timeout`.
    fn wait_child(child: &mut Child, timeout: Duration) -> HResult<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return message(format!(
                    "engine did not exit within {} s after stop",
                    timeout.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn show_event(event: &Event) {
        match event {
            Event::EngineState(state) => println!("[event] engine={}", state.as_str()),
            Event::PeerState { peer, state } => println!("[event] peer {peer} {state:?}"),
            Event::JoinCredential {
                inviter,
                assigned,
                credential,
            } => println!(
                "[event] credential from {inviter} for {assigned}: {credential}"
            ),
            Event::PairingPrompt(prompt) => print_prompt(prompt),
            Event::ReservationState {
                inviter,
                assigned,
                state,
                owner,
                persisted,
            } => println!(
                "[event] reservation {assigned} from {inviter}: {state:?} owner={owner} persisted={persisted}"
            ),
            Event::ReservationConflict {
                assigned,
                inviter,
                winner,
                local_lost,
            } => println!(
                "[event] reservation conflict {assigned}: winner {winner}, loser {inviter}, local_lost={local_lost}"
            ),
            Event::PeerLeft { peer, reason } => {
                println!("[event] peer {peer} left ({})", reason.as_str())
            }
            Event::PeerFailure { peer, error } => {
                println!("[event] peer {peer} failed: {error}")
            }
            Event::LinkStats { peer, stats } => println!(
                "[event] link {peer}: rtt={:?} sent={} recv={} drop_full={} drop_invalid={}",
                stats.rtt_ms,
                stats.sent_packets,
                stats.received_packets,
                stats.drop_queue_full,
                stats.drop_invalid
            ),
            Event::IntroductionStarted {
                peer, introducer, ..
            } => println!("[event] introduction {peer} via {introducer} started"),
            Event::IntroductionSucceeded {
                peer, introducer, ..
            } => println!("[event] introduction {peer} via {introducer} succeeded"),
            Event::IntroductionFailed {
                peer,
                introducer,
                error,
                ..
            } => println!("[event] introduction {peer} via {introducer} failed: {error}"),
            Event::Error(error) => println!("[event] error: {error}"),
            Event::Log(record) => println!("[log] {} {}", record.level, record.message),
        }
    }

    fn print_prompt(prompt: &PairingPrompt) {
        match prompt {
            PairingPrompt::Invite { peer, text } => println!(
                "\n=== CONNECTION INVITE for {peer} (p2pnet1:, copy once) ===\n{text}\n=== END INVITE ==="
            ),
            PairingPrompt::Reply { peer, text } => println!(
                "\n=== CONNECTION REPLY for {peer} (p2pnet1:, copy once) ===\n{text}\n=== END REPLY ==="
            ),
            PairingPrompt::ComparisonCode { peer, code } => {
                println!("\n[harness] comparison code for {peer}: {code} (auto-confirmed)")
            }
        }
    }

    /// Surface the engine's own log when the handshake fails, so a Windows CI
    /// failure names the engine-side error instead of only "pipe closed".
    fn print_engine_log(dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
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
        if let Some(path) = files.last() {
            if let Ok(text) = std::fs::read_to_string(path) {
                eprintln!("[harness] engine log tail ({}):", path.display());
                for line in text
                    .lines()
                    .rev()
                    .take(25)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                {
                    eprintln!("  {line}");
                }
            }
        }
    }
}
