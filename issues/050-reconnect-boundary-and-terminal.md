---
id: 050
title: 明确 Reconnecting 的能力边界与终止出口
status: closed
blocked_by: []
blocks: []
assignee: Claude Code
---

# 明确 Reconnecting 的能力边界与终止出口

## 背景

rc.10 真机验收中用户提出两个问题：

1. 对端引擎被 `SIGKILL` 后，A 没有显示“重连中”（检测时延见票 049）；
2. 即使进入“重连中”，它真的能重连吗？B 重新启动引擎后能自动恢复吗？此前不都是手动配对吗？

当前实现的能力边界（代码事实）：

- `p2p-sdk` 的 managed link 在每一轮重连时复用同一个 `ConnectedTransportPeer`：
  - 邀请方/拨号方重新拨 `self.bootstrap.remote_address()`（`p2p-sdk/src/transport_session.rs:356-397`）；
  - 加入方/接受方在原 bootstrap endpoint 上 `accept_link`，用内存中的 `SessionCredentials` 与 `ReplayGuard` 重新认证（`p2p-sdk/src/transport_session.rs:401-439`）；
  - 重试循环无次数上限，退避上限 5 秒（`p2p-sdk/src/transport_session.rs:228-297`）。
- `net-core` 不自己重拨，只观察 SDK 状态（`crates/net-core/src/sdk_link.rs:643-650`）；SPEC §9.4 明确“SDK managed link 无限退避重连，`net-core` 不自行重拨、不设次数上限；只有认证失败/停止才进入 `Failed`”。
- 会话信任与配对凭据不跨进程持久化（SPEC §8.4/§12）；B 重启引擎后是新 endpoint、新 `ConnectedTransportPeer`、新内存凭据，A 的旧重拨目标与旧凭据都不再匹配。

因此：

- **同一引擎会话内的传输短暂中断**（路径抖动、managed link 辅助连接断开而 bootstrap 仍存活等）可能通过重拨恢复；QUIC 连接迁移也由 SDK 处理。
- **对端引擎重启、重新配对、换了监听端口**后不会自动恢复。A 会持续 `Reconnecting`（退避 ≤5 秒），UI 却长期显示“重连中”，暗示一个不会发生的自动恢复；用户只能手动 `disconnect` 再 `invite`。
- 崩溃后的 bootstrap QUIC 超时/重置不会终止会话（`crates/net-core/src/sdk_link.rs:397-431` 只把优雅关闭映射为 `RemoteLeft`），所以该状态没有自然出口。

这是设计边界问题，不是单纯 bug；需要先决定“重连到底承诺什么”，再改 SPEC 和代码。

## 目标

1. **明确承诺**（需用户选择）：
   - **方案 A（推荐）**：保留传输层重连，仅用于同一引擎会话内的短暂路径故障；明确不跨引擎重启自动恢复，不自动重新配对。
   - **方案 B**：取消自动重连，链路断开即进入可操作的离线/失败状态，用户重新 `invite`。实现更简单，但放弃同一会话内的自愈。
   - **方案 C**：保持无限重连，但把 UI 文案改为“重连中（需对方保持同一引擎会话）”，并始终提供 `disconnect` 出口。改动最小，但仍可能长期占用活动会话。
2. **终止出口**（方案 A/C 都需要）：在 bootstrap QUIC 已关闭/超时且连续重拨失败达到约定窗口（时间或次数，需用户确认）后，把该 peer 置为终态并停止重试：
   - 不得伪称收到 `GoingAway`，不得广播 `PeerLeft`、不得写“对端已离线”作为事实；
   - 展示可操作文案，例如“对端不可达（可能已重启），请重新配对：`disconnect <IP>` 后 `invite <IP>`”；
   - 会话进入 `Failed`/可重新邀请状态，地址与预留不变，绝不自动分配或改写配置。
