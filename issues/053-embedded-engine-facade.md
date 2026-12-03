---
id: 053
title: 可嵌入 Engine facade、事件序号与快照
status: closed
blocked_by: [052]
blocks: [054, 055, 057]
assignee: Claude Code
---

# 可嵌入 Engine facade、事件序号与快照

## 目标

在 `net-core` 增加 GUI/引擎可嵌入的稳定 facade，使引擎可以 `start/send/snapshot/subscribe/shutdown`，并让 UI 用 `snapshot + event_seq` 原子对账；Linux CLI 继续使用现有裸 `Event` 通道，行为不变。这是 Windows 引擎与 GUI 的共同地基。

## 交付

- `net_core::embedded`（模块名暂定）最小表面：`Engine`、`EngineHandle`、`EngineOptions`、`EngineSnapshot`、`SequencedEvent`、`CommandResult`、`TunProvider`、`TunHandle`、`ConfigStore`、`UiError`。
- `Engine::start(config, tun, options)` async；失败清理已创建资源；`shutdown(self)` 顺序为停 ingress → 停 peer task → drop TUN（删适配器/路由）→ actor shutdown → 发 `Stopped` → 关闭事件流；幂等。
- 单序号器：actor 内先更新状态再分配 `Seq` 并广播；`Seq` 从 1 开始，0 为基线，`checked_add` 到顶发 `Internal` 并停引擎；线路编码为十进制字符串。
- `snapshot() -> EngineSnapshot`；`subscribe() -> (EngineSnapshot, Receiver<SequencedEvent>)`，保证快照后事件 `seq > snapshot.event_seq`；`Lagged`/缺口不重放，UI 重新订阅；`instance_id` 变化重置基线。
- `EngineHandle::send` 拒绝 `Start`/`Stop`（`engine.lifecycle_command`）；业务命令集合按 SPEC §18.4.2。
- `UiError { code, category, message_zh, detail }` 与稳定 code；`NetError::ui()`；detail 复用 `Redaction`。
- 纯配置面 `ConfigApi` 接缝：creator/joiner/load/validate/commit/rename/delete/reserve_offline/acknowledge_offline；平台提供绝对路径，不解析 XDG/不猜默认。
- `MockTunProvider`（内存 PacketSource/PacketSink）与 facade 集成测试；现有 `MockLink`/`io_mock`/`test-util` 复用。
- `net-cli` 不迁移；裸 `Event` 通道内容、顺序、错误语义不变。

## 验收

- [x] `Engine::start` 失败无残留；`shutdown` 幂等且清理顺序符合规范。
- [x] `Seq` 连续、`checked_add` 边界、`snapshot + event_seq` 原子性、`Lagged` 后重订阅、`instance_id` 重置均有测试。
- [x] `send(Start/Stop)` 返回 `engine.lifecycle_command`；`CommandResult` 不含 events。
- [x] 配置原子写/坏路径/离线 reserve 前置条件有测试；Linux CLI 全部现有测试不回归。
- [x] GUI 所需类型不暴露 `quinn`/`p2p_sdk`。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# Windows CI
cargo check -p net-core --target x86_64-pc-windows-msvc
```

## 真机/CI 边界

- 全部在 Linux/Windows CI 完成；使用 `MockTunProvider`，**不需要** Wintun、UAC 或真实 TUN。
- 不产生 Windows 真机证据；真实设备与配对仍归 054/056/063。

## 备注

- 本票只固定 API 与语义，不实现 Wintun/管道/GUI。

## Resolution

- 分支 `worktree-agent-a60746e4a2228ec1f`，提交 `cfe3979`、`e12b793`、`ed6f1d0`、`2795743`；合并提交 `58d04c1`。
- Linux：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 通过（net-core 447、net-cli 137、集成全绿，0 failed）。首次 `netns_actor` 偶发 flake，单独重跑与第二次全量均通过。
- Windows 代理：`cargo check -p net-core --target x86_64-pc-windows-gnu` 通过；MSVC 由 windows-latest CI 执行，本环境未运行。
- 交付：`net_core::embedded`（Engine/EngineHandle/EngineOptions/EngineSnapshot/SequencedEvent/Seq/CommandResult/TunProvider/TunHandle/ConfigStore/FileConfigStore/UiError/ConfigApi/FileConfigApi；`test-util` 下 `MockTunProvider`）。
- 未验证：Windows MSVC 与真机行为；本票不产生真机证据。
