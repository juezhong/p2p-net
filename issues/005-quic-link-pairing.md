---
id: 005
title: QuicDatagramLink 与配对编排
status: open
blocked_by: [001]
blocks: [004, 006, 007]
assignee:
---

# QuicDatagramLink 与配对编排（M2）

依据：[docs/SPEC.md](../docs/SPEC.md) §5、§6.3、§6.4、§6.5、§9.1、§15；SDK ADR-0004。

## SDK 事实（只读参考）

- `p2p-sdk` 0.2.0，本地绝对路径依赖。入口：`begin_creator_auto` / `begin_joiner_auto`（或显式 `begin_creator(&[iface:0], &stun, now, validity)` / `begin_joiner`）、`PendingCreator::receive_reply_now`、`ReadyCreator|ReadyJoiner::{comparison_code, confirmation, connect_transport_with_tuning}`。
- `ConnectedTransportPeer::manage_link_with_options(LinkOptions { prefer_shared_path: true })` → `ManagedAuthenticatedLink`，每轮重连沿用选项；`subscribe()` → `watch::Receiver<ManagedLinkStatus>`；`max_datagram_size()`；`shutdown()`。
- 公开的 `quinn::Connection` 来自 `ManagedLinkStatus.connection` 或 `ManagedAuthenticatedLink::current()`；`send_datagram(Bytes)` 非阻塞、满时丢旧；`read_datagram()` 异步。
- 参考实现：`p2p-sdk/src/direct_peer.rs` 的 loopback 测试（`begin_creator(&[127.0.0.1:0], &[], now, 1200)` + `tokio::join!` 两端 `connect_transport`）与本仓 `docs/SPEC.md` §15。

## 交付

1. `crates/net-core/src/pairing.rs`
   - 信封格式 `p2pnet1:<base64(JSON)>`，JSON：`{"sdk": "<原始 INVITE/REPLY>", "ip": "<本端虚拟 IP>"}`；编码/解码函数公开给 CLI，纯单元可测。
   - `Pairing` 状态机持有 SDK 的 `PendingCreator`/`ReadyCreator`/`ReadyJoiner` 与 `ManualConfirmation`（SDK 类型不进入公开签名）：
     ```rust
     impl Pairing {
         // 生产路径：自动枚举本机接口并使用默认 STUN 发现。
         pub async fn create(peer: VirtualIp, self_ip: VirtualIp) -> Result<(Self, String), NetError>;
         pub async fn join(invite: &str, peer: VirtualIp, self_ip: VirtualIp) -> Result<(Self, String), NetError>;
         // 可控路径：显式接口/STUN，供 loopback 测试与 netns 测试（004）使用；
         // 生产路径委托给这两个函数。
         pub async fn create_with(
             peer: VirtualIp, self_ip: VirtualIp,
             local_interfaces: &[std::net::SocketAddr], stun: &[std::net::SocketAddr],
         ) -> Result<(Self, String), NetError>;
         pub async fn join_with(
             invite: &str, peer: VirtualIp, self_ip: VirtualIp,
             local_interfaces: &[std::net::SocketAddr], stun: &[std::net::SocketAddr],
         ) -> Result<(Self, String), NetError>;
         pub fn submit_reply(&mut self, reply: &str) -> Result<(), NetError>;
         pub fn comparison_code(&self) -> Option<&str>;
         pub fn confirm(&mut self) -> Result<(), NetError>;
         pub async fn connect(self, tuning: TransportTuning) -> Result<std::sync::Arc<ConnectedTransportPeer>, NetError>;
     }
     ```
     说明：SDK 类型（`PendingCreator`/`ReadyCreator`/`ReadyJoiner`/`ConnectedTransportPeer`）只作为私有字段或 `connect` 的返回值出现；`_with` 返回的文本同样带 p2pnet1 信封。
   - 规则：解码信封时版本/JSON/base64 错误 → `PairingError::InvalidText`；对端 `ip` 等于本端 → `Conflict`；不等于命令中的 peer IP → `PeerMismatch`；SDK `DirectPeerError::Confirmation` → `CodeMismatch`，`ManualSignal` → `InvalidText`，`NoDirectPath` → `Transport(NoDirectPath)`，其余连接类 → `Transport(LinkClosed)`（不要把所有失败报成 NoDirectPath）。
   - `confirm()` 只确认已展示的比较码；人类核对由 CLI 的显式 `--confirm` 承担。未 ready 时 `confirm` 报错。
2. `crates/net-core/src/sdk_link.rs`
   - `QuicDatagramLink::new(peer: &Arc<ConnectedTransportPeer>, tuning: &TransportTuning) -> Result<Self, NetError>`：用 `LinkOptions { prefer_shared_path: true }` 创建 managed link，订阅状态。
   - 实现 001 的 `PacketLink`：
     - `max_packet_size()` = 当前 `max_datagram_size()`，未连接返回 0；
     - `try_send` 映射 `TooLarge → TooLarge`、`ConnectionLost/Disabled/UnsupportedByPeer → Closed/Unsupported`；
     - `recv` 在连接断开后等待同一 managed link 的下一代 `Connected`，只有 `Closed/AuthenticationFailed` 才返回错误；
     - `subscribe_state` 把 `ManagedLinkStatus` 映射成 `LinkState`（`Connecting/Connected{generation}/Reconnecting{generation}/Closed`）；
     - `stats` 维护发送/接收包与字节计数；`shutdown` 调用 managed link 的 shutdown。
   - 建链后 `max_datagram_size() == None` → 返回 `NetError::Transport(DatagramUnsupported)`，不尝试 Stream 回退。
   - `TransportTuning`：只设置 `datagram_send_buffer_size = 64 KiB`、`datagram_receive_buffer_size = 256 KiB`，其余默认；非法值不得静默忽略。
3. 测试
   - 信封单元：roundtrip、错误前缀、坏 base64/JSON、Conflict、PeerMismatch。
   - loopback 集成（`#[tokio::test]`，60 s 超时）：按 SDK 测试配方用 `127.0.0.1:0` + 空 STUN 完成 creator/joiner 配对与确认，`tokio::join!` 建链；两端 `QuicDatagramLink` 双向发送任意 ≥20 字节 payload 并收到；断言 `max_packet_size() >= 576` 且 `max_datagram_size` 为 `Some`；shutdown 后任务退出。
   - 不需要 root、TUN 或真实网络。若 loopback 在本机不稳定，记录失败原因，不得改成 mock 冒充 SDK 验证。

## 验收

- `cargo test --workspace` 中 loopback 用例真实通过；`cargo clippy --workspace --all-targets -- -D warnings`、fmt 通过。
- 公开 API 不出现 `quinn`/`p2p_sdk` 类型（`Pairing`/`QuicDatagramLink` 内部持有即可）。

## 备注

- `net-core` 的 Cargo.toml 通过 workspace 依赖使用 `p2p-sdk`；`net-cli` 不得直接依赖 SDK。
- 真实 NAT、NAT 映射变化后的重连属于手工验收，不在本票声称完成。
