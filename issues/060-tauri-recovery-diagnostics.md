---
id: 060
title: Tauri GUI：边界状态、恢复、诊断与离线预留
status: in-progress
blocked_by: [059]
blocks: [063]
assignee: Claude Code
---

# Tauri GUI：边界状态、恢复、诊断与离线预留

## 目标

补齐 Windows GUI 的防呆边界：UAC 取消/引擎错误的完整出口、WebView 重建与事件缺口恢复、一次性文本丢失的再生成动作、初始 `.1` 离线 `reserve`/`reserve ack`、删除配置、诊断覆盖层与脱敏导出。完成后 GUI 覆盖 SPEC §18.7 的全部状态。

## 交付

- 引擎错误页：崩溃/失联/preflight/IPC 失败、退出码 + `UiError`；“查看详情 / 重启引擎（再次 UAC）/ 退出”；不自动重拉。
- UAC 取消/失败完整路径：需要管理员授权、重试、查看原因；配置不变、不写管理员配置。（058 只做最小回退；本票补齐原因展示与所有错误码出口。）
- 恢复：WebView 重载用 `snapshot + event_seq` 对账；缺口重新订阅；`instance_id` 变化重置；恢复中禁用操作；一次性文本丢失按类型提供“重新生成连接邀请 / 重新粘贴连接邀请 / 取消预留并重新邀请 / 重新粘贴凭证”。
- 初始 `.1` 且 peers 为空时，引擎停止也能离线 `reserve`/`reserve ack`（纯配置面、无 UAC、写 `pending_broadcast`）；启动后补播；其他节点要求引擎运行。
- 删除配置二次确认，保留 `reservations.toml`；诊断覆盖层提供“清理遗留预留文件”（二次确认）。
- 诊断：引擎/peer 状态、统计、有效 MTU、`event_seq`、`instance_id`、版本、数据/日志路径；导出 zip（GUI/引擎日志 + 脱敏配置 + 脱敏预留摘要 + OS 信息），不含 INVITE/REPLY/凭证/nonce/密钥/公网地址。
- 单实例/引擎正在退出/关闭确认的边界状态与 017 一致；不引入托盘/后台/开机自启。
- 状态机测试：每个状态的主/次操作与禁用理由；恢复与缺口；错误文案与脱敏。

## 验收

- [ ] 真实 Windows：UAC 取消、引擎 preflight 失败、引擎崩溃、GUI 崩溃后重新打开，均进入正确状态且不伪造成功。
- [ ] WebView 重载后能恢复引擎/peer/预留，一次性文本明确标为丢失并给出正确再生成动作。
- [ ] 初始 `.1` 无 peer 时离线 reserve/ack 成功，启动后补播；其他节点被正确拦下。
- [ ] 删除配置保留预留；诊断导出可打开且不含敏感文本。
- [ ] 每个全局状态的 UI 走查通过；无数字菜单、破坏性操作二次确认。
- [ ] 状态机/组件测试通过；Linux 测试不回归。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --target x86_64-pc-windows-msvc
cargo tauri build
# 真机：UAC 取消、taskkill /F net-engine.exe、任务管理器结束 GUI、WebView 重载
```

## 真机/CI 边界

- CI 可覆盖状态机、恢复逻辑、脱敏与离线前置条件；**UAC 取消、引擎/GUI 崩溃、HKCU/文件 ACL、诊断包实际内容必须真机**。
- 本票不替代 063 的跨平台配对与 21 项验收。

## 备注

- 本票不改变 core 的配对/重连语义；边界只做 UI 与本地配置面。
