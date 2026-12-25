//! Client side of the local control socket (`pair` and `status`, SPEC §11).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use net_core::actor::{PeerStatus, ReservationStatus, StatusSnapshot};
use net_core::config::VirtualIp;
use net_core::control::{
    default_socket_path, ControlRequest, ControlResponse, MAX_CONTROL_LINE_BYTES,
};
use net_core::domain::{Command, Event, PairAction, PairingPrompt, SessionState};
use net_core::error::{NetError, TransportError};
use net_core::reservation::{ReservationState, ReserveMode};

use crate::labels::{
    engine_state_zh, going_away_state_text_zh, reservation_line_zh, reservation_state_zh,
    session_state_zh,
};

/// Message used whenever the control socket cannot be reached (SPEC §11).
const RUN_FIRST: &str = "先运行 p2p-net run";

/// Connection-stage instruction printed right after an INVITE is generated.
///
/// Ticket 036/037: connection-stage output must not mention config-stage
/// material (short credential, `config init`, `reserve`).
pub(crate) const INVITE_NEXT_STEP: &str =
    "把上面的 INVITE 发给对方，让对方启动引擎后运行 `join` 粘贴。";

/// Header that clearly separates the connection-stage INVITE from the
/// config-stage acknowledgement in `reserve ack` (ticket 037).
pub(crate) const RESERVE_ACK_CONNECTION_HEADER: &str = "连接阶段（与上面的配置阶段分开）：";

/// Client-side control-socket failure, shared with `doctor`.
pub(crate) enum ClientError {
    /// The socket is missing or cannot be reached (SPEC §11).
    Unavailable(String),
    /// The daemon replied with something that is not a control response.
    Protocol(String),
}

