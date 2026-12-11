---
id: 071
title: Android 首连与 ping
status: in-progress
blocked_by: [070]
blocks: [072, 073, 074, 075]
assignee:
labels: [ready-for-agent]
---

# Android 首连与 ping

## 目标

Android 与真实 Linux CLI 或 Windows GUI 对端完成首次连接，peer 行显示 connected，双向 ping 通。这是 Android 数据面的第一条完整路径。

## 交付

- 引擎通过 Android TUN 开始收发包；配对成功后建立直连。
- 对端覆盖至少一台真实 Linux x86_64（v0.1.0）或真实 Windows 10/11 x64（v0.2.0）；不新增 wire 版本或 SDK rev。
- peer 行显示 connected 与地址；断开后回到预期状态。
- 失败时明确报错，不静默、不回退到中继。
- 只加 `10.77.0.0/24` 路由；默认路由/DNS 不变。

## 验收

- [ ] Android 创建或加入网络后能与真实 Linux 对端连接。
- [ ] Android 与真实 Windows 对端连接（至少一次）。
- [ ] 双向 ping 通，peer 行显示 connected。
- [ ] 断开后双方状态正确，无残留会话。
- [ ] 无直连路径时明确失败，不出现中继。
