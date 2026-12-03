---
id: 049
title: 对端崩溃后检测过慢：SIGKILL 后仍长时间显示已连接
status: closed
blocked_by: []
blocks: []
assignee: Claude Code
---

# 对端崩溃后检测过慢：SIGKILL 后仍长时间显示已连接

## 背景

rc.10 真机验收（2026-12-03，Ubuntu ↔ Fedora，LAN）按票 015 步骤 8 的崩溃对照执行：在 B 上 `sudo pkill -9 -f 'p2p-net.*run'` 只杀引擎子进程，B 的交互 CLI 随后报 `Connection refused`，确认引擎已死。但 A 侧在观察窗口内始终显示：

```text
peer 10.77.0.2 (fedora-vm): 已连接 generation=1 rtt=3.00ms mtu=1160（手工配对）
  发送 60 包/5397 字节（已交给链路，不代表对端已收到），接收 39 包/3262 字节
  ...
  发送 80 包/7057 字节（已交给链路，不代表对端已收到），接收 39 包/3262 字节
```

`发送` 持续增长、`接收` 停在 39，但状态没有变成“重连中”。用户预期按步骤 4/8 的结果是 `重连中`，而不是继续显示已连接。

根因（代码与 SDK 默认值）：

- `SIGKILL` 不发送 QUIC 关闭帧，对端不会收到任何 `GoingAway` 或 `ApplicationClosed`；这是与票 045 优雅退出不同的路径。
- `p2p-sdk` 默认 `keep_alive_interval = 10s`、`max_idle_timeout = 120s`（`p2p-sdk/src/tls_identity.rs:27-28`）。对端死亡后 keepalive 收不到 ACK，只能等 idle timeout 到期，`Connection::closed()` 才会解析。
- `net-core` 的托管链路只在 SDK 的 `connection.closed()` 后收到 `ManagedLinkPhase::Reconnecting`（`p2p-sdk/src/transport_session.rs:269-281`），再映射为 `LinkState::Reconnecting`（`crates/net-core/src/sdk_link.rs:643-650`）；没有应用层保活或失败探测。
- 因此从崩溃到 UI 进入“重连中”最多约 120 秒（本次日志无时间戳，实际观察时长未量化），在此之前状态仍是 `Connected`，数据面继续把包交给一条已死的链路。

本票只解决“多快发现并显示链路已断”，不决定重试多久或多快终止（票 050）。

## 目标

1. **量化现状**：在真实双机和 netns 中测量 `SIGKILL` 到 `Reconnecting` 的实际时延，记录是否约等于 120 秒；同时确认优雅退出仍在秒级自动离线（票 045 不回归）。
2. **确定检测上限**：给出一个可接受的非优雅断链检测时限（建议目标 ≤30 秒，需用户确认），并说明对丢包/抖动链路的取舍。
3. **实现**：优先使用 SDK 已暴露的 `TransportTuning { keep_alive_interval, max_idle_timeout }`（`crates/net-core/src/sdk_link.rs:302` 目前只调 DATAGRAM 缓冲）：
   - SDK 校验允许 `max_idle_timeout >= 30s` 且 `>= 3 × keep_alive_interval`（`p2p-sdk/src/tls_identity.rs:115-124`），keepalive 保持 10 秒时最小 idle 为 30 秒；
   - 调低后的值同时作用于 bootstrap QUIC 与 managed link，使崩溃检测与状态更新一致；
   - 不修改、不复制 `p2p-sdk`；不新增应用层心跳或配对超时，除非传输层方案无法达到目标。
4. **状态语义不变**：崩溃/断网只进入 `Reconnecting`，不得误判为 `PeerLeft`/“对端已离线”；优雅退出仍由 `GoingAway` 或关闭码兜底立即处理，不等待 idle timeout。
5. **展示**：检测窗口内不得暗示“发送成功”；进入 `Reconnecting` 后 `status`/`peers` 明确显示“重连中”，并保留 `drop_reconnecting` 的本地策略含义（票 046）。
6. **测试**：
   - netns actor 用例：`SIGKILL` 后在时限内出现 `Reconnecting`，且不产生 `PeerLeft`；现有“3 秒内不误判”的断言保留或加强。
   - engine/loopback：传输超时映射为 `Reconnecting`，不映射为离开；优雅关闭仍映射为 `RemoteLeft`。
   - 真实双机：归票 015 复测，单独记录时延。
7. **文档**：SPEC §9.4/§12、STATUS 记录检测上限、实现值与残余风险。

## 交付

- 时延测量记录、检测上限决策、`transport_tuning` 调整、测试与文档。

## 验收

- 真实双机上 `SIGKILL` 对端引擎后，在约定时限内（建议 ≤30 秒，最终以用户确认值为准）进入“重连中”，不再长期显示“已连接”。
- 不产生 `PeerLeft`，不显示“对端已离线”；对端恢复同一引擎会话后仍可回到 `Connected`（恢复能力边界见票 050）。
- 优雅 `quit`/`disconnect` 仍在秒级自动离线，票 045/048 行为不回归。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 更短的 idle timeout 会让“链路很卡但还活着”的连接更早进入 `Reconnecting`；这是本地判定策略，不改变数据面转发、队列或重连缓冲语义。
- 与票 050 协调：本票只把“发现断链”变快，不改变“多久放弃重连”；两者可分别实现，但真机验收应一起执行。
- 现有 `netns_actor` 只断言 SIGKILL 后 3 秒内不误判为 `PeerLeft`，没有断言何时进入 `Reconnecting`；本票补齐该断言。

## Resolution

- 分支与合并：`feat/049-crash-detection`（core `4a2baa8`、netns `8aad5f2`、文档 `cebc5d5`）；合并 `feat/v0.1-rc11` 为 `21219c1`；两轴评审修复后集成 tip `9f745c2`。
- 实现：`transport_tuning()` 在 DATAGRAM 缓冲之外设置 `keep_alive_interval = 10s`、`max_idle_timeout = 30s`；`Pairing::connect` 同时用于 bootstrap QUIC 与 managed link。未修改/复制 `p2p-sdk`，未新增应用层心跳或配对/连接超时。
- 测试：`sdk_link` 单测断言精确值与 SDK `validate()` 边界；`netns_actor` 在 SIGKILL 后 **31.99s** 实际观察到 `Reconnecting`（40s 预算），前 3s 不误判、无 `PeerLeft`；两次 `SIGTERM` 约 2.1s 自动离线且不进入重连。
- 验证：集成分支 `9f745c2` 上 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **586**，0 failed / 0 ignored；`netns_actor` 实际执行 111.65s。
- 残余：真实双机检测时延未测，归票 015；30s idle 会让极差但仍传输的链路更早进入 `Reconnecting`（本地判定策略，不改变数据面）。
