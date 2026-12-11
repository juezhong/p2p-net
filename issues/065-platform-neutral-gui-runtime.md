---
id: 065
title: 平台中立 GUI runtime 接缝
status: closed
blocked_by: []
blocks: [066]
assignee:
labels: [ready-for-agent]
---

# 平台中立 GUI runtime 接缝

## 目标

把 `gui/core` 的命令与状态逻辑从 Windows sidecar 细节中解耦，形成一个平台中立 runtime 接缝，使 Windows v0.2 行为不变、Android 后续可以接入同一套命令面。用户不可见；这是 Android 实现的预因子。

## 交付

- 在 `gui/core` 定义 runtime trait，覆盖启动/停止、命令发送、快照、事件订阅；命令层只依赖该 trait。
- Windows 现有 sidecar/命名管道/UAC 启动实现作为第一个 trait 实现，行为、文案、错误码不变。
- Windows-only 依赖与插件调用按 `cfg` 门控；Linux 下单测命令与状态机。
- 前端 `invoke`/`listen` 的命令名与参数保持不变。
- Windows CI 保持绿色，作为不回归门禁。

## 验收

- [ ] Windows GUI 的启动/停止/配对/关闭路径行为不变，Windows CI 通过。
- [ ] `gui/core` 的命令与状态机可在无 Windows 依赖的环境下测试。
- [ ] 未引入 Android 专属分支或空实现到 Windows 运行路径。
- [ ] 前端无需改动即可继续调用现有命令。

## Resolution

- 分支：`feat/android-v0.3`（集成分支）；提交 `771031c`（前置 `73ea353`）。
- `gui/core/src/runtime.rs` 定义 `GuiRuntime` + `RuntimeEvents`；`ConfigOnlyRuntime` 与 Windows `EngineRuntime` 都是普通实现。
- `commands.rs` 的 `AppState` 持有 `Arc<dyn GuiRuntime>`；Tauri 事件发射收敛到 `TauriEvents`。
- Windows 行为不变：CI run `48788728637` 四个 job 全绿（含 Windows GUI build/test）。
- 本地验证：`cargo test --manifest-path gui/Cargo.toml -p p2p-net-gui-core`（96 passed）、clippy、fmt 通过。
- 前端 `invoke`/`listen` 命令名与参数未变（仅去掉 Tauri 自动注入的 `AppHandle` 形参）。
