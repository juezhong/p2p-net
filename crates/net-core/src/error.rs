//! Error model and exit-code mapping (SPEC §6.5 and §10.1).

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use crate::config::VirtualIp;
use crate::redact::Redaction;

/// Configuration errors. Every variant maps to CLI exit code 2.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigError {
    /// Reading the config file failed.
    #[error("I/O error reading config: {0}")]
    Io(String),
    /// TOML syntax or a value had the wrong shape.
    #[error("invalid TOML: {0}")]
    Parse(String),
    /// An unrecognized field was present (`deny_unknown_fields`).
    #[error("unknown configuration field: {0}")]
    UnknownField(String),
    /// A virtual IP was the network or broadcast address of its /24.
    #[error("virtual IP {0} is a network or broadcast address")]
    NetworkOrBroadcast(Ipv4Addr),
    /// A peer was outside the local /24 subnet.
    #[error("peer {0} is not in the local /24 subnet")]
    PeerNotInSubnet(Ipv4Addr),
    /// A peer used the same address as this node.
    #[error("peer {0} equals the local virtual IP")]
    PeerIsSelf(Ipv4Addr),
    /// An explicit `invite <IP>` named an address that is neither a configured
    /// peer nor a live temporary reservation. New members must use bare
    /// `invite` so the actor allocates the next address.
    #[error("peer {0} is not configured; use bare `invite` to allocate a new address")]
    PeerNotConfigured(Ipv4Addr),
    /// Two peers shared one virtual IP.
    #[error("duplicate peer {0}")]
    DuplicatePeer(Ipv4Addr),
    /// More than [`crate::config::MAX_PEERS`] peers were configured.
    #[error("too many peers: {0} (maximum 8)")]
    TooManyPeers(usize),
    /// No eligible host remains in the virtual subnet.
    #[error("virtual address space exhausted: no available host in 10.77.0.0/24")]
    AddressExhausted,
    /// The prefix length was not 24.
    #[error("unsupported prefix length {0}; v0.1 requires /24")]
    UnsupportedPrefixLen(u8),
    /// The MTU was outside 576..=1160.
    #[error("MTU {0} out of range 576..=1160")]
    MtuOutOfRange(u16),
    /// The TUN interface name was empty, too long, or contained `/` or whitespace.
    #[error(
        "invalid tun interface name {0:?}: must be 1..=15 characters without '/' or whitespace"
    )]
    InvalidTunName(String),
    /// A configuration file path was unsafe (for example a symlink).
    #[error("unsafe configuration path: {0}")]
    UnsafePath(String),
    /// The address book could not be persisted after the peer connected.
    #[error("{0}")]
    Persist(String),
    /// The persistent reservation file could not be read, parsed or written.
    ///
    /// Allocation is blocked until the operator repairs or explicitly removes
    /// the file; it is never treated as "no reservations" (ticket 033).
    #[error("reservation store unavailable: {0}")]
    ReservationStore(String),
    /// An explicit reservation command referenced a missing or inconsistent
    /// reservation.
    #[error("reservation error: {0}")]
    Reservation(String),
    /// Text that should have been an IPv4 address was not one.
    ///
    /// Deliberately carries no copy of the input: the user may have pasted a
    /// full credential or pairing text by mistake.
    #[error("invalid IPv4 address")]
    InvalidAddress,
    /// An explicit local display name was rejected (ticket 041).
    ///
    /// The message never echoes control characters or a raw over-long value;
    /// callers pass a short explanation.
    #[error("invalid peer name: {0}")]
    InvalidPeerName(String),
    /// A local rename named an address that is not a configured peer.
    #[error("peer {0} is not configured; only configured peers can be renamed")]
    NotConfiguredPeer(Ipv4Addr),
    /// A membership-policy action was refused: the actor is not the network
    /// creator, a removed/left identity tried to re-claim its place, or the
    /// creator tried to leave the network ownerless (ticket 22).
    #[error("membership refused: {0}")]
    Membership(String),
}

