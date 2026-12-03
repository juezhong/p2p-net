---
id: 057
title: Tauri GUI：数据目录 + 配置向导 + 已配置状态
status: in-progress
blocked_by: [052, 053]
blocks: [058]
assignee: Claude Code
---

# Tauri GUI：数据目录 + 配置向导 + 已配置状态

## 目标

交付第一个可运行的 Windows Tauri 2 GUI 垂直切片：首次启动选择数据目录、创建/加入网络的配置向导、已配置未启动主控台、修改显示名、删除配置。此票不启动引擎，用户能完成并持久化配置。

## 交付

- `gui/` Tauri 2 工程（独立 workspace，不参与 Linux 默认门禁）：TypeScript + Vite 前端，Rust 后端只链 `net-core` 纯配置面，不出现 `quinn`/`p2p_sdk` 类型。
- 首次启动“选择数据目录”：默认 `<install>\data`，支持浏览；校验绝对路径、非盘符根、非 UNC/reparse、可写；写 `HKCU\Software\p2p-net\DataDir`；指针无效时要求重选，不静默回退。
- 配置向导：角色二选一（创建 `.1` / 粘贴 `p2pjoin1:` 加入），无默认；网络名/显示名；加入方展示一次性 `p2pack1:` 回执；完成只写配置，不启动、不连接、不信任。
- 已配置未启动：主操作“启动网络”（本票可先禁用并提示“引擎尚未接入”，由 058 启用）；次操作“修改配置”（仅显示名）、“删除配置”（二次确认，保留 `reservations.toml`）。
- 诊断覆盖层只读：版本、数据/日志路径、配置摘要；不做导出（060）。
- 单实例插件、窗口恢复；关闭窗口时已停止/未配置直接退出，向导未提交输入二次确认丢弃。
- 前端/状态机测试；Tauri command 的同步文件 I/O 使用 `spawn_blocking`。

## 验收

- [ ] 真实 Windows：全新启动强制选择数据目录并写入 HKCU；重启记住；不可写/盘符根/UNC 被拒。
- [ ] 创建 `.1` 与粘贴 `p2pjoin1:` 加入都能生成可被 Linux `config check` 解析的 `config.toml`；加入方回执只显示一次。
- [ ] 显示名修改、删除配置（保留预留文件）行为正确；运行中不允许改配置的入口不存在。
- [ ] 单实例：第二个 GUI 聚焦已有窗口；关闭行为符合 017。
- [ ] 前端构建与状态机测试通过；Windows CI 构建通过。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# Windows CI
cargo build --target x86_64-pc-windows-msvc
cargo tauri build
```

前端测试命令以实际脚手架为准（如 `pnpm test`/`npm test`），在实现时固定并写入 CI。

## 真机/CI 边界

- CI 可覆盖构建、配置 API、状态机与路径校验；**HKCU 实际写入、首次启动 UI、英文/中文路径与空间、Windows 窗口行为需要真机**。
- 本票不触发 UAC、不创建 TUN；启动/停止归 058。

## 结果（2026-12-03，仅有源码；真机未验证）

- 新增独立 `gui/` workspace：`gui/core`（无 Tauri 依赖，可在 Linux 测试）+ `gui/src-tauri`（Tauri 2 命令壳）；npm 依赖与 `package-lock.json` 已固定。根 workspace 仍只有 `net-core`/`net-cli`。
- 数据目录：纯字符串校验 + `DataDirFs` 试写；`HKCU\Software\p2p-net\DataDir` 经 `GuiSettings` trait（Windows `winreg`，测试 fake）。指针无效要求重选，不静默回退。
- 向导：创建 `.1` / 加入 `p2pjoin1:` 无默认；加入方一次性 `p2pack1:` 回执不落盘；完成只写配置。
- 已配置控制台：启动按钮禁用并标注 058；修改配置（本机显示名 + peer label）、删除配置（保留 `reservations.toml`）、只读诊断；单实例与关闭确认。
- 规格差异：本机显示名在 v0.1 schema 无字段，暂存 `HKCU\Software\p2p-net\DisplayName`，058 应作为 `EngineOptions.hostname` 传入；详见 `docs/STATUS.md`。
- 已跑：`npm run build`、`npm test`（18 项）、`cargo test --manifest-path gui/Cargo.toml -p p2p-net-gui-core`（35 项）、`cargo check/clippy --target x86_64-pc-windows-gnu --workspace --all-targets`（通过，未 MSVC/未链接/未运行）。根 workspace 三门禁另行回归。
- 未完成：真实 Windows 的首启/HKCU/窗口/单实例、MSVC 构建与 `tauri build`；其余验收项保持不变。

## 备注

- 本票是 GUI 的第一个垂直切片；只链配置面，不持有运行时。