3. **不改变**：手动配对是唯一建立信任的方式；不引入自动重配对、不引入中继、不新增应用层配对超时；`GoingAway` 仍立即生效，不等终止窗口。
4. **状态机与文档**：先改 `docs/SPEC.md` §9.4/§6.2（状态机）再改代码；CLI 文本、`status --json` 字段（如需要）与票 049 的检测上限一致。
5. **测试**：
   - netns actor：`SIGKILL` B 引擎 → A 在终止窗口后进入可操作终态（或按选定方案断言），不产生 `PeerLeft`；随后 B 重启但**不重新配对**，A 不得虚假恢复 `Connected`；重新 `invite`/`join` 后可恢复。
   - 状态机单元：bootstrap 关闭 + 重试耗尽 → 终态；bootstrap 存活时的短暂断链 → `Reconnecting` → `Connected` 不回归。
   - 真实双机：归票 015 执行“杀引擎、重启但不配对、再配对”三步并记录结果。

## 交付

- 方案决策、SPEC 更新、状态机/终止窗口实现、CLI 文案、测试与 STATUS 记录。

## 验收

- SPEC 明确写出 `Reconnecting` 的适用范围与不会自动恢复的场景。
- 对端引擎重启且未重新配对时，A 在约定窗口内给出可操作终态，不再无限显示“重连中”；不伪造 `PeerLeft`。
- 同一引擎会话内的短暂断链仍能恢复 `Connected` 且 `session_generation` 递增（若选择方案 A/C）。
- 重新手工配对后连接正常，地址/预留不变。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 用户 2026-12-03 明确表示“如果重连其实不可行，放弃也没关系”；因此方案 B 是可接受的最低复杂度选项。推荐方案 A，因为它保留路径抖动自愈，同时用终止窗口消除“无限重连中”的误导。
- 与票 049 的关系：049 让“发现断链”变快；本票决定“发现后重试多久、何时终止”。两票的真机验证应一起做。
- 任何终止窗口都是本地会话管理策略，不是配对/连接阶段的超时；仍遵守“手工配对无应用层超时”的既有约束。

## Resolution

- 分支与合并：`feat/050-reconnect-terminal`（SPEC `31e1c39`、core `8134f84`、CLI `5caff47`、合并 049 `62ba1e3`、STATUS `0693a87`）；合并 `feat/v0.1-rc11` 为 `cf13ecd`。两轴评审修复 `feat/rc11-review-fixes`（`93e5a8f`、`ef94cc7`、`df80cd0`、`92c6bcf`、`a4237d8`、`a654684`）合并为 `9f745c2`。
- 行为：bootstrap QUIC 非优雅丢失后永久记录；SDK 处于 `Reconnecting` 时布防 60s 可重新布防的 deadline；更新的 `Connected` generation 只解除当前窗口，之后再次 `Reconnecting` 会重新布防；到期时非 `Connected` 产生 `LinkState::ReconnectExhausted` → `SessionState::Failed` + `TransportError::ReconnectExhausted`，不伪造 `PeerLeft`、不自动重配，地址/预留/配置不变。优雅关闭码 0 仍立即 `RemoteLeft`。
- 可操作状态：`PeerStatus.last_failure` 仅由 `ReconnectExhausted` 的 `Event::PeerFailure` 写入（serde default，旧 JSON 可解码），新配对/新 `Connected`/本地 `disconnect` 清除；CLI 显示“重连已终止：对端不可达或可能已重启，可直接 invite 重新配对（必要时先 disconnect 清理）”。`Failed` peer 仍可直接裸 `invite`。
- 测试：窗口状态机 7 个单测（含重新布防、同 generation 不误解恢复、Connected 到期解除、Connecting/Reconnecting 到期终止）；仅 `ReconnectExhausted` 发 `PeerFailure`；status JSON 兼容与 CLI 文案。`netns_actor` 实测 111.65s：SIGKILL 后 31.99s `Reconnecting`、再 66.06s `Failed(reconnect_exhausted)`；重启 B 不配对观察 4s 保持 Failed（无虚假 `Connected`/`PeerLeft`）；重新 `invite`/`join` 后 Connected；两次 `SIGTERM` 约 2.1s 自动离线。
- 验证：集成分支 `9f745c2` 上 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **586**，0 failed / 0 ignored。
- 残余：真实双机的“杀引擎→重启不配对→再配对”与 60s 窗口时延归票 015；`GoingAway` 丢失时 quinn 隐式码 0 关闭仍可能被判优雅离开（票 045 已知限制，未改）。
