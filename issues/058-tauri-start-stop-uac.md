---
id: 058
title: Tauri GUI：启动/停止、UAC 与运行面板
status: in-progress
blocked_by: [056, 057]
blocks: [059, 061]
assignee: Claude Code
---

# Tauri GUI：启动/停止、UAC 与运行面板

## 目标

让用户从 GUI 点“启动网络”经 UAC 拉起真实 `net-engine.exe`，通过命名管道握手并显示“运行中”，再“停止网络”清理 TUN/路由并退出；关闭窗口按 017 二次确认。此票不实现添加成员/配对。

## 交付

- GUI 侧引擎启动：Tauri sidecar 绝对路径 → UAC 前 preflight（配置/引擎版本/协议/WebView2/目录）→ `ShellExecuteExW(runas)` → 等 `HelloAck`。
- 管道客户端：`hello`/`hello_ack`、请求/响应/事件/`fatal`、64 KiB 行、单连接、事件订阅与 `event_seq` 基线；不把 `quinn`/SDK 类型带进前端。
- 全局状态机：已配置 → 等待 UAC → 启动中 → 运行中（无成员）→ 停止中 → 已配置；UAC 取消回到“需要管理员授权”；引擎 preflight/IPC 失败进入“引擎错误”。
- 运行面板：引擎状态、TUN/有效 MTU、数据/日志路径、诊断摘要、`instance_id`/`event_seq`；主操作“添加成员”占位（059），次操作“停止网络”“诊断”。
- 停止/关闭：`stop` 帧、等待进程退出（超时 15 s 提示“引擎未退出”，不假装成功）；运行中关闭二次确认“停止网络并退出”；已停止关闭直接退出。
- 单实例：第二个 GUI 聚焦已有窗口；引擎退出期间再次启动提示“正在退出”，不连接/不强杀；引擎崩溃进入“引擎错误”，不自动重拉。
- GUI/引擎日志：`<install>\logs\gui-*.log`/`engine-*.log`，脱敏、轮转；诊断覆盖层只读摘要（导出归 060）。
- 测试：mock 引擎驱动状态机；Windows CI 构建；真机走真实 UAC/Wintun。

## 验收

- [ ] 真实 Windows：启动触发 UAC；允许后显示运行中，适配器/路由存在；取消回到“需要管理员授权”，配置不变。
- [ ] 停止网络后适配器与 `10.77.0.0/24` 路由消失，默认路由/DNS 不变；关闭窗口二次确认行为正确。
- [ ] 引擎崩溃/`taskkill /F` 显示“引擎错误”，不自动重拉；下次启动重新 UAC。
- [ ] 引擎退出期间再次启动提示“正在退出”；第二个 GUI 只聚焦已有窗口。
- [ ] 日志脱敏、事件缺口重订阅、`instance_id` 变化重置基线有测试。
- [ ] Windows CI 构建通过；Linux 测试不回归。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --target x86_64-pc-windows-msvc
cargo tauri build
# 真机
Get-NetAdapter | Where-Object InterfaceDescription -like '*Wintun*'
Get-NetRoute -AddressFamily IPv4 | Where-Object DestinationPrefix -eq '10.77.0.0/24'
taskkill /F /IM net-engine.exe
```

## 真机/CI 边界

- CI 只能验证构建、mock 状态机、管道帧与清理逻辑；**UAC、Wintun 驱动、GUI 进程句柄/管道断开、关闭确认必须真机**。
- 本票不证明配对可用；跨平台配对归 059/063。

## 备注

- 运行面板的“添加成员”在本票只占位，不实现配对。