/// Errors from the config-stage join credential/receipt (ticket 030).
///
/// No variant stores the credential or receipt text: errors are shown on the
/// terminal and may be logged, while the texts must stay out of both.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    /// Missing prefix, bad base64url, or a payload of the wrong length.
    #[error("malformed credential text")]
    Malformed,
    /// The payload version is not [`crate::credential::CREDENTIAL_VERSION`].
    #[error("unsupported credential version {0}")]
    UnsupportedVersion(u8),
    /// The payload names a network other than the fixed v0.1 network.
    #[error("unsupported credential network {0}")]
    UnsupportedNet(u8),
    /// An address was outside `10.77.0.0/24`, a network/broadcast address, or
    /// an assigned address outside `.2`–`.254`.
    #[error("invalid address in credential")]
    InvalidAddress,
    /// The roster was empty, too large, duplicated, or missing a required IP.
    #[error("invalid roster: {0}")]
    InvalidRoster(&'static str),
    /// Reading OS randomness failed.
    #[error("cannot read random bytes: {0}")]
    Random(String),
}

impl ConfigError {
    /// Stable machine-readable category used by the CLI.
    pub fn category(&self) -> &'static str {
        "config"
    }
}

/// TUN device and capability errors. These map to exit code 3.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunError {
    /// Missing `CAP_NET_ADMIN` or an `EPERM`/`EACCES` failure.
    #[error("missing CAP_NET_ADMIN (or permission denied) for /dev/net/tun")]
    Permission,
    /// The interface name already exists and is owned by something else.
    #[error("TUN interface is busy or already exists")]
    DeviceBusy,
    /// The adapter address did not reach `Preferred` within 5 seconds (Windows).
    #[error("TUN address did not become preferred within 5 seconds")]
    AddressNotReady,
    /// `GetIpInterfaceEntry` did not read back the MTU just written (Windows).
    #[error("TUN MTU mismatch: expected {expected}, read back {actual}")]
    MtuMismatch {
        /// MTU written with `SetIpInterfaceEntry`.
        expected: u32,
        /// MTU returned by `GetIpInterfaceEntry`.
        actual: u32,
    },
    /// Any other I/O failure.
    #[error("TUN I/O error: {0}")]
    Io(String),
}

/// Route manipulation errors. These map to exit code 3.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteError {
    /// Adding the virtual-subnet route failed.
    #[error("failed to add route: {0}")]
    AddFailed(String),
    /// Removing the virtual-subnet route failed.
    #[error("failed to remove route: {0}")]
    RemoveFailed(String),
    /// A route for the subnet already exists and does not point at our TUN.
    #[error("route conflict: {0}")]
    Conflict(String),
}

/// Pairing and authentication errors. These map to exit code 5.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingError {
    /// The remote side rejected pairing, or the operator rejected the local
    /// confirmation.
    #[error("配对已被拒绝；请确认双方使用同一对 INVITE/REPLY 后重试")]
    Rejected,
    /// Pairing timed out.
    ///
    /// Retained for wire compatibility; manual pairing no longer has an
    /// application-level timeout, so this variant is not produced.
    #[error("pairing timed out")]
    Timeout,
    /// The comparison codes did not match.
    #[error("comparison code mismatch")]
    CodeMismatch,
    /// Pairing text could not be decoded.
    #[error("invalid pairing text: {0}")]
    InvalidText(String),
    /// Both sides configured the same virtual IP.
    #[error("virtual IP conflict: both sides use {0}")]
    Conflict(VirtualIp),
    /// The peer IP in the pairing text did not match the requested peer.
    #[error("peer mismatch: expected {expected}, got {actual}")]
    PeerMismatch {
        /// Virtual IP the user asked to pair with.
        expected: VirtualIp,
        /// Virtual IP found in the pairing envelope.
        actual: VirtualIp,
    },
    /// There is no live pairing session for this peer.
    #[error("配对会话已取消或不存在；请重新执行 invite（邀请方）或 join（加入方）")]
    NoActiveSession,
    /// The session exists but the requested step is not ready yet.
    #[error("配对尚未就绪：{0}")]
    NotReady(String),
    /// The peer already has an active (or connecting) session.
    #[error("peer 已有活动会话；请先执行 disconnect，再重新配对")]
    AlreadyConnected,
    /// The peer has no session that could be disconnected.
    #[error("peer 未连接；无需 disconnect。如需重新配对，请执行 invite")]
    NotConnected,
    /// The SDK rejected a REPLY and consumed the one-time creator state.
    ///
    /// Envelope-level errors are retryable, but the SDK's `PendingCreator` is
    /// consumed by `receive_reply_now` even on failure. The inviter must
    /// generate a fresh INVITE; the same INVITE cannot be retried.
    #[error(
        "SDK 已拒绝该 REPLY，本次 INVITE 的一次性状态已消耗；请重新执行 invite 生成新的 INVITE，并让加入方重新 join"
    )]
    FreshInviteRequired,
}