/// Send one pairing step to the running engine.
///
/// `<target>` is a virtual IP or a local unique display name. IP parsing wins;
/// a name is resolved against the engine's live status snapshot (ticket 041).
pub fn pair(target: &str, action: PairAction) -> ExitCode {
    let peer = match resolve_target_or_exit(target) {
        Ok(peer) => peer,
        Err(code) => return code,
    };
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
                            eprintln!("status: 无法序列化状态快照: {error}");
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
///
/// A single target may be a virtual IP or a local unique display name.
pub fn disconnect(peer: Option<String>, all: bool) -> ExitCode {
    let command = match (all, peer) {
        (true, _) => Command::DisconnectAll,
        (false, Some(target)) => match resolve_target_or_exit(&target) {
            Ok(peer) => Command::Disconnect { peer },
            Err(code) => return code,
        },
        (false, None) => {
            eprintln!("disconnect: 必须且只能指定 <PEER_IP|名称> 或 --all 之一");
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

/// Resolve `<IP|名称>` against the engine's live snapshot.
///
/// Shared by the subcommands here and the interactive menu. IP parsing is a
/// pure local check; only a name needs the engine round trip. Resolution never
/// reads the CLI's startup config (ticket 041/042).
pub(crate) fn resolve_target(target: &str) -> Result<VirtualIp, String> {
    if let Some(peer) = crate::names::parse_virtual_ip(target) {
        return Ok(peer);
    }
    let response = send(Command::QueryStatus).map_err(client_error_message)?;
    if let Some(error) = &response.error {
        return Err(format!("引擎返回错误：{error}"));
    }
    let snapshot = response
        .status
        .as_ref()
        .ok_or_else(|| "引擎没有返回状态快照".to_string())?;
    crate::names::resolve_peer_target(snapshot, target)
}

fn client_error_message(error: ClientError) -> String {
    match error {
        ClientError::Unavailable(detail) => format!("{RUN_FIRST} ({detail})"),
        ClientError::Protocol(detail) => format!("控制协议错误: {detail}"),
    }
}

/// Map a shared resolution failure to the subcommand exit code.
fn resolve_target_or_exit(target: &str) -> Result<VirtualIp, ExitCode> {
    resolve_target(target).map_err(|message| {
        eprintln!("{message}");
        if message.starts_with(RUN_FIRST) {
            ExitCode::from(3)
        } else if message.starts_with("控制协议错误") {
            ExitCode::from(7)
        } else {
            ExitCode::from(2)
        }
    })
}

/// `peers rename <IP|名称> <新名称>` / `... --clear`: persist a local alias.
pub fn rename_peer(target: &str, label: Option<String>) -> ExitCode {
    let peer = match resolve_target_or_exit(target) {
        Ok(peer) => peer,
        Err(code) => return code,
    };
    let requested = label.clone();
    match send(Command::RenamePeer { peer, label }) {
        Ok(response) => {
            if let Some(error) = &response.error {
                eprintln!("{}: {error}", error.category());
                return exit_code(error);
            }
            print_rename_outcome(peer, requested.as_deref());
            ExitCode::SUCCESS
        }
        Err(error) => report_client_error(error),
    }
}

/// Human text for a successful `peers rename`, shared by the subcommand and
/// the interactive menu so both report the same sanitized name.
pub(crate) fn rename_outcome_text(peer: VirtualIp, requested: Option<&str>) -> String {
    match requested {
        Some(raw) => {
            let name =
                net_core::sys::sanitize_display_name(raw).unwrap_or_else(|| raw.trim().to_string());
            format!("peer {peer}: 本机名称已设为 {name}（仅本机显示，不是身份）")
        }
        None => format!("peer {peer}: 已清除本机名称；对端下一次 roster 可能重新填入 hostname"),
    }
}

pub(crate) fn print_rename_outcome(peer: VirtualIp, requested: Option<&str>) {
    println!("{}", rename_outcome_text(peer, requested));
}

/// `reserve` / `reserve new`: allocate an address, print only the short
/// credential and the joiner's `config init` steps (tickets 033/036). This is
/// the config stage, not the connection-stage SDK `invite`.
///
/// The bare-`reserve` guard lives in `net-core` (`ReserveMode::Bare`): the
/// engine or offline config stage returns the authoritative refusal, and this
/// client only renders it (ticket 036/035).
pub fn reserve(mode: ReserveMode) -> ExitCode {
    let command = match mode {
        ReserveMode::Bare => Command::Reserve,
        ReserveMode::New => Command::ReserveNew,
        ReserveMode::At(peer) => Command::ReserveAt { peer },
    };
    match send(command) {
        Ok(response) => {
            if let Some(error) = &response.error {
                eprintln!("{}: {error}", error.category());
                return exit_code(error);
            }
            for event in &response.events {
                if let Event::JoinCredential { credential, .. } = event {
                    print_join_credential(credential);
                } else {
                    print_reservation_event(event);
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => report_client_error(error),
    }
}

/// `reserve list`: list the engine's active reservations.
pub fn reserve_list() -> ExitCode {
    match send(Command::QueryStatus) {
        Ok(response) => match snapshot_or_error(&response) {
            Ok(snapshot) => {
                print!("{}", reservations_report(snapshot));
                ExitCode::SUCCESS
            }
            Err(code) => code,
        },
        Err(error) => report_client_error(error),
    }
}

/// Render active reservations for `reserve list` and the bare-`reserve` guard.
///
/// Uses the shared line renderer so the engine list and the offline
/// `reservations.toml` list use the same vocabulary, and it includes the
/// pending-broadcast marker (ticket 035).
pub(crate) fn reservations_report(snapshot: &StatusSnapshot) -> String {
    let mut output = String::from("地址预留（活跃）:\n");
    if let Some(error) = &snapshot.reservation_error {
        output.push_str(&format!("预留文件错误（已阻止新地址分配）: {error}\n"));
    }
    if snapshot.reservations.is_empty() {
        output.push_str("没有活跃预留\n");
        return output;
    }
    for entry in &snapshot.reservations {
        output.push_str(&reservation_line_zh(
            entry.peer,
            entry.state,
            entry.inviter,
            entry.owner,
            entry.persisted,
            entry.pending_broadcast,
        ));
        output.push('\n');
    }
    output
}

/// Print the short credential and the joiner's `config init` steps exactly
/// once. The credential is never written to logs or files.
///
/// Ticket 036: this is config-stage output only. It must not mention the
/// connection-stage `invite`/`join`/INVITE.
pub(crate) fn join_credential_text(credential: &str) -> String {
    let mut text = String::new();
    text.push_str("入网凭证（配置阶段使用；请发给加入方，只需这一个短文本）:\n");
    text.push_str(credential);
    text.push_str("\n\n");
    text.push_str(
        "说明：这是配置阶段的短凭证，请只通过可信渠道发给加入方，并按下面的配置阶段步骤完成。\n",
    );
    text.push_str("加入方步骤（无需 root）:\n");
    text.push_str("  1) 运行 `p2p-net config init`\n");
    text.push_str("  2) 选择 2（加入方）\n");
    text.push_str("  3) 粘贴上面的入网凭证\n");
    text.push_str(
        "加入方会生成一个 `p2pack1:` 回执；请把回执发回，然后执行 `p2p-net reserve ack <回执>`。\n",
    );
    text
}

pub(crate) fn print_join_credential(credential: &str) {
    print!("{}", join_credential_text(credential));
}

/// `reserve ack`: paste the joiner's short receipt. A successful engine-mode
/// acknowledgement also returns the connection-stage INVITE for that same
/// address (ticket 037).
pub fn reserve_ack(receipt: String) -> ExitCode {
    match send(Command::ReserveAck { receipt }) {
        Ok(response) => {
            // Print events first: when INVITE generation failed the
            // acknowledgement already succeeded and must still be reported.
            print_reserve_ack_events(&response.events);
            if let Some(error) = &response.error {
                eprintln!("{}: {error}", error.category());
                return exit_code(error);
            }
            ExitCode::SUCCESS
        }
        Err(error) => report_client_error(error),
    }
}

/// `reserve cancel <IP>`: owner explicit release, persisted then broadcast.
pub fn reserve_cancel(peer: VirtualIp) -> ExitCode {
    match send(Command::ReserveCancel { peer }) {
        Ok(response) => report_reservation_response(&response),
        Err(error) => report_client_error(error),
    }
}

/// `reserve forget <INVITER> <IP>`: local removal of an orphan remote entry.
///
/// `--yes` skips the prompt for scripts; otherwise the operator must confirm
/// because the joiner may still use the address.
pub fn reserve_forget(inviter: VirtualIp, peer: VirtualIp, yes: bool) -> ExitCode {
    if !yes {
        eprint!(
            "确认让本机忘记 {inviter} 对地址 {peer} 的远程预留？加入方可能仍在使用该地址 [y/N]: "
        );
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer).is_err() {
            eprintln!("reserve forget: 无法读取确认输入");
            return ExitCode::from(2);
        }
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes" | "是") {
            println!("已取消，未删除任何预留。");
            return ExitCode::SUCCESS;
        }
    }
    match send(Command::ReserveForget { inviter, peer }) {
        Ok(response) => report_reservation_response(&response),
        Err(error) => report_client_error(error),
    }
}

fn report_reservation_response(response: &ControlResponse) -> ExitCode {
    if let Some(error) = &response.error {
        eprintln!("{}: {error}", error.category());
        return exit_code(error);
    }
    for event in &response.events {
        print_reservation_event(event);
    }
    ExitCode::SUCCESS
}

/// One reservation event rendered as a line, if it has a human-facing form.
pub(crate) fn reservation_event_text(event: &Event) -> Option<String> {
    match event {
        Event::ReservationState {
            inviter,
            assigned,
            state,
            owner,
            persisted,
        } => {
            let scope = if *owner { "本机" } else { "远程" };
            let persistence = if *persisted {
                "已持久化"
            } else {
                "未持久化（写盘失败，仍在内存中占用）"
            };
            Some(format!(
                "地址 {assigned}: {}（{scope}，邀请方 {inviter}，{persistence}）",
                reservation_state_zh(*state)
            ))
        }
        Event::ReservationConflict {
            assigned,
            inviter,
            winner,
            local_lost,
        } => {
            if *local_lost {
                Some(format!(
                    "地址 {assigned} 冲突：本机（{inviter}）的预留已释放，胜方为 {winner}；请让加入方重新配置。"
                ))
            } else {
                Some(format!(
                    "地址 {assigned} 冲突：{inviter} 的预留已释放，胜方为 {winner}。"
                ))
            }
        }
        _ => None,
    }
}

/// Print one reservation-related event shared by subcommands and the menu.
pub(crate) fn print_reservation_event(event: &Event) {
    let Some(text) = reservation_event_text(event) else {
        return;
    };
    // Conflicts are warnings; state changes are normal output.
    if matches!(event, Event::ReservationConflict { .. }) {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
}

/// Render a `reserve ack` outcome: the config-stage acknowledgement first,
/// then a clearly separated connection-stage section with the copy/paste
/// INVITE and one `join` instruction (ticket 037).
///
/// The connection section never mentions config-stage material (short
/// credential, `config init`, `reserve`); without a generated INVITE the output
/// stays config-only.
pub(crate) fn reserve_ack_events_text(events: &[Event]) -> String {
    let mut text = String::new();
    for event in events {
        match event {
            Event::PairingPrompt(PairingPrompt::Invite { text: invite, .. }) => {
                text.push('\n');
                text.push_str(RESERVE_ACK_CONNECTION_HEADER);
                text.push('\n');
                // Ticket 034: make explicit that the connection stage reuses
                // the already-confirmed address and never reallocates.
                text.push_str("该 INVITE 复用已确认预留的同一地址，不重新分配新地址。\n");
                text.push_str(&format!("邀请码 (INVITE):\n{invite}\n\n"));
                text.push_str(INVITE_NEXT_STEP);
                text.push('\n');
            }
            // The comparison code is never shown for human comparison.
            Event::PairingPrompt(PairingPrompt::ComparisonCode { .. }) => {}
            other => {
                if let Some(line) = reservation_event_text(other) {
                    text.push_str(&line);
                    text.push('\n');
                }
            }
        }
    }
    text
}

pub(crate) fn print_reserve_ack_events(events: &[Event]) {
    print!("{}", reserve_ack_events_text(events));
}

fn snapshot_or_error(response: &ControlResponse) -> Result<&StatusSnapshot, ExitCode> {
    if let Some(error) = &response.error {
        eprintln!("{}: {error}", error.category());
        return Err(exit_code(error));
    }
    response.status.as_ref().ok_or_else(|| {
        eprintln!("status: 引擎未返回状态快照");
        ExitCode::from(7)
    })
}

/// Format `peers` output. Only `Connected` is a live session; every other
/// state is explicitly rendered as “未连接/未信任” so the listing never implies
/// that a configured or idle peer is trusted (SPEC §9.2). Temporary invitation
/// addresses are listed separately and marked as not persisted (ticket 027).
pub(crate) fn peers_report(snapshot: &StatusSnapshot) -> String {
    let mut output = format!("引擎: {}\n", engine_state_zh(snapshot.engine));
    if snapshot.peers.is_empty() {
        output.push_str("没有已持久化 peer\n");
    } else {
        output.push_str(&format!("已持久化 peer: {}\n", snapshot.peers.len()));
        for peer in &snapshot.peers {
            output.push_str(&peer_state_line(peer));
            output.push('\n');
            if peer_is_offline(peer) {
                // Ticket 046: do not let an offline peer look like a lossy
                // link. Its packets are classified by the data plane as
                // peer-offline drops, exactly as `status` explains.
                output.push_str(
                    "  该 peer 当前无活动会话；发往它的包计入“对端离线”累计，不是本 peer 的链路丢包\n",
                );
            }
        }
    }
    if !snapshot.unpersisted_peers.is_empty() {
        output.push_str(&format!(
            "已连接但未持久化: {}\n",
            snapshot.unpersisted_peers.len()
        ));
        for peer in &snapshot.unpersisted_peers {
            output.push_str(&format!(
                "peer {peer}: 已连接（地址簿未保存，后续成功写盘后会持久化）\n"
            ));
        }
    }
    for line in reservation_report_lines(snapshot) {
        output.push_str(&line);
        output.push('\n');
    }
    output
}

/// Partition reservations from committed peers (ticket 033):
/// local Offered / local Acknowledged / remote Offered / remote
/// Acknowledged, each marked not-online and not-persisted where applicable.
fn reservation_report_lines(snapshot: &StatusSnapshot) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(error) = &snapshot.reservation_error {
        lines.push(format!("预留文件错误（已阻止新地址分配）: {error}"));
    }
    for (owner, scope) in [(true, "本机"), (false, "远程")] {
        for state in [ReservationState::Offered, ReservationState::Acknowledged] {
            let entries: Vec<&ReservationStatus> = snapshot
                .reservations
                .iter()
                .filter(|entry| entry.owner == owner && entry.state == state)
                .collect();
            if entries.is_empty() {
                continue;
            }
            lines.push(format!(
                "{scope}{}（未上线）: {}",
                reservation_state_zh(state),
                entries.len()
            ));
            for entry in entries {
                let session = if entry.session == SessionState::Idle {
                    String::new()
                } else {
                    format!("，{}", session_state_zh(entry.session))
                };
                let persistence = if entry.persisted {
                    "已持久化"
                } else {
                    "未持久化"
                };
                lines.push(format!(
                    "  地址 {}: 邀请方 {}，未上线{session}，{persistence}",
                    entry.peer, entry.inviter
                ));
            }
        }
    }
    lines
}

/// Shared ` generation=… rtt=… mtu=…` suffix for peer lines.
fn peer_details(peer: &PeerStatus) -> String {
    let mut line = String::new();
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

/// `peer 10.77.0.2` or `peer 10.77.0.2 (fedora-vm)`.
///
/// Ticket 039: the name is display-only and may collide; the IP is always
/// kept so the line is still unambiguous.
fn peer_headline(peer: &PeerStatus) -> String {
    match peer.display_name.as_deref() {
        Some(name) if !name.is_empty() => format!("peer {} ({name})", peer.peer),
        _ => format!("peer {}", peer.peer),
    }
}

/// The headline + session-state text shared by `peers` and `status`.
///
/// Ticket 038 keeps “已配置、当前未连接（可 invite 重新配对）” for a configured
/// idle peer; ticket 039 keeps `peer <IP> (<name>)` in front. `status` appends
/// its counters after this line, so this helper never includes them.
fn peer_state_line(peer: &PeerStatus) -> String {
    let headline = peer_headline(peer);
    // Ticket 040: a graceful leave closes the session but keeps the peer
    // configured, so the line says why and that a bare invite can retry.
    if let Some(reason) = peer.remote_left {
        return format!(
            "{headline}: 已配置、当前未连接（{}）",
            going_away_state_text_zh(reason)
        );
    }
    if peer.state == SessionState::Idle {
        return format!("{headline}: 已配置、当前未连接（可 invite 重新配对）");
    }
    // Ticket 050: the engine stopped retrying after the bootstrap was lost.
    // Explain the actionable next step; this is not a verified "peer left".
    if peer.state == SessionState::Failed
        && matches!(
            peer.last_failure.as_ref(),
            Some(NetError::Transport(TransportError::ReconnectExhausted))
        )
    {
        return format!(
            "{headline}: 已配置、当前未连接（重连已终止：对端不可达或可能已重启，\
             可直接 invite 重新配对（必要时先 disconnect 清理））"
        );
    }
    if peer.state != SessionState::Connected {
        return format!(
            "{headline}: 已配置、当前未连接（{}）",
            session_state_zh(peer.state)
        );
    }
    format!(
        "{headline}: {}{}（{}）",
        session_state_zh(peer.state),
        peer_details(peer),
        origin_zh(peer)
    )
}

/// Human label distinguishing a manual pairing from an introduced one.
fn origin_zh(peer: &PeerStatus) -> String {
    match (peer.origin, peer.introduced_by) {
        (net_core::domain::PairingOrigin::Introduced, Some(introducer)) => {
            format!("介绍人 {introducer}，信任介绍人")
        }
        (net_core::domain::PairingOrigin::Introduced, None) => "介绍配对，信任介绍人".to_string(),
        (net_core::domain::PairingOrigin::Manual, _) => "手工配对".to_string(),
    }
}

pub(crate) fn send(command: Command) -> Result<ControlResponse, ClientError> {
    let path = default_socket_path()
        .ok_or_else(|| ClientError::Unavailable("无法确定控制 socket 路径".to_string()))?;
    let stream = UnixStream::connect(&path).map_err(|error| {
        ClientError::Unavailable(format!("无法连接 {}: {error}", path.display()))
    })?;

    let request = ControlRequest::new(command);
    let mut line = serde_json::to_vec(&request)
        .map_err(|error| ClientError::Protocol(format!("无法编码请求: {error}")))?;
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
            "引擎未回复即关闭了控制 socket".to_string(),
        ));
    }
    if response_line.len() > MAX_CONTROL_LINE_BYTES {
        return Err(ClientError::Protocol(
            "引擎回复超过控制行长度上限".to_string(),
        ));
    }
    serde_json::from_str(response_line.trim_end())
        .map_err(|error| ClientError::Protocol(format!("无效的控制回复: {error}")))
}

fn report_client_error(error: ClientError) -> ExitCode {
    match error {
        ClientError::Unavailable(detail) => {
            eprintln!("{RUN_FIRST} ({detail})");
            ExitCode::from(3)
        }
        ClientError::Protocol(detail) => {
            eprintln!("控制协议错误: {detail}");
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
                println!("peer {peer}: {}", session_state_zh(*state));
            }
            Event::Error(error) => eprintln!("错误: {error}"),
            _ => {}
        }
    }
    ExitCode::SUCCESS
}

/// Print each pairing prompt exactly once (SPEC §9.1, §11).
///
/// Manual pairing auto-confirms the locally computed comparison code, so it is
/// never shown as a user step. It is logged at DEBUG level for diagnostics.
fn print_prompt(prompt: &PairingPrompt) {
    match prompt {
        PairingPrompt::Invite { text, .. } => println!("邀请码 (INVITE):\n{text}"),
        PairingPrompt::Reply { text, .. } => println!("回复码 (REPLY):\n{text}"),
        PairingPrompt::ComparisonCode { peer, code } => tracing::debug!(
            peer = %peer,
            comparison_code = %code,
            event = "pairing_comparison_code",
            category = "pairing",
            "comparison code is internal; the CLI auto-confirms it"
        ),
    }
}

pub(crate) fn print_status(snapshot: &StatusSnapshot) {
    print!("{}", status_report(snapshot));
}

/// Human-readable `status` text shared with the tests.
///
/// Ticket 046 keeps three drop meanings separate: unknown address, known peer
/// with no active session, and the local >50 ms reconnect-buffer drop. Global
/// counters are cumulative since engine start; per-peer counters belong to the
/// current link statistics window and reset when the generation changes.
pub(crate) fn status_report(snapshot: &StatusSnapshot) -> String {
    let mut output = format!("引擎: {}\n", engine_state_zh(snapshot.engine));
    output.push_str("丢包计数（自引擎启动以来累计）:\n");
    output.push_str(&format!(
        "  未知地址（不在地址簿）: {}\n",
        snapshot.drop_unknown_address
    ));
    output.push_str(&format!(
        "  对端离线（已配置/已知地址，当前无活动会话）: {}\n",
        snapshot.drop_peer_offline
    ));
    output.push_str(&format!("  非法 IPv4 包: {}\n", snapshot.drop_invalid));
    output.push_str(
        "说明: “发送”表示包已交给本地链路，不代表对端已收到；\
         重连缓冲丢弃是本地重连策略，不代表链路质量。\n",
    );
    if snapshot.introduction.replays > 0 {
        // Keep this in the returned report: printing directly would bypass the
        // caller's output buffer and reorder it ahead of the engine line.
        output.push_str(&format!(
            "控制消息重放丢弃: {}（introduction.replays）\n",
            snapshot.introduction.replays
        ));
    }
    for peer in &snapshot.peers {
        output.push_str(&peer_state_line(peer));
        output.push('\n');
        output.push_str(&format!(
            "  发送 {} 包/{} 字节（已交给链路，不代表对端已收到），接收 {} 包/{} 字节\n",
            peer.stats.sent_packets,
            peer.stats.sent_bytes,
            peer.stats.received_packets,
            peer.stats.received_bytes
        ));
        output.push_str(&format!(
            "  本统计窗口的本地丢弃: 队列满={} 过大={} 非法={}\n",
            peer.stats.drop_queue_full, peer.stats.drop_too_large, peer.stats.drop_invalid
        ));
        output.push_str(&format!(
            "  重连缓冲丢弃（重连超过 50 ms，本地策略，不代表链路质量）: {}\n",
            peer.stats.drop_reconnecting
        ));
        if peer_is_offline(peer) {
            output.push_str(
                "  该 peer 当前无活动会话；发往它的包计入上面的“对端离线”累计，不是本 peer 的链路丢包\n",
            );
        }
    }
    if !snapshot.unpersisted_peers.is_empty() {
        output.push_str(&format!(
            "已连接但未持久化: {}\n",
            snapshot.unpersisted_peers.len()
        ));
        for peer in &snapshot.unpersisted_peers {
            output.push_str(&format!(
                "peer {peer}: 已连接（地址簿未保存，后续成功写盘后会持久化）\n"
            ));
        }
    }
    for line in reservation_report_lines(snapshot) {
        output.push_str(&line);
        output.push('\n');
    }
    output
}

/// Whether this peer has no link that could carry packets right now.
///
/// `Connecting`/`Connected`/`Reconnecting` own a runtime (or are establishing
/// one). `Idle`, `Pairing`, `Failed` and `Closed` do not, so their packets are
/// counted as peer-offline drops by the data plane.
fn peer_is_offline(peer: &PeerStatus) -> bool {
    !matches!(
        peer.state,
        SessionState::Connecting | SessionState::Connected | SessionState::Reconnecting
    )
}

fn exit_code(error: &NetError) -> ExitCode {
    ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::domain::EngineState;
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
                    origin: net_core::domain::PairingOrigin::Manual,
                    introduced_by: None,
                    control_available: false,
                    display_name: None,
                    remote_left: None,
                    last_failure: None,
                    intent: None,
                },
                PeerStatus {
                    peer: vip("10.77.0.3"),
                    state: SessionState::Idle,
                    generation: None,
                    rtt_ms: None,
                    stats: LinkStats::default(),
                    origin: net_core::domain::PairingOrigin::Manual,
                    introduced_by: None,
                    control_available: false,
                    display_name: None,
                    remote_left: None,
                    last_failure: None,
                    intent: None,
                },
            ],
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: Vec::new(),
            reservation_error: None,
            drop_unknown_address: 7,
            drop_peer_offline: 4,
            drop_invalid: 9,
            introduction: net_core::actor::IntroductionStatus::default(),
        }
    }

    #[test]
    fn rename_outcomes_are_rendered_by_one_shared_helper() {
        let set = rename_outcome_text(vip("10.77.0.2"), Some("  老王  "));
        assert_eq!(
            set,
            "peer 10.77.0.2: 本机名称已设为 老王（仅本机显示，不是身份）"
        );
        // An invalid label is sanitized/fallback-rendered, never echoed raw.
        let fallback = rename_outcome_text(vip("10.77.0.2"), Some("x\n"));
        assert_eq!(
            fallback,
            "peer 10.77.0.2: 本机名称已设为 x（仅本机显示，不是身份）"
        );
        let cleared = rename_outcome_text(vip("10.77.0.3"), None);
        assert!(cleared.contains("已清除本机名称"), "{cleared}");
        assert!(cleared.contains("roster"), "{cleared}");
    }

    #[test]
    fn peers_report_renders_a_display_name_next_to_the_ip() {
        let mut snapshot = snapshot();
        snapshot.peers[0].display_name = Some("fedora-vm".to_string());
        let report = peers_report(&snapshot);
        assert!(
            report.contains("peer 10.77.0.2 (fedora-vm): 已连接"),
            "a learned name is shown next to the IP: {report}"
        );
        assert!(
            report.contains("peer 10.77.0.3: 已配置、当前未连接"),
            "a peer without a name keeps the plain IP form and ticket 038 wording: {report}"
        );
    }

    #[test]
    fn peers_report_explains_a_remote_graceful_leave() {
        use net_core::domain::GoingAwayReason;

        let mut snapshot = snapshot();
        snapshot.peers[1].state = SessionState::Closed;
        snapshot.peers[1].remote_left = Some(GoingAwayReason::Shutdown);
        let report = peers_report(&snapshot);
        assert!(
            report.contains("peer 10.77.0.3: 已配置、当前未连接（对端已离线，可 invite 重新配对）"),
            "a normal exit must render its own reason: {report}"
        );

        snapshot.peers[1].remote_left = Some(GoingAwayReason::Disconnect);
        let report = peers_report(&snapshot);
        assert!(
            report.contains(
                "peer 10.77.0.3: 已配置、当前未连接（对端已断开本连接，可 invite 重新配对）"
            ),
            "an explicit disconnect must render its own reason: {report}"
        );
    }

    #[test]
    fn peers_report_explains_reconnect_exhaustion_as_actionable() {
        let mut snapshot = snapshot();
        snapshot.peers[1].state = SessionState::Failed;
        snapshot.peers[1].last_failure =
            Some(NetError::Transport(TransportError::ReconnectExhausted));

        let report = peers_report(&snapshot);
        assert!(
            report.contains("重连已终止"),
            "the line must say the reconnect stopped: {report}"
        );
        assert!(
            report.contains("对端不可达或可能已重启"),
            "it must describe the likely cause: {report}"
        );
        assert!(
            report.contains("可直接 invite 重新配对（必要时先 disconnect 清理）"),
            "it must match the real invite-candidate behaviour: {report}"
        );
        assert!(
            !report.contains("对端已离线"),
            "it must not claim a graceful leave: {report}"
        );

        // Other terminal reasons keep the existing generic rendering.
        snapshot.peers[1].last_failure = Some(NetError::Transport(TransportError::LinkClosed));
        let report = peers_report(&snapshot);
        assert!(
            !report.contains("重连已终止"),
            "only reconnect exhaustion gets the new text: {report}"
        );
        assert!(
            report.contains("peer 10.77.0.3: 已配置、当前未连接"),
            "the generic failed line stays: {report}"
        );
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
                            "drop_invalid": 0,
                            "drop_reconnecting": 0,
                            "effective_mtu": 1160,
                            "rtt_ms": null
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
                            "drop_invalid": 0,
                            "drop_reconnecting": 0,
                            "effective_mtu": 0,
                            "rtt_ms": null
                        }
                    }
                ],
                "drop_unknown_address": 7,
                "drop_peer_offline": 4,
                "drop_invalid": 9
            })
        );
    }

    #[test]
    fn status_json_exposes_the_introduction_replay_count() {
        let mut snapshot = snapshot();
        snapshot.introduction.replays = 4;
        let value = serde_json::to_value(&snapshot).expect("serialize status");
        assert_eq!(value["introduction"]["replays"], 4);
    }

    #[test]
    fn reserve_credential_text_stays_in_the_config_stage() {
        let text = join_credential_text("TESTCREDENTIAL");
        assert!(text.contains("TESTCREDENTIAL"), "{text}");
        assert!(text.contains("config init"), "{text}");
        assert!(text.contains("reserve ack <回执>"), "{text}");
        for forbidden in ["INVITE", "invite", "`join`", "连接阶段"] {
            assert!(
                !text.contains(forbidden),
                "config-stage reserve output must not contain {forbidden:?}:\n{text}"
            );
        }
    }

    /// Ticket 037: one `reserve ack` outcome carries the config-stage
    /// acknowledgement and the generated connection-stage INVITE. The renderer
    /// must keep the two stages strictly separated.
    #[test]
    fn reserve_ack_text_keeps_the_connection_invite_in_its_own_section() {
        let events = vec![
            Event::ReservationState {
                inviter: vip("10.77.0.1"),
                assigned: vip("10.77.0.2"),
                state: ReservationState::Acknowledged,
                owner: true,
                persisted: true,
            },
            Event::PairingPrompt(PairingPrompt::Invite {
                peer: vip("10.77.0.2"),
                text: "p2pnet1:INVITEBODY".to_string(),
            }),
        ];
        let text = reserve_ack_events_text(&events);
        let (config, connection) = text
            .split_once(RESERVE_ACK_CONNECTION_HEADER)
            .expect("the connection stage is explicitly separated");
        assert!(config.contains("半确认"), "{text}");
        for forbidden in ["INVITE", "invite", "`join`", "连接"] {
            assert!(
                !config.contains(forbidden),
                "config-stage acknowledgement must not contain {forbidden:?}:\n{text}"
            );
        }
        assert!(connection.contains("INVITEBODY"), "{text}");
        assert!(connection.contains("启动引擎"), "{text}");
        assert!(connection.contains("`join`"), "{text}");
        // Ticket 034: the connection stage reuses the same address.
        assert!(connection.contains("复用"), "{text}");
        assert!(connection.contains("不重新分配"), "{text}");
        for forbidden in ["p2pjoin1", "config init", "reserve"] {
            assert!(
                !connection.contains(forbidden),
                "connection-stage section must not contain {forbidden:?}:\n{text}"
            );
        }
    }

    #[test]
    fn reserve_ack_text_without_an_invite_stays_config_only() {
        let events = vec![Event::ReservationState {
            inviter: vip("10.77.0.1"),
            assigned: vip("10.77.0.2"),
            state: ReservationState::Acknowledged,
            owner: true,
            persisted: true,
        }];
        let text = reserve_ack_events_text(&events);
        assert!(text.contains("半确认"), "{text}");
        for forbidden in ["INVITE", "invite", "`join`", "连接阶段"] {
            assert!(
                !text.contains(forbidden),
                "without a generated INVITE the output is config-only:\n{text}"
            );
        }
    }

    #[test]
    fn reservations_report_lists_active_local_and_remote_entries() {
        let mut snapshot = snapshot();
        snapshot.reservations = vec![
            net_core::actor::ReservationStatus {
                epoch: 1,
                peer: vip("10.77.0.2"),
                inviter: vip("10.77.0.1"),
                state: ReservationState::Offered,
                session: SessionState::Idle,
                owner: true,
                persisted: true,
                pending_broadcast: true,
            },
            net_core::actor::ReservationStatus {
                epoch: 1,
                peer: vip("10.77.0.4"),
                inviter: vip("10.77.0.3"),
                state: ReservationState::Acknowledged,
                session: SessionState::Idle,
                owner: false,
                persisted: false,
                pending_broadcast: false,
            },
        ];
        let report = reservations_report(&snapshot);
        assert!(report.contains("地址 10.77.0.2: 半预留（本机"), "{report}");
        assert!(report.contains("地址 10.77.0.4: 半确认（远程"), "{report}");
        assert!(report.contains("未持久化"), "{report}");
        assert!(
            report.contains("待广播"),
            "the engine list must expose pending_broadcast:\n{report}"
        );
    }

    #[test]
    fn reservations_report_is_explicit_when_empty() {
        let mut snapshot = snapshot();
        snapshot.reservations.clear();
        assert!(reservations_report(&snapshot).contains("没有活跃预留"));
    }

    #[test]
    fn peers_report_marks_every_non_connected_peer_as_configured_and_reinvitable() {
        let report = peers_report(&snapshot());
        assert!(report.contains("peer 10.77.0.2: 已连接"), "{report}");
        assert!(report.contains("generation=3"), "{report}");
        assert!(
            report.contains("已配置、当前未连接（可 invite 重新配对）"),
            "{report}"
        );
        let unconnected = report
            .lines()
            .find(|line| line.contains("10.77.0.3"))
            .expect("idle peer is listed");
        assert!(
            unconnected.contains("已配置、当前未连接（可 invite 重新配对）"),
            "{report}"
        );
        assert!(!unconnected.contains("已连接"), "{report}");
    }

    #[test]
    fn introduced_peers_are_labelled_with_the_introducer() {
        let mut snapshot = snapshot();
        snapshot.peers[0].origin = net_core::domain::PairingOrigin::Introduced;
        snapshot.peers[0].introduced_by = Some(vip("10.77.0.1"));

        let report = peers_report(&snapshot);
        assert!(report.contains("介绍人 10.77.0.1"), "{report}");
        assert!(report.contains("信任介绍人"), "{report}");
        assert!(report.contains("已连接"), "{report}");
    }

    #[test]
    fn status_report_separates_drop_meanings_and_explains_offline_peers() {
        let mut snapshot = snapshot();
        snapshot.drop_unknown_address = 2;
        snapshot.drop_peer_offline = 17;
        snapshot.drop_invalid = 1;
        snapshot.peers[0].stats.sent_packets = 67;
        snapshot.peers[0].stats.drop_reconnecting = 5;

        let report = status_report(&snapshot);

        assert!(
            report.contains("丢包计数（自引擎启动以来累计）"),
            "the cumulative scope must be explicit: {report}"
        );
        assert!(
            report.contains("未知地址（不在地址簿）: 2"),
            "unknown addresses have their own count: {report}"
        );
        assert!(
            report.contains("对端离线（已配置/已知地址，当前无活动会话）: 17"),
            "offline peers have their own count: {report}"
        );
        assert!(
            report.contains("非法 IPv4 包: 1"),
            "malformed packets keep their own count: {report}"
        );
        assert!(
            report.contains("发送 67 包/0 字节（已交给链路，不代表对端已收到）"),
            "sent must not imply delivery: {report}"
        );
        assert!(
            report.contains("重连缓冲丢弃（重连超过 50 ms，本地策略，不代表链路质量）: 5"),
            "reconnect-buffer drops must not read as link loss: {report}"
        );
        assert!(
            !report.contains("丢包: 队列满="),
            "the old combined '丢包' line mixed local policy with link quality: {report}"
        );
        assert!(
            report.contains(
                "该 peer 当前无活动会话；发往它的包计入上面的“对端离线”累计，不是本 peer 的链路丢包"
            ),
            "an offline peer explains where its packets are counted: {report}"
        );
    }

    #[test]
    fn status_report_keeps_the_replay_count_in_the_returned_text_after_engine() {
        let mut snapshot = snapshot();
        snapshot.introduction.replays = 4;

        let report = status_report(&snapshot);

        let engine_at = report.find("引擎:").expect("engine line");
        let replay_at = report
            .find("控制消息重放丢弃: 4（introduction.replays）")
            .expect("the replay counter must be part of the returned report, not printed directly");
        assert!(
            replay_at > engine_at,
            "the replay counter must follow the engine line: {report}"
        );
    }

    #[test]
    fn peers_report_explains_offline_peer_drops_like_status() {
        let report = peers_report(&snapshot());
        let peer_at = report.find("peer 10.77.0.3").expect("idle peer line");
        let note_at = report
            .find("该 peer 当前无活动会话；发往它的包计入“对端离线”累计，不是本 peer 的链路丢包")
            .expect("peers output must explain where offline packets are counted");
        assert!(
            note_at > peer_at,
            "the note must follow the offline peer it explains: {report}"
        );
    }

    #[test]
    fn status_report_keeps_unknown_and_offline_counts_zero_for_healthy_traffic() {
        let mut snapshot = snapshot();
        snapshot.peers.truncate(1);
        snapshot.drop_unknown_address = 0;
        snapshot.drop_peer_offline = 0;
        snapshot.drop_invalid = 0;
        snapshot.peers[0].stats.sent_packets = 3;
        snapshot.peers[0].stats.received_packets = 3;

        let report = status_report(&snapshot);

        assert!(report.contains("未知地址（不在地址簿）: 0"), "{report}");
        assert!(
            report.contains("对端离线（已配置/已知地址，当前无活动会话）: 0"),
            "{report}"
        );
        assert!(
            !report.contains("该 peer 当前无活动会话"),
            "a connected peer is not described as offline: {report}"
        );
    }

    #[test]
    fn old_status_json_without_new_fields_still_deserializes() {
        // Pre-ticket-046 shape: one lumped data-plane counter and a per-peer
        // `drop_unknown_destination`. New fields must default to zero.
        let value = json!({
            "engine": "running",
            "peers": [{
                "peer": "10.77.0.2",
                "state": "connected",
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
                    "drop_unknown_destination": 3,
                    "drop_invalid": 0,
                    "drop_reconnecting": 0,
                    "effective_mtu": 0,
                    "rtt_ms": null
                }
            }],
            "drop_unknown_destination": 17,
            "drop_invalid": 0
        });
        let snapshot: StatusSnapshot = serde_json::from_value(value).expect("old JSON decodes");
        assert_eq!(snapshot.drop_unknown_address, 0);
        assert_eq!(snapshot.drop_peer_offline, 0);
        assert_eq!(snapshot.drop_invalid, 0);
        assert_eq!(
            snapshot.peers[0].origin,
            net_core::domain::PairingOrigin::Manual
        );
        assert_eq!(snapshot.peers[0].introduced_by, None);
        assert!(!snapshot.peers[0].control_available);
        assert_eq!(
            snapshot.introduction,
            net_core::actor::IntroductionStatus::default()
        );
    }

    #[test]
    fn peers_report_lists_a_connected_but_unpersisted_peer() {
        let mut snapshot = snapshot();
        snapshot.unpersisted_peers = vec![vip("10.77.0.4")];

        let report = peers_report(&snapshot);

        assert!(report.contains("已连接但未持久化: 1"), "{report}");
        assert!(
            report.contains("peer 10.77.0.4: 已连接（地址簿未保存"),
            "{report}"
        );
    }

    #[test]
    fn empty_peer_list_is_reported_explicitly() {
        let report = peers_report(&StatusSnapshot {
            engine: EngineState::Running,
            peers: Vec::new(),
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: Vec::new(),
            reservation_error: None,
            drop_unknown_address: 0,
            drop_peer_offline: 0,
            drop_invalid: 0,
            introduction: net_core::actor::IntroductionStatus::default(),
        });
        assert!(report.contains("没有已持久化 peer"), "{report}");
    }

    #[test]
    fn pending_invite_reservations_are_not_reported_as_peers() {
        let report = peers_report(&StatusSnapshot {
            engine: EngineState::Running,
            peers: Vec::new(),
            unpersisted_peers: Vec::new(),
            config_path: None,
            reservations: vec![net_core::actor::ReservationStatus {
                epoch: 1,
                peer: vip("10.77.0.2"),
                inviter: vip("10.77.0.1"),
                state: ReservationState::Offered,
                session: SessionState::Pairing,
                owner: true,
                persisted: true,
                pending_broadcast: false,
            }],
            reservation_error: None,
            drop_unknown_address: 0,
            drop_peer_offline: 0,
            drop_invalid: 0,
            introduction: net_core::actor::IntroductionStatus::default(),
        });
        assert!(report.contains("没有已持久化 peer"), "{report}");
        assert!(report.contains("本机半预留（未上线）: 1"), "{report}");
        assert!(
            report.contains("地址 10.77.0.2: 邀请方 10.77.0.1，未上线，配对中，已持久化"),
            "{report}"
        );
        assert!(!report.contains("peer 10.77.0.2"), "{report}");
    }

    #[test]
    fn reservations_are_partitioned_by_owner_and_state() {
        let mut snapshot = snapshot();
        snapshot.reservations = vec![
            net_core::actor::ReservationStatus {
                epoch: 1,
                peer: vip("10.77.0.2"),
                inviter: vip("10.77.0.1"),
                state: ReservationState::Offered,
                session: SessionState::Idle,
                owner: true,
                persisted: false,
                pending_broadcast: false,
            },
            net_core::actor::ReservationStatus {
                epoch: 1,
                peer: vip("10.77.0.3"),
                inviter: vip("10.77.0.2"),
                state: ReservationState::Acknowledged,
                session: SessionState::Idle,
                owner: false,
                persisted: true,
                pending_broadcast: false,
            },
        ];
        let report = peers_report(&snapshot);
        assert!(report.contains("本机半预留（未上线）: 1"), "{report}");
        assert!(report.contains("远程半确认（未上线）: 1"), "{report}");
        assert!(report.contains("未持久化"), "{report}");
        assert!(report.contains("邀请方 10.77.0.2"), "{report}");
    }

    #[test]
    fn a_reservation_store_error_is_reported_and_blocks_allocation() {
        let mut snapshot = snapshot();
        snapshot.reservation_error = Some("parse reservations.toml: boom".to_string());
        let report = peers_report(&snapshot);
        assert!(report.contains("预留文件错误"), "{report}");
        assert!(report.contains("阻止新地址分配"), "{report}");
    }
}
