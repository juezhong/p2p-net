//! `p2p-net config init|path|show|check|set-address` (ticket 018/030, SPEC §11.2).
//!
//! `config init` is the single role-selection point and runs without root. The
//! inviter registers its `10.77.0.1` address; the joiner pastes the short
//! config-stage join credential (`p2pjoin1:`) and gets its assigned address
//! plus the roster written to its peer table. The long SDK INVITE is not
//! pasted or stored here, and no `pending-*` file exists (ticket 030). `config
//! path` shows the resolved absolute path and its source; `config show` prints
//! only configuration content. `config set-address` corrects the local address
//! while the peer table is still empty.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use net_core::config::{load_config, VirtualIp};
use net_core::config_init::{
    config_for_creator, config_for_credential, config_for_joiner_address, ConfigInitError, InitRole,
};
use net_core::config_path::{resolve_config_target, sudo_owner, ConfigSource, ResolvedConfigPath};
use net_core::config_stage::{
    acknowledge_offline, reserve_offline as reserve_offline_core, OfflineReservation,
};
use net_core::config_store::{write_virtual_ip_atomic, Owner};
use net_core::credential::{JoinCredential, JoinNonce};
use net_core::reservation::{reservation_path_for, ReservationBook, ReserveMode};

use crate::labels::{config_source_zh, reservation_line_zh, reservation_state_zh};

/// Prompt for the short config-stage credential handed to a joiner.
pub const JOIN_CREDENTIAL_PROMPT: &str = "粘贴邀请方给你的入网凭证（以 p2pjoin1: 开头）: ";
/// Exit code for usage/config errors (SPEC §10.1).
const EXIT_USAGE: u8 = 2;

/// Return the current executable path used in "next step" guidance.
pub(crate) fn current_executable() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("p2p-net"))
}

/// Whether starting the engine for this config needs an explicit `--config`.
///
/// A default XDG path (the sudo caller's or the conventional current-user
/// path) is reachable by plain `sudo <exe>`; `--config`/`P2P_NET_CONFIG`, a
/// custom `XDG_CONFIG_HOME` and an explicit path are not (SPEC §11.1).
pub(crate) fn needs_explicit_config(resolved: &ResolvedConfigPath) -> bool {
    match resolved.source {
        ConfigSource::Explicit | ConfigSource::Env => true,
        ConfigSource::SudoCaller => false,
        ConfigSource::CurrentUser => std::env::var_os("XDG_CONFIG_HOME").is_some(),
    }
}

fn explicit_config_arg(resolved: &ResolvedConfigPath) -> String {
    format!("--config {}", absolute_path(&resolved.path).display())
}

/// The exact command that starts the engine for this configuration.
pub(crate) fn start_command(resolved: &ResolvedConfigPath) -> String {
    let exe = current_executable();
    if needs_explicit_config(resolved) {
        format!("sudo {} {}", exe.display(), explicit_config_arg(resolved))
    } else {
        format!("sudo {}", exe.display())
    }
}

/// The exact command that initializes this configuration as a normal user.
pub(crate) fn init_command(resolved: &ResolvedConfigPath) -> String {
    let exe = current_executable();
    if needs_explicit_config(resolved) {
        format!(
            "{} config init {}",
            exe.display(),
            explicit_config_arg(resolved)
        )
    } else {
        format!("{} config init", exe.display())
    }
}

/// "Next step" guidance tailored to the resolved path.
pub(crate) fn next_step(resolved: &ResolvedConfigPath) -> String {
    format!(
        "先以普通用户运行 `{}`，再运行 `{}`。",
        init_command(resolved),
        start_command(resolved)
    )
}

/// Guidance when no path could be resolved at all.
pub(crate) fn generic_next_step() -> String {
    let exe = current_executable();
    format!(
        "先以普通用户运行 `{} config init`，再运行 `sudo {}`。",
        exe.display(),
        exe.display()
    )
}

/// Guidance for a missing configuration, distinguishing an explicit/env path
/// from the caller's/default XDG path (ticket 030, SPEC §11.1).
pub(crate) fn missing_config_guidance(resolved: &ResolvedConfigPath) -> String {
    match resolved.source {
        ConfigSource::Explicit | ConfigSource::Env => format!(
            "指定路径下没有配置：{}。请先以普通用户运行 `{}`，再运行 `{}`。",
            absolute_path(&resolved.path).display(),
            init_command(resolved),
            start_command(resolved)
        ),
        ConfigSource::SudoCaller => format!(
            "未找到调用者配置。请先以普通用户运行 `{}`，再运行 `{}`。",
            init_command(resolved),
            start_command(resolved)
        ),
        ConfigSource::CurrentUser => format!(
            "未找到配置。请先以普通用户运行 `{}`，再运行 `{}`。",
            init_command(resolved),
            start_command(resolved)
        ),
    }
}

