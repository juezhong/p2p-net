---
id: 074
title: Android 权限与网络切换
status: in-progress
blocked_by: [071]
blocks: [076]
assignee:
labels: [ready-for-agent]
---

# Android 权限与网络切换

## 目标

权限被拒绝、撤销或网络切换时，App 仍给出诚实、可恢复的状态，而不是静默失败。

## 交付

- `ACCESS_LOCAL_NETWORK`：启动前请求；拒绝时允许启动但持续显示“同 LAN 直连不可用”，映射稳定 `UiError.code`；授权/撤销后重新评估。
- `POST_NOTIFICATIONS`：拒绝不阻断前台服务；界面说明通知不可见但任务管理器仍可见。
- VPN 授权：拒绝不启动；撤销或被其他 VPN 取代时停止并显示未运行。
- 网络切换：`ConnectivityManager.NetworkCallback` 监听默认网络；切换时重建 socket/会话，peer 行显示重连；`setUnderlyingNetworks` 只在显式 `Network.bindSocket` 时使用。
- 基本 Wi-Fi↔蜂窝切换可用；不承诺无缝，不静默丢状态。

## 验收

- [ ] 拒绝局域网权限后仍可启动，界面持续提示 LAN 直连不可用；授权后恢复。
- [ ] 撤销局域网权限后状态降级，不崩溃。
- [ ] 拒绝通知权限后 VPN 继续运行。
- [ ] 拒绝/撤销 VPN 授权后显示未运行。
- [ ] Wi-Fi↔蜂窝切换后 peer 行进入重连并恢复，或明确报错。