/// Transport/link errors.
///
/// `NoDirectPath` maps to exit code 4; all other variants map to 6.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportError {
    /// No direct path exists and no relay fallback is allowed.
    #[error("no direct path to peer")]
    NoDirectPath,
    /// The target member identity is not in the local member directory, so no
    /// identity-aware direct path can be confirmed (ticket 24). Distinct from
    /// [`Self::NoDirectPath`] (known target whose common online members were
    /// all exhausted) and from "no common member online" (manual exchange).
    #[error("target member is unreachable: not in the local member directory")]
    Unreachable,
    /// The peer/link does not support QUIC DATAGRAM.
    #[error("QUIC DATAGRAM is unsupported on this link")]
    DatagramUnsupported,
    /// The link/session was closed.
    #[error("link closed")]
    LinkClosed,
    /// The effective MTU is below the v0.1 minimum.
    #[error("effective MTU is below 576 bytes")]
    MtuTooSmall,
    /// The bootstrap QUIC was lost and no new authenticated generation arrived
    /// within the terminal window (ticket 050, SPEC §9.4).
    ///
    /// This does not mean the peer deliberately left: the engine stops
    /// retrying a session that can no longer recover without a manual
    /// re-pair. The user-visible text must say the peer may be unreachable or
    /// restarted and that pairing again is required.
    #[error("对端不可达或可能已重启，需要重新配对")]
    ReconnectExhausted,
}

/// Per-packet routing errors. These map to exit code 6.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacketError {
    /// The packet exceeds the effective MTU.
    #[error("packet is too large")]
    TooLarge,
    /// No peer matches the destination virtual IP.
    #[error("unknown destination")]
    UnknownDestination,
}

/// Stable, user-facing error shape shared by the embedded engine, the IPC
/// layer and the GUI (SPEC §18.4.4).
///
/// `code` and `category` are the API contract; `message_zh` is display text and
/// may change without a protocol bump. `detail` is already redacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiError {
    /// Stable machine-readable code, for example `tun.permission`.
    pub code: String,
    /// Coarse category: config/tun/route/pairing/transport/packet/engine.
    pub category: String,
    /// Human-readable Chinese message, safe to display directly.
    pub message_zh: String,
    /// Optional folded detail, always redacted.
    pub detail: Option<String>,
}

impl UiError {
    /// Build one stable error.
    pub fn new(
        code: impl Into<String>,
        category: impl Into<String>,
        message_zh: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            code: code.into(),
            category: category.into(),
            message_zh: message_zh.into(),
            detail,
        }
    }
}

impl std::fmt::Display for UiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message_zh)?;
        if let Some(detail) = &self.detail {
            write!(f, "（{detail}）")?;
        }
        Ok(())
    }
}