/// Execute `p2p-net config init`.
///
/// `--address ADDR` is the non-interactive joiner path: it registers `ADDR`
/// (validated as `.2`–`.254` in `10.77.0.0/24`) without prompting for a role.
pub fn init(explicit: Option<&Path>, address: Option<VirtualIp>) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config init: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if let Some(line) = directory_diagnostic(&resolved) {
        println!("{line}");
    }
    if entry_exists(&resolved.path) {
        eprintln!(
            "config init: 配置已存在：{}（拒绝静默覆盖）",
            absolute_path(&resolved.path).display()
        );
        return ExitCode::from(EXIT_USAGE);
    }

    println!(
        "将写入配置：{}（来源: {}）",
        absolute_path(&resolved.path).display(),
        config_source_zh(resolved.source)
    );

    // `--address` remains the non-interactive script compatibility path.
    if let Some(address) = address {
        return finish_config_init(
            &resolved,
            InitRole::Joiner,
            init_at(
                &resolved.path,
                InitRole::Joiner,
                Some(address),
                sudo_owner(),
            ),
        );
    }

    let role = match prompt_role() {
        Ok(Some(role)) => role,
        Ok(None) => return cancel_init(),
        Err(error) => {
            eprintln!("config init: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    match role {
        InitRole::Creator => finish_config_init(
            &resolved,
            role,
            init_at(&resolved.path, role, None, sudo_owner()),
        ),
        InitRole::Joiner => {
            let credential = match prompt_credential() {
                Ok(Some(credential)) => credential,
                Ok(None) => return cancel_init(),
                Err(error) => {
                    eprintln!("config init: {error}");
                    return ExitCode::from(EXIT_USAGE);
                }
            };
            finish_credential_init(&resolved, &credential)
        }
    }
}

fn prompt_role() -> Result<Option<InitRole>, String> {
    println!("请选择这台机器的角色：");
    println!("  1) 邀请方：创建网络并邀请其他机器（本机 10.77.0.1）");
    println!("  2) 加入方：接受邀请（粘贴邀请方给你的入网凭证）");
    loop {
        let choice = prompt("选择 [1/2]: ")?;
        if is_cancel(&choice) {
            return Ok(None);
        }
        match parse_init_role(&choice) {
            Ok(role) => return Ok(Some(role)),
            Err(_) => eprintln!("config init: 请选择 1 或 2（输入 q 取消）。"),
        }
    }
}

/// Prompt until a valid credential arrives; empty/EOF/`q` cancels.
///
/// Invalid text is never echoed: the user may have pasted a full credential or
/// INVITE by mistake (ticket 030).
fn prompt_credential() -> Result<Option<JoinCredential>, String> {
    loop {
        let input = prompt(JOIN_CREDENTIAL_PROMPT)?;
        if is_cancel(&input) {
            return Ok(None);
        }
        if input.trim().starts_with("p2pnet1:") {
            eprintln!(
                "config init: 这个文本不是配置阶段的入网凭证；请粘贴以 p2pjoin1: 开头的入网凭证（输入 q 取消）。"
            );
            continue;
        }
        match JoinCredential::decode(&input) {
            Ok(credential) => return Ok(Some(credential)),
            Err(_) => eprintln!(
                "config init: 凭证无效：请粘贴以 p2pjoin1: 开头的入网凭证（输入 q 取消）。"
            ),
        }
    }
}

/// Empty line, EOF and `q`/`quit` all mean "cancel without writing".
fn is_cancel(input: &str) -> bool {
    matches!(
        input.trim().to_lowercase().as_str(),
        "" | "q" | "quit" | "exit"
    )
}

fn cancel_init() -> ExitCode {
    println!("已取消，未写入配置。");
    ExitCode::SUCCESS
}

fn finish_credential_init(resolved: &ResolvedConfigPath, credential: &JoinCredential) -> ExitCode {
    // Generate the receipt nonce before writing so a randomness failure cannot
    // leave a config the user cannot acknowledge.
    let joiner_nonce = match JoinNonce::generate() {
        Ok(nonce) => nonce,
        Err(error) => {
            eprintln!("config init: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let receipt = credential.receipt(joiner_nonce);
    match init_credential_at(&resolved.path, credential, sudo_owner()) {
        Ok(config_path) => {
            println!("已写入配置：{}", absolute_path(&config_path).display());
            println!("本机地址：{}（来自入网凭证）", credential.assigned());
            println!("入网回执（请发回邀请方）：");
            println!("{}", receipt.encode());
            print_next_step(resolved, InitRole::Joiner);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config init: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn finish_config_init(
    resolved: &ResolvedConfigPath,
    role: InitRole,
    result: Result<PathBuf, String>,
) -> ExitCode {
    match result {
        Ok(config_path) => {
            println!("已写入配置：{}", absolute_path(&config_path).display());
            print_next_step(resolved, role);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config init: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn print_next_step(resolved: &ResolvedConfigPath, role: InitRole) {
    println!("{}", next_step_text(resolved, role));
}

/// Config-stage next step only. Ticket 036: never mix connection-stage
/// instructions (`invite`/`join`/INVITE) into `config init` output.
fn next_step_text(resolved: &ResolvedConfigPath, role: InitRole) -> String {
    match role {
        InitRole::Creator => format!(
            "下一步：运行 `{}` 启动引擎，在菜单执行 `reserve` 生成短入网凭证并发给加入方。",
            start_command(resolved)
        ),
        InitRole::Joiner => "下一步：把上面的入网回执发回邀请方。".to_string(),
    }
}

/// Execute `p2p-net config set-address ADDR`.
///
/// Only allowed before this node has joined: once any peer is configured the
/// address is part of the network's settled roster and must not change.
pub fn set_address(explicit: Option<&Path>, address: VirtualIp) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config set-address: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match set_address_at(&resolved, address, sudo_owner()) {
        Ok(()) => {
            println!("已更新本机地址：{address}（地址簿仍为空）");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config set-address: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Execute `reserve` / `reserve new` in root-less config mode (tickets 035/036).
///
/// Only the initial creator (`10.77.0.1`, empty peer table) may allocate
/// offline; every other node is told to start the engine and finish the
/// roster/reservation-snapshot sync first. Writing the credential and the
/// reservation file needs no root. Bare `reserve` refuses when an active local
/// reservation already exists; `reserve new` allocates explicitly.
pub(crate) fn reserve_offline(resolved: &ResolvedConfigPath, mode: ReserveMode) -> ExitCode {
    match reserve_offline_core(&resolved.path, sudo_owner(), mode) {
        Ok(outcome) => {
            let book_path = reservation_path_for(&resolved.path);
            print!("{}", offline_reserve_text(&outcome, &book_path));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("reserve: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Config-stage-only reserve text. No connection-stage `invite`/`join`/INVITE.
fn offline_reserve_text(outcome: &OfflineReservation, book_path: &Path) -> String {
    let mut text = String::new();
    text.push_str(&format!(
        "已写入预留：{}（Offered，待引擎启动后广播）\n",
        absolute_path(book_path).display()
    ));
    text.push_str("证书生成与预留写盘不需要 root；只有启动引擎（TUN/CAP_NET_ADMIN）需要 root。\n");
    text.push_str("入网凭证（配置阶段使用；请发给加入方）:\n");
    text.push_str(&outcome.credential);
    text.push_str("\n\n");
    text.push_str("加入方步骤（无需 root）:\n");
    text.push_str("  1) 运行 `p2p-net config init`\n");
    text.push_str("  2) 选择 2（加入方）\n");
    text.push_str("  3) 粘贴上面的入网凭证，并把生成的 `p2pack1:` 回执发回\n");
    text.push_str("收到回执后，在本配置管理模式执行 `reserve ack <回执>`（或稍后由引擎执行）。\n");
    text.push_str(
        "注意：地址簿来自上次持久化状态；启动引擎并完成 roster/预留快照同步后会重新广播。\n",
    );
    text
}

/// Execute `reserve ack [<RECEIPT>]` in root-less config mode (ticket 035).
///
/// Ticket 037: this path cannot generate the SDK INVITE (there is no engine),
/// so it keeps the config-stage output only and points at the later
/// connection-stage `invite <IP>`. It must not imply that a connection was
/// made.
pub(crate) fn reserve_ack_offline(resolved: &ResolvedConfigPath, receipt: &str) -> ExitCode {
    match acknowledge_offline(&resolved.path, receipt, sudo_owner()) {
        Ok(entry) => {
            print!("{}", offline_ack_text(&entry));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("reserve ack: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Config-stage acknowledgement text plus a separately labelled pointer to the
/// connection stage that requires a running engine (ticket 037).
fn offline_ack_text(entry: &net_core::reservation::Reservation) -> String {
    let mut text = String::new();
    text.push_str(&format!(
        "已确认预留：{} -> {}（{}，待引擎启动后广播）\n",
        entry.inviter,
        entry.assigned,
        reservation_state_zh(entry.state)
    ));
    text.push_str("回执校验与预留写盘不需要 root；只有启动引擎（TUN/CAP_NET_ADMIN）需要 root。\n");
    text.push_str("可用 `reserve list` 查看本机/远程预留；启动引擎后只会补播，不会重新分配。\n");
    text.push_str(&format!(
        "下一步（启动引擎后，连接阶段）：运行 `invite {}` 生成该预留的连接 INVITE；\
         它只复用该地址，不会重新分配。\n",
        entry.assigned
    ));
    text
}

/// Execute `reserve list` in root-less config mode: read `reservations.toml`
/// directly, including released tombstones.
pub(crate) fn reserve_list_offline(resolved: &ResolvedConfigPath) -> ExitCode {
    match reservation_list_text(&resolved.path) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("reserve list: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn reservation_list_text(config_path: &Path) -> Result<String, String> {
    let book_path = reservation_path_for(config_path);
    let book = ReservationBook::load(&book_path)
        .map_err(|error| format!("读取预留文件 {} 失败: {error}", book_path.display()))?;
    Ok(render_reservation_book(&book))
}

fn render_reservation_book(book: &ReservationBook) -> String {
    let mut text = String::from("地址预留:\n");
    if book.is_empty() {
        text.push_str("没有预留\n");
        return text;
    }
    for entry in book.entries() {
        // The offline book was loaded from disk, so `persisted` is true; only
        // the pending-broadcast marker varies. The line itself comes from the
        // shared renderer so engine and offline listings agree.
        text.push_str(&reservation_line_zh(
            entry.assigned,
            entry.state,
            entry.inviter,
            entry.owner,
            true,
            entry.pending_broadcast,
        ));
        text.push('\n');
    }
    text
}

/// Execute `p2p-net config path`.
pub fn path(explicit: Option<&Path>) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config path: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let (directory, file) = path_lines(&resolved);
    println!("{directory}");
    println!("{file}");
    if !entry_exists(&resolved.path) {
        println!("状态: 尚未创建");
        println!("下一步: {}", next_step(&resolved));
    }
    println!("提示：迁移时只需移动 config.toml，再用 --config 指向新路径。");
    ExitCode::SUCCESS
}

/// Execute `p2p-net config show`.
pub fn show(explicit: Option<&Path>) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config show: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match show_text(&resolved) {
        Ok(text) => {
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config show: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Execute `p2p-net config check [--config PATH]`.
pub fn check(explicit: Option<&Path>) -> ExitCode {
    let resolved = match resolve_or_report(explicit) {
        Ok(resolved) => resolved,
        Err(error) => {
            eprintln!("config: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match load_config(&resolved.path) {
        Ok(config) => {
            println!(
                "配置有效：{}（{} 个 peer）",
                config.name,
                config.peers.len()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("config: {error}");
            ExitCode::from(EXIT_USAGE)
        }
    }
}

/// Map the init prompt answer (`1`/`2`) to a role.
pub(crate) fn parse_init_role(choice: &str) -> Result<InitRole, String> {
    match choice.trim() {
        "1" => Ok(InitRole::Creator),
        "2" => Ok(InitRole::Joiner),
        _ => Err("请选择 1 或 2".to_string()),
    }
}

/// Write the configuration for `role` and return its path.
///
/// The inviter always registers `10.77.0.1`; the joiner must supply the
/// address the inviter handed out. The writer refuses to overwrite an existing
/// configuration entry (including a symlink or broken symlink).
pub(crate) fn init_at(
    path: &Path,
    role: InitRole,
    address: Option<VirtualIp>,
    owner: Option<Owner>,
) -> Result<PathBuf, String> {
    if entry_exists(path) {
        return Err(format!(
            "配置已存在：{}（拒绝静默覆盖）",
            absolute_path(path).display()
        ));
    }

    let config = match role {
        InitRole::Creator => {
            if address.is_some() {
                return Err("邀请方固定使用 10.77.0.1，不接受 --address".to_string());
            }
            config_for_creator()
        }
        InitRole::Joiner => {
            let address = address.ok_or_else(|| "加入方需要邀请方给出的地址".to_string())?;
            config_for_joiner_address(address).map_err(init_error_text)?
        }
    };

    crate::interactive::init::persist_config(path, &config, owner)?;
    Ok(path.to_path_buf())
}

/// Write the joiner's configuration from a short config-stage credential.
///
/// The assigned address becomes `virtual_ip` and the roster, minus self,
/// becomes the peer table (ticket 030, SPEC §9.7). The credential text is
/// never written.
pub(crate) fn init_credential_at(
    path: &Path,
    credential: &JoinCredential,
    owner: Option<Owner>,
) -> Result<PathBuf, String> {
    if entry_exists(path) {
        return Err(format!(
            "配置已存在：{}（拒绝静默覆盖）",
            absolute_path(path).display()
        ));
    }
    let config = config_for_credential(credential).map_err(init_error_text)?;
    crate::interactive::init::persist_config(path, &config, owner)?;
    Ok(path.to_path_buf())
}

/// Replace the local address while the peer table is empty.
pub(crate) fn set_address_at(
    resolved: &ResolvedConfigPath,
    address: VirtualIp,
    owner: Option<Owner>,
) -> Result<(), String> {
    let path = &resolved.path;
    if !entry_exists(path) {
        return Err(format!(
            "配置不存在：{}；下一步: {}",
            absolute_path(path).display(),
            next_step(resolved)
        ));
    }
    let config = load_config(path).map_err(|error| format!("配置错误: {error}"))?;
    if !config.peers.is_empty() {
        return Err(format!(
            "已有 {} 个 peer，说明已经加入网络，拒绝修改本机地址",
            config.peers.len()
        ));
    }
    net_core::config_init::validate_join_address(address).map_err(init_error_text)?;
    write_virtual_ip_atomic(path, address, owner)
        .map_err(|error| format!("写入配置 {} 失败: {error}", path.display()))?;
    Ok(())
}

/// Read the raw configuration text for `config show`.
pub(crate) fn show_text(resolved: &ResolvedConfigPath) -> Result<String, String> {
    let path = &resolved.path;
    if !entry_exists(path) {
        return Err(format!(
            "配置不存在：{}；下一步: {}",
            absolute_path(path).display(),
            next_step(resolved)
        ));
    }
    fs::read_to_string(path)
        .map_err(|error| format!("读取配置 {} 失败: {error}", absolute_path(path).display()))
}

/// Make `path` absolute for display.
pub(crate) fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    }
}

/// One-line diagnostic when a directory target was normalized to a file
/// (SPEC §8.2, ticket 025). `None` when the user already named a file.
pub(crate) fn directory_diagnostic(resolved: &ResolvedConfigPath) -> Option<String> {
    resolved.directory.then(|| {
        format!(
            "配置目录: {} → 配置文件: {}",
            absolute_path(&resolved.requested).display(),
            absolute_path(&resolved.path).display()
        )
    })
}

/// The two `config path` lines: the containing directory and the config file
/// (with its source). The directory is derived from the final file path so it
/// stays correct for both file and directory targets.
pub(crate) fn path_lines(resolved: &ResolvedConfigPath) -> (String, String) {
    let path = absolute_path(&resolved.path);
    let directory = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| path.clone());
    (
        format!("配置目录: {}", directory.display()),
        format!(
            "配置文件: {}（来源: {}）",
            path.display(),
            config_source_zh(resolved.source)
        ),
    )
}

fn resolve_or_report(explicit: Option<&Path>) -> Result<ResolvedConfigPath, String> {
    resolve_config_target(explicit)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| {
            format!(
                "无法确定配置路径：请设置 P2P_NET_CONFIG，或设置 XDG_CONFIG_HOME/HOME。{}",
                generic_next_step()
            )
        })
}

fn entry_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn prompt(label: &str) -> Result<String, String> {
    print!("{label}");
    io::stdout().flush().map_err(|error| error.to_string())?;
    let mut line = String::new();
    let read = io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| error.to_string())?;
    if read == 0 {
        return Ok(String::new());
    }
    Ok(line.trim().to_string())
}

fn init_error_text(error: ConfigInitError) -> String {
    match error {
        ConfigInitError::InvalidInvite(error) => format!("邀请码无效: {error}"),
        ConfigInitError::InvalidConfig(error) => format!("配置错误: {error}"),
        ConfigInitError::InvalidAddress(error) => format!("地址无效: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use net_core::config::{load_config, PeerConfig};
    use net_core::config_path::ConfigSource;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn unique_dir(tag: &str) -> PathBuf {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "p2p-net-config-cmd-{tag}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    fn ip(text: &str) -> VirtualIp {
        text.parse().expect("valid test ip")
    }

    /// Names of every entry in the config directory.
    fn dir_entries(path: &Path) -> Vec<String> {
        let dir = path.parent().expect("config has a parent");
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read config dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn init_role_prompt_accepts_one_and_two_only() {
        assert_eq!(parse_init_role("1").unwrap(), InitRole::Creator);
        assert_eq!(parse_init_role(" 2 ").unwrap(), InitRole::Joiner);
        for invalid in ["", "3", "creator"] {
            assert!(parse_init_role(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn creator_init_writes_only_config_toml() {
        let dir = unique_dir("creator");
        let path = dir.join("p2p-net").join("config.toml");

        let written = init_at(&path, InitRole::Creator, None, None).expect("init creator");

        assert_eq!(written, path);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(dir_entries(&path), vec!["config.toml".to_string()]);
        let config = load_config(&path).expect("load");
        assert_eq!(config.virtual_ip.to_string(), "10.77.0.1");
        assert!(config.peers.is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joiner_init_registers_only_the_given_address() {
        let dir = unique_dir("joiner");
        let path = dir.join("p2p-net").join("config.toml");

        init_at(&path, InitRole::Joiner, Some(ip("10.77.0.3")), None).expect("init joiner");

        assert_eq!(dir_entries(&path), vec!["config.toml".to_string()]);
        let config = load_config(&path).expect("load");
        assert_eq!(config.virtual_ip.to_string(), "10.77.0.3");
        assert!(config.peers.is_empty(), "config init writes no peers");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joiner_init_rejects_inviter_network_and_foreign_addresses() {
        let dir = unique_dir("bad-address");
        for address in ["10.77.0.1", "10.88.0.2", "10.77.1.2"] {
            let path = dir.join(address).join("config.toml");
            let error = init_at(&path, InitRole::Joiner, Some(ip(address)), None)
                .expect_err("invalid join address");
            assert!(error.contains("地址"), "{address}: {error}");
            assert!(!path.exists(), "{address}: no config written");
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn joiner_init_requires_an_address() {
        let dir = unique_dir("missing-address");
        let path = dir.join("config.toml");
        let error = init_at(&path, InitRole::Joiner, None, None).expect_err("address required");
        assert!(error.contains("地址"), "{error}");
        assert!(!path.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn creator_init_rejects_an_explicit_address() {
        let dir = unique_dir("creator-address");
        let path = dir.join("config.toml");
        let error =
            init_at(&path, InitRole::Creator, Some(ip("10.77.0.2")), None).expect_err("refused");
        assert!(error.contains("10.77.0.1"), "{error}");
        assert!(!path.exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn existing_config_is_never_overwritten() {
        let dir = unique_dir("exists");
        let path = dir.join("config.toml");
        fs::write(&path, "original").expect("pre-existing config");

        let error = init_at(&path, InitRole::Creator, None, None).expect_err("must refuse");

        assert!(error.contains("已存在"), "{error}");
        assert_eq!(fs::read_to_string(&path).expect("read"), "original");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn set_address_works_only_while_the_peer_table_is_empty() {
        let dir = unique_dir("set-address");
        let path = dir.join("p2p-net").join("config.toml");
        init_at(&path, InitRole::Joiner, Some(ip("10.77.0.2")), None).expect("init");

        let resolved = resolve_or_report(Some(&path)).expect("resolve");
        set_address_at(&resolved, ip("10.77.0.3"), None).expect("correct address");
        assert_eq!(
            load_config(&path).expect("load").virtual_ip,
            ip("10.77.0.3")
        );

        // Once a peer exists the node has joined; the address is settled.
        let mut config = load_config(&path).expect("load");
        config.peers.push(PeerConfig {
            virtual_ip: ip("10.77.0.1"),
            label: None,
        });
        net_core::config_store::write_config_atomic(&path, &config, None).expect("write peers");

        let error = set_address_at(&resolved, ip("10.77.0.4"), None).expect_err("joined");
        assert!(error.contains("加入"), "{error}");
        assert_eq!(
            load_config(&path).expect("load").virtual_ip,
            ip("10.77.0.3")
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn set_address_rejects_non_joinable_addresses() {
        let dir = unique_dir("set-address-invalid");
        let path = dir.join("config.toml");
        init_at(&path, InitRole::Joiner, Some(ip("10.77.0.2")), None).expect("init");
        let resolved = resolve_or_report(Some(&path)).expect("resolve");
        for address in ["10.77.0.1", "10.88.0.2"] {
            let error = set_address_at(&resolved, ip(address), None).expect_err("rejected");
            assert!(error.contains("地址"), "{address}: {error}");
        }
        assert_eq!(
            load_config(&path).expect("load").virtual_ip,
            ip("10.77.0.2")
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn show_prints_only_the_configuration() {
        let dir = unique_dir("show");
        let path = dir.join("config.toml");
        fs::write(&path, "[network]\nname = \"x\"\n").expect("config");

        let resolved = resolve_or_report(Some(&path)).expect("resolve");
        let text = show_text(&resolved).expect("show");

        assert!(text.contains("[network]"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn show_reports_a_missing_configuration_with_the_next_step() {
        let dir = unique_dir("show-missing");
        let resolved = resolve_or_report(Some(&dir.join("config.toml"))).expect("resolve");
        let error = show_text(&resolved).expect_err("missing config");
        assert!(error.contains("config init"), "{error}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn absolute_path_keeps_absolute_paths_and_fixes_relative_ones() {
        assert_eq!(
            absolute_path(Path::new("/tmp/x/config.toml")),
            PathBuf::from("/tmp/x/config.toml")
        );
        let relative = absolute_path(Path::new("config.toml"));
        assert!(relative.is_absolute(), "{relative:?}");
        assert!(relative.ends_with("config.toml"));
    }

    #[test]
    fn source_labels_are_chinese() {
        assert_eq!(
            config_source_zh(ConfigSource::Env),
            "环境变量 P2P_NET_CONFIG"
        );
        assert_eq!(config_source_zh(ConfigSource::Explicit), "显式 --config");
        assert_eq!(config_source_zh(ConfigSource::SudoCaller), "sudo 调用者");
        assert_eq!(config_source_zh(ConfigSource::CurrentUser), "当前用户");
    }

    #[test]
    fn explicit_config_is_reported_for_config_commands() {
        let dir = unique_dir("explicit");
        let path = dir.join("data").join("p2p-net").join("config.toml");
        let resolved = resolve_or_report(Some(&path)).expect("explicit path resolves");
        assert_eq!(resolved.path, path);
        assert_eq!(resolved.source, ConfigSource::Explicit);
        fs::remove_dir_all(&dir).ok();
    }

    fn resolved_at(source: ConfigSource, path: PathBuf) -> ResolvedConfigPath {
        ResolvedConfigPath {
            requested: path.clone(),
            path,
            source,
            directory: false,
        }
    }

    #[test]
    fn offline_ack_text_stays_config_only_then_points_at_a_later_invite() {
        let entry = net_core::reservation::Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.2"),
            JoinNonce::from_bytes([7; 8]),
            net_core::reservation::ReservationState::Acknowledged,
            true,
            2,
            2,
        );
        let text = offline_ack_text(&entry);
        assert!(
            text.contains("下一步（启动引擎后，连接阶段）"),
            "the connection-stage pointer must be clearly labelled:\n{text}"
        );
        let (config, next) = text
            .split_once("下一步")
            .expect("the follow-up connection step is separately labelled");
        assert!(config.contains("半确认"), "{text}");
        for forbidden in ["INVITE", "invite", "`join`", "连接阶段"] {
            assert!(
                !config.contains(forbidden),
                "offline acknowledgement must stay config-only: {forbidden:?}\n{text}"
            );
        }
        assert!(next.contains("启动引擎后"), "{text}");
        assert!(next.contains("连接阶段"), "{text}");
        assert!(next.contains("invite 10.77.0.2"), "{text}");
        assert!(next.contains("不会重新分配"), "{text}");
        assert!(
            !next.contains("已连接") && !next.contains("配对成功"),
            "offline acknowledgement must not imply a connection:\n{text}"
        );
    }

    #[test]
    fn reserve_and_config_init_text_stay_in_the_config_stage() {
        let dir = unique_dir("stage-text");
        let path = dir.join("config.toml");
        let resolved = resolved_at(ConfigSource::Explicit, path.clone());
        let outcome = OfflineReservation {
            reservation: net_core::reservation::Reservation::new(
                ip("10.77.0.1"),
                ip("10.77.0.2"),
                JoinNonce::from_bytes([7; 8]),
                net_core::reservation::ReservationState::Offered,
                true,
                1,
                1,
            ),
            credential: "p2pjoin1:TESTCREDENTIAL".to_string(),
        };

        let reserve = offline_reserve_text(&outcome, &reservation_path_for(&path));
        assert!(reserve.contains("p2pjoin1:TESTCREDENTIAL"), "{reserve}");
        assert!(reserve.contains("config init"), "{reserve}");
        for text in [
            reserve,
            next_step_text(&resolved, InitRole::Creator),
            next_step_text(&resolved, InitRole::Joiner),
        ] {
            for forbidden in ["INVITE", "`invite`", "`join`", "连接阶段"] {
                assert!(
                    !text.contains(forbidden),
                    "config-stage output must not contain {forbidden:?}:\n{text}"
                );
            }
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn offline_reserve_list_shows_active_and_released_tombstones() {
        let mut book = ReservationBook::new();
        book.merge(
            net_core::reservation::Reservation::new(
                ip("10.77.0.1"),
                ip("10.77.0.2"),
                JoinNonce::from_bytes([1; 8]),
                net_core::reservation::ReservationState::Offered,
                true,
                1,
                1,
            )
            .with_pending_broadcast(true),
        );
        book.merge(net_core::reservation::Reservation::new(
            ip("10.77.0.1"),
            ip("10.77.0.4"),
            JoinNonce::from_bytes([2; 8]),
            net_core::reservation::ReservationState::Released,
            true,
            2,
            2,
        ));

        let text = render_reservation_book(&book);
        assert!(text.contains("地址 10.77.0.2: 半预留（本机"), "{text}");
        assert!(text.contains("待广播"), "{text}");
        assert!(text.contains("地址 10.77.0.4: 已释放"), "{text}");
    }

    fn credential() -> JoinCredential {
        JoinCredential::new(
            ip("10.77.0.1"),
            ip("10.77.0.3"),
            vec![ip("10.77.0.1"), ip("10.77.0.2"), ip("10.77.0.3")],
            JoinNonce::from_bytes([4; 8]),
        )
        .expect("valid credential")
    }

    #[test]
    fn credential_init_writes_assigned_address_and_roster_without_the_credential() {
        let dir = unique_dir("credential");
        let path = dir.join("p2p-net").join("config.toml");

        init_credential_at(&path, &credential(), None).expect("credential init");

        assert_eq!(dir_entries(&path), vec!["config.toml".to_string()]);
        let config = load_config(&path).expect("load");
        assert_eq!(config.virtual_ip, ip("10.77.0.3"));
        let peers: Vec<VirtualIp> = config.peers.iter().map(|peer| peer.virtual_ip).collect();
        assert_eq!(peers, vec![ip("10.77.0.1"), ip("10.77.0.2")]);
        let text = fs::read_to_string(&path).expect("read raw");
        assert!(!text.contains("p2pjoin1:"), "credential must not be stored");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn credential_init_refuses_to_overwrite() {
        let dir = unique_dir("credential-exists");
        let path = dir.join("config.toml");
        fs::write(&path, "original").expect("seed");

        let error = init_credential_at(&path, &credential(), None).expect_err("must refuse");

        assert!(error.contains("已存在"), "{error}");
        assert_eq!(fs::read_to_string(&path).expect("read"), "original");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn start_and_init_commands_use_the_current_executable_and_explicit_config() {
        let exe = current_executable();
        let explicit = resolved_at(
            ConfigSource::Explicit,
            PathBuf::from("/data/p2p/config.toml"),
        );

        let start = start_command(&explicit);
        assert!(start.contains(&exe.display().to_string()), "{start}");
        assert!(start.contains("--config /data/p2p/config.toml"), "{start}");
        assert!(start.starts_with("sudo "), "{start}");

        let init = init_command(&explicit);
        assert!(init.contains(&exe.display().to_string()), "{init}");
        assert!(init.contains("config init"), "{init}");
        assert!(init.contains("--config /data/p2p/config.toml"), "{init}");
        assert!(next_step(&explicit).contains("--config /data/p2p/config.toml"));
    }

    #[test]
    fn a_default_xdg_callers_path_needs_no_explicit_config() {
        let sudo_caller = resolved_at(
            ConfigSource::SudoCaller,
            PathBuf::from("/home/alice/.config/p2p-net/config.toml"),
        );
        let start = start_command(&sudo_caller);
        assert_eq!(start, format!("sudo {}", current_executable().display()));
        assert!(!start.contains("--config"), "{start}");
    }

    #[test]
    fn missing_config_guidance_distinguishes_the_explicit_path_from_the_caller_path() {
        let explicit = resolved_at(
            ConfigSource::Explicit,
            PathBuf::from("/data/p2p/config.toml"),
        );
        let explicit_text = missing_config_guidance(&explicit);
        assert!(
            explicit_text.contains("指定路径下没有配置"),
            "{explicit_text}"
        );
        assert!(
            explicit_text.contains("--config /data/p2p/config.toml"),
            "{explicit_text}"
        );

        let caller = resolved_at(
            ConfigSource::SudoCaller,
            PathBuf::from("/home/alice/.config/p2p-net/config.toml"),
        );
        let caller_text = missing_config_guidance(&caller);
        assert!(caller_text.contains("未找到调用者配置"), "{caller_text}");
        assert!(!caller_text.contains("指定路径下没有配置"), "{caller_text}");
    }

    #[test]
    fn a_directory_target_is_normalized_before_init_writes() {
        let dir = unique_dir("dir-target");
        let requested = PathBuf::from(format!("{}/", dir.display()));

        let resolved = resolve_or_report(Some(&requested)).expect("resolve directory target");

        assert_eq!(resolved.path, dir.join("config.toml"));
        assert!(resolved.directory);
        assert!(
            !entry_exists(&resolved.path),
            "a bare directory must not be treated as an existing config"
        );
        assert!(directory_diagnostic(&resolved)
            .expect("directory diagnostic")
            .contains("配置目录"));

        let written =
            init_at(&resolved.path, InitRole::Creator, None, None).expect("init into directory");
        assert_eq!(written, dir.join("config.toml"));
        assert_eq!(mode(&dir.join("config.toml")), 0o600);
        assert_eq!(
            dir_entries(&dir.join("config.toml")),
            vec!["config.toml".to_string()],
            "config init must not create a pending file"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_existing_config_inside_a_directory_target_is_still_refused() {
        let dir = unique_dir("dir-exists");
        fs::write(dir.join("config.toml"), "original").expect("pre-existing config");
        let requested = PathBuf::from(format!("{}/", dir.display()));

        let resolved = resolve_or_report(Some(&requested)).expect("resolve directory target");
        assert!(entry_exists(&resolved.path));
        let error =
            init_at(&resolved.path, InitRole::Creator, None, None).expect_err("must refuse");

        assert!(error.contains("已存在"), "{error}");
        assert_eq!(
            fs::read_to_string(dir.join("config.toml")).expect("read"),
            "original"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_directory_with_a_trailing_slash_is_created_with_0700() {
        let parent = unique_dir("dir-new");
        let requested = PathBuf::from(format!("{}/nested/", parent.display()));

        let resolved = resolve_or_report(Some(&requested)).expect("resolve missing directory");
        assert_eq!(resolved.path, parent.join("nested").join("config.toml"));

        init_at(&resolved.path, InitRole::Creator, None, None).expect("init creates directory");

        assert_eq!(mode(&parent.join("nested")), 0o700);
        assert!(parent.join("nested").join("config.toml").is_file());
        fs::remove_dir_all(&parent).ok();
    }

    #[test]
    fn special_files_are_reported_as_unsupported_before_init() {
        let dir = unique_dir("special");
        let fifo = dir.join("config.toml");
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("path");
        // SAFETY: `mkfifo` only reads the NUL-terminated path and mode.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let error = resolve_or_report(Some(&fifo)).expect_err("unsupported path");

        assert!(error.contains("类型不支持"), "{error}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn config_path_output_distinguishes_the_directory_and_the_file() {
        let dir = unique_dir("path-output");
        let requested = PathBuf::from(format!("{}/", dir.display()));
        let resolved = resolve_or_report(Some(&requested)).expect("resolve directory target");

        let (directory, file) = path_lines(&resolved);

        assert!(directory.starts_with("配置目录: "), "{directory}");
        assert_eq!(directory, format!("配置目录: {}", dir.display()));
        assert!(file.starts_with("配置文件: "), "{file}");
        assert!(file.contains("config.toml"), "{file}");
        assert!(file.contains("显式 --config"), "{file}");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_target_has_no_directory_normalization_diagnostic() {
        let dir = unique_dir("path-file");
        let resolved = resolve_or_report(Some(&dir.join("custom.toml"))).expect("resolve file");

        assert!(directory_diagnostic(&resolved).is_none());
        let (directory, file) = path_lines(&resolved);
        assert_eq!(directory, format!("配置目录: {}", dir.display()));
        assert!(file.contains("custom.toml"), "{file}");
        fs::remove_dir_all(&dir).ok();
    }
}
