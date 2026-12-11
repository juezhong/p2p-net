---
id: 072
title: Android 多成员、TCP/UDP 与 MTU
status: in-progress
blocked_by: [071]
blocks: [076]
assignee:
labels: [ready-for-agent]
---

# Android 多成员、TCP/UDP 与 MTU

## 目标

Android 能参与多成员网络：邀请/断开成员，跑 TCP 与 UDP，MTU 1160 生效，路由与 DNS 边界正确。

## 交付

- 多成员：邀请新成员、地址分配、断开单个/全部 peer；地址簿与预留语义与 Linux/Windows 一致。
- 数据面：Android 与 Linux/Windows 对端跑 TCP 与 UDP。
- MTU：TUN 与 Builder 均为 1160；1100 字节 DF ping 通过，1400 字节被拒绝。
- 路由：只加 `10.77.0.0/24`；默认路由与 DNS 前后不变。
- 失败与降级状态在 peer 行/界面可见，不静默。

## 验收

- [ ] 至少两个对端同时在线，peer 行状态正确。
- [ ] Android ↔ Linux、Android ↔ Windows 的 TCP 与 UDP 均可通。
- [ ] 1100 字节 DF ping 通过，1400 字节被拒绝。
- [ ] 路由表只有 `10.77.0.0/24` 的 p2p 路由；默认路由/DNS 不变。
- [ ] 断开单个 peer 不影响其他 peer。