/// Map configuration errors onto stable UI codes (SPEC §18.4.4).
fn config_ui(error: &ConfigError) -> (&'static str, &'static str, &'static str) {
    match error {
        ConfigError::Io(_) => ("config.io", "config", "读取或写入配置文件失败"),
        ConfigError::Persist(_) => ("config.persist", "config", "配置无法保存"),
        ConfigError::ReservationStore(_) | ConfigError::Reservation(_) => (
            "config.reservation_store",
            "config",
            "预留文件不可用或预留操作失败",
        ),
        ConfigError::Parse(_) | ConfigError::UnknownField(_) => {
            ("config.invalid", "config", "配置文件语法无效")
        }
        ConfigError::Membership(_) => ("config.membership", "config", "成员权限操作被拒绝"),
        ConfigError::NetworkOrBroadcast(_)
        | ConfigError::PeerNotInSubnet(_)
        | ConfigError::PeerIsSelf(_)
        | ConfigError::PeerNotConfigured(_)
        | ConfigError::DuplicatePeer(_)
        | ConfigError::TooManyPeers(_)
        | ConfigError::AddressExhausted
        | ConfigError::UnsupportedPrefixLen(_)
        | ConfigError::MtuOutOfRange(_)
        | ConfigError::InvalidTunName(_)
        | ConfigError::UnsafePath(_)
        | ConfigError::InvalidAddress
        | ConfigError::InvalidPeerName(_)
        | ConfigError::NotConfiguredPeer(_) => ("config.invalid", "config", "配置内容无效"),
    }
}

