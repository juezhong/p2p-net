---
id: 073
title: Android 后台生命周期
status: in-progress
blocked_by: [071]
blocks: [076]
assignee:
labels: [ready-for-agent]
---

# Android 后台生命周期

## 目标

VPN 在用户离开 App 后按预期继续或结束：任务划掉后继续，重新打开能重附着；系统杀进程后结束并显示未运行；通知栏可断开；不出现双引擎。

## 交付

- 前台服务保活：任务划掉后 VPN 与引擎继续；`stopWithTask=false` 语义明确。
- `ActivityRequested` 重附着：WebView 重建后重新订阅并用 `snapshot + event_seq` 对账。
- 启用 FGS 保活时处理 `ExitRequested` + `prevent_exit()`，避免误退出。
- 系统杀进程：VPN 结束、不自动恢复；下次打开显示未运行，用户可手动启动并重新配对。
- `START_STICKY` 只作 best-effort：无 fd/配置时明确进入未运行状态。
- 通知“断开”操作停止引擎与 VPN；单实例串行化，重复启动不产生第二个引擎。

## 验收

- [ ] 从最近任务划掉 App 后 VPN 继续，对端仍在线。
- [ ] 重新打开 App 能显示当前运行状态与 peer 行。
- [ ] 系统杀死进程后 VPN 结束；重新打开显示未运行。
- [ ] 通知“断开”能停止 VPN 并清理。
- [ ] 快速重复启动不会产生两个引擎或两个 VPN 接口。