/// Top-level error for `net-core`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetError {
    /// Configuration error.
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    /// TUN/permission error.
    #[error("TUN error: {0}")]
    Tun(#[from] TunError),
    /// Route manipulation error.
    #[error("route error: {0}")]
    Route(#[from] RouteError),
    /// Pairing/authentication error.
    #[error("pairing error: {0}")]
    Pairing(#[from] PairingError),
    /// Transport/link error.
    #[error("transport error: {0}")]
    Transport(#[from] TransportError),
    /// Packet routing error.
    #[error("packet error: {0}")]
    Packet(#[from] PacketError),
    /// Internal/unexpected error.
    #[error("internal error: {0}")]
    Internal(String),
    /// The embedded actor/engine is no longer running (SPEC §18.4.4).
    ///
    /// This is a typed variant rather than an `Internal` string match so the
    /// stable `engine.not_running` mapping cannot drift with the message text.
    #[error("internal error: {0}")]
    EngineNotRunning(String),
}

/// Prefix that marks an internal error raised by the panic guard (SPEC §10.5).
///
/// Ordinary [`NetError::Internal`] values (for example a rejected command) are
/// not fatal; only errors carrying this prefix stop `run` with exit code 7.
const FATAL_PANIC_PREFIX: &str = "fatal internal error (panic): ";

impl NetError {
    /// Build the fatal internal error emitted after a caught task panic.
    pub fn fatal_panic(message: impl Into<String>) -> Self {
        NetError::Internal(format!("{FATAL_PANIC_PREFIX}{}", message.into()))
    }

    /// Whether this error came from the panic guard and must stop the process.
    pub fn is_fatal_panic(&self) -> bool {
        matches!(self, NetError::Internal(message) if message.starts_with(FATAL_PANIC_PREFIX))
    }

    /// Map an error to the CLI exit code defined in SPEC §10.1.
    pub fn exit_code(&self) -> i32 {
        match self {
            NetError::Config(_) => 2,
            NetError::Tun(_) | NetError::Route(_) => 3,
            NetError::Transport(TransportError::NoDirectPath) => 4,
            NetError::Pairing(_) => 5,
            NetError::Transport(_) | NetError::Packet(_) => 6,
            NetError::Internal(_) | NetError::EngineNotRunning(_) => 7,
        }
    }

    /// Stable machine-readable category used by the CLI and logs.
    pub fn category(&self) -> &'static str {
        match self {
            NetError::Config(_) => "config",
            NetError::Tun(_) => "tun",
            NetError::Route(_) => "route",
            NetError::Pairing(_) => "pairing",
            NetError::Transport(_) => "transport",
            NetError::Packet(_) => "packet",
            NetError::Internal(_) | NetError::EngineNotRunning(_) => "internal",
        }
    }

    /// Convert to the stable [`UiError`] shape consumed by the engine IPC and
    /// GUI (SPEC §18.4.4).
    ///
    /// The detail string reuses the existing [`Redaction`] policy, so a public
    /// endpoint or port is hidden before it can reach the UI.
    pub fn ui(&self) -> UiError {
        let detail = Some(Redaction::new(false).text(&self.to_string()).to_string());
        let (code, category, message_zh) = match self {
            NetError::Config(error) => config_ui(error),
            NetError::Tun(error) => match error {
                TunError::Permission => {
                    ("tun.permission", "tun", "缺少管理员权限，无法创建虚拟网卡")
                }
                TunError::DeviceBusy => ("tun.device_busy", "tun", "虚拟网卡已被占用"),
                TunError::AddressNotReady => {
                    ("tun.address_not_ready", "tun", "虚拟网卡地址尚未就绪")
                }
                TunError::MtuMismatch { .. } => {
                    ("tun.mtu_mismatch", "tun", "虚拟网卡 MTU 读回不一致")
                }
                TunError::Io(_) => ("tun.io", "tun", "虚拟网卡读写出错"),
            },
            NetError::Route(error) => match error {
                RouteError::AddFailed(_) => ("route.add_failed", "route", "添加虚拟子网路由失败"),
                RouteError::RemoveFailed(_) => {
                    ("route.remove_failed", "route", "删除虚拟子网路由失败")
                }
                RouteError::Conflict(_) => ("route.conflict", "route", "路由与现有配置冲突"),
            },
            NetError::Pairing(error) => match error {
                PairingError::Rejected => ("pairing.rejected", "pairing", "对端拒绝了配对"),
                PairingError::Timeout => ("pairing.timeout", "pairing", "配对超时"),
                PairingError::CodeMismatch => ("pairing.code_mismatch", "pairing", "比较码不一致"),
                PairingError::InvalidText(_) => ("pairing.invalid_text", "pairing", "配对文本无效"),
                PairingError::Conflict(_) => ("pairing.conflict", "pairing", "虚拟地址冲突"),
                PairingError::PeerMismatch { .. } => {
                    ("pairing.peer_mismatch", "pairing", "配对地址不匹配")
                }
                PairingError::NoActiveSession => (
                    "pairing.no_active_session",
                    "pairing",
                    "没有进行中的配对会话",
                ),
                PairingError::NotReady(_) => ("pairing.not_ready", "pairing", "配对尚未就绪"),
                PairingError::AlreadyConnected => {
                    ("pairing.already_connected", "pairing", "对端已有活动会话")
                }
                PairingError::NotConnected => ("pairing.not_connected", "pairing", "对端未连接"),
                PairingError::FreshInviteRequired => (
                    "pairing.fresh_invite_required",
                    "pairing",
                    "需要重新生成连接 INVITE",
                ),
            },
            NetError::Transport(error) => match error {
                TransportError::NoDirectPath => (
                    "transport.no_direct_path",
                    "transport",
                    "无法建立直连路径（不回退中继）",
                ),
                TransportError::Unreachable => (
                    "transport.unreachable",
                    "transport",
                    "目标成员不在本机成员目录中（不可达）；请完成目录同步或手动交换连接信息",
                ),
                TransportError::DatagramUnsupported => (
                    "transport.datagram_unsupported",
                    "transport",
                    "链路不支持数据报",
                ),
                TransportError::LinkClosed => ("transport.link_closed", "transport", "链路已关闭"),
                TransportError::MtuTooSmall => {
                    ("transport.mtu_too_small", "transport", "有效 MTU 过小")
                }
                TransportError::ReconnectExhausted => (
                    "transport.reconnect_exhausted",
                    "transport",
                    "对端不可达或可能已重启，需要重新配对",
                ),
            },
            NetError::Packet(error) => match error {
                PacketError::TooLarge => ("packet.too_large", "packet", "数据包超过有效 MTU"),
                PacketError::UnknownDestination => (
                    "packet.unknown_destination",
                    "packet",
                    "目标地址不在地址簿中",
                ),
            },
            NetError::Internal(_) => {
                if self.is_fatal_panic() {
                    ("engine.runtime_fatal", "engine", "引擎发生致命内部错误")
                } else {
                    ("engine.internal", "engine", "引擎内部错误")
                }
            }
            NetError::EngineNotRunning(_) => ("engine.not_running", "engine", "引擎未运行或已停止"),
        };
        UiError::new(code, category, message_zh, detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_errors() -> Vec<(NetError, i32)> {
        vec![
            (NetError::Config(ConfigError::MtuOutOfRange(500)), 2),
            (NetError::Tun(TunError::Permission), 3),
            (NetError::Tun(TunError::DeviceBusy), 3),
            (NetError::Tun(TunError::AddressNotReady), 3),
            (
                NetError::Tun(TunError::MtuMismatch {
                    expected: 1160,
                    actual: 1500,
                }),
                3,
            ),
            (NetError::Route(RouteError::AddFailed("x".into())), 3),
            (NetError::Route(RouteError::Conflict("x".into())), 3),
            (NetError::Route(RouteError::RemoveFailed("x".into())), 3),
            (NetError::Transport(TransportError::NoDirectPath), 4),
            (NetError::Transport(TransportError::Unreachable), 6),
            (NetError::Pairing(PairingError::Timeout), 5),
            (NetError::Pairing(PairingError::CodeMismatch), 5),
            (NetError::Pairing(PairingError::Rejected), 5),
            (NetError::Pairing(PairingError::NoActiveSession), 5),
            (
                NetError::Pairing(PairingError::NotReady("not ready".into())),
                5,
            ),
            (NetError::Pairing(PairingError::AlreadyConnected), 5),
            (NetError::Pairing(PairingError::NotConnected), 5),
            (NetError::Pairing(PairingError::FreshInviteRequired), 5),
            (NetError::Transport(TransportError::LinkClosed), 6),
            (NetError::Transport(TransportError::DatagramUnsupported), 6),
            (NetError::Transport(TransportError::MtuTooSmall), 6),
            (NetError::Transport(TransportError::ReconnectExhausted), 6),
            (NetError::Packet(PacketError::TooLarge), 6),
            (NetError::Internal("boom".into()), 7),
            (NetError::EngineNotRunning("stopped".into()), 7),
        ]
    }

    #[test]
    fn exit_codes_match_spec_10_1() {
        for (err, expected) in all_errors() {
            assert_eq!(err.exit_code(), expected, "wrong exit code for {err:?}");
        }
    }

    #[test]
    fn categories_are_stable() {
        let expected = [
            ("config", NetError::Config(ConfigError::MtuOutOfRange(500))),
            ("tun", NetError::Tun(TunError::Permission)),
            ("route", NetError::Route(RouteError::AddFailed("x".into()))),
            ("pairing", NetError::Pairing(PairingError::CodeMismatch)),
            (
                "transport",
                NetError::Transport(TransportError::NoDirectPath),
            ),
            ("packet", NetError::Packet(PacketError::TooLarge)),
            ("internal", NetError::Internal("boom".into())),
            ("internal", NetError::EngineNotRunning("stopped".into())),
        ];
        for (category, err) in expected {
            assert_eq!(err.category(), category);
        }
        assert_eq!(ConfigError::MtuOutOfRange(500).category(), "config");
    }

    #[test]
    fn only_panic_guard_errors_are_fatal() {
        let error = NetError::fatal_panic("peer task panicked");
        assert!(error.is_fatal_panic());
        assert_eq!(error.exit_code(), 7);
        assert!(!NetError::Internal("ordinary command failure".into()).is_fatal_panic());
        assert!(!NetError::Tun(TunError::Io("closed".into())).is_fatal_panic());
    }

    #[test]
    fn user_correctable_pairing_errors_are_actionable_chinese() {
        let cases = [
            (
                NetError::Pairing(PairingError::NoActiveSession),
                "重新执行 invite",
            ),
            (
                NetError::Pairing(PairingError::AlreadyConnected),
                "先执行 disconnect",
            ),
            (NetError::Pairing(PairingError::NotConnected), "peer 未连接"),
            (
                NetError::Pairing(PairingError::FreshInviteRequired),
                "新的 INVITE",
            ),
            (
                NetError::Pairing(PairingError::NotReady("地址簿尚未合并".into())),
                "地址簿尚未合并",
            ),
        ];
        for (error, needle) in cases {
            assert_eq!(error.exit_code(), 5, "{error:?}");
            assert!(
                error.to_string().contains(needle),
                "{error:?} must mention {needle}"
            );
        }
    }

    #[test]
    fn ui_codes_and_categories_are_stable() {
        let cases = [
            (
                NetError::Config(ConfigError::Parse("bad toml".into())),
                "config.invalid",
                "config",
            ),
            (
                NetError::Config(ConfigError::Io("permission denied".into())),
                "config.io",
                "config",
            ),
            (
                NetError::Config(ConfigError::ReservationStore("corrupt".into())),
                "config.reservation_store",
                "config",
            ),
            (NetError::Tun(TunError::Permission), "tun.permission", "tun"),
            (
                NetError::Tun(TunError::DeviceBusy),
                "tun.device_busy",
                "tun",
            ),
            (
                NetError::Tun(TunError::AddressNotReady),
                "tun.address_not_ready",
                "tun",
            ),
            (
                NetError::Tun(TunError::MtuMismatch {
                    expected: 1160,
                    actual: 1500,
                }),
                "tun.mtu_mismatch",
                "tun",
            ),
            (
                NetError::Route(RouteError::Conflict("taken".into())),
                "route.conflict",
                "route",
            ),
            (
                NetError::Pairing(PairingError::NoActiveSession),
                "pairing.no_active_session",
                "pairing",
            ),
            (
                NetError::Transport(TransportError::NoDirectPath),
                "transport.no_direct_path",
                "transport",
            ),
            (
                NetError::Transport(TransportError::ReconnectExhausted),
                "transport.reconnect_exhausted",
                "transport",
            ),
            (
                NetError::Transport(TransportError::Unreachable),
                "transport.unreachable",
                "transport",
            ),
            (
                NetError::Packet(PacketError::TooLarge),
                "packet.too_large",
                "packet",
            ),
            (
                NetError::EngineNotRunning("engine actor is not running".into()),
                "engine.not_running",
                "engine",
            ),
            (
                NetError::fatal_panic("peer task panicked"),
                "engine.runtime_fatal",
                "engine",
            ),
        ];
        for (error, code, category) in cases {
            let ui = error.ui();
            assert_eq!(ui.code, code, "{error:?}");
            assert_eq!(ui.category, category, "{error:?}");
            assert!(!ui.message_zh.is_empty(), "{error:?}");
            assert!(ui.detail.is_some(), "{error:?}");
        }
    }

    #[test]
    fn ui_detail_is_redacted() {
        let error = NetError::Config(ConfigError::Io(
            "connect 203.0.113.7:51820 failed".to_string(),
        ));
        let ui = error.ui();
        let detail = ui.detail.expect("detail");
        assert!(!detail.contains("203.0.113.7"), "{detail}");
        assert!(!detail.contains("51820"), "{detail}");
    }

    #[test]
    fn ui_error_serializes_the_ipc_shape() {
        let ui = NetError::Tun(TunError::Permission).ui();
        assert_eq!(
            serde_json::to_value(&ui).unwrap(),
            serde_json::json!({
                "code": "tun.permission",
                "category": "tun",
                "message_zh": "缺少管理员权限，无法创建虚拟网卡",
                "detail": "TUN error: missing CAP_NET_ADMIN (or permission denied) for /dev/net/tun"
            })
        );
    }
}
