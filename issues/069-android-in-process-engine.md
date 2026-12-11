---
id: 069
title: Android 进程内引擎接入
status: in-progress
blocked_by: [068]
blocks: [070]
assignee:
labels: [ready-for-agent]
---

# Android 进程内引擎接入

## 目标

把 Rust `net-core` 的进程内引擎接到 Android runtime：启动 VPN 后引擎运行、界面显示引擎状态与空 peer 列表；停止后引擎与 fd 一起清理。此票还不建立对端连接。

## 交付

- Android runtime 实现 `gui/core` 的平台中立 trait，经 JNI 调用 `net-core` 的 `embedded::Engine`。
- 使用 Android TUN provider 把已建立的 fd 注入引擎；不启 sidecar、不使用命名管道。
- `snapshot + event_seq`：界面初次附着与 WebView 重建后都能拿到一致状态。
- 启动/停止顺序与 068 的 fd 生命周期一致；停止后引擎退出、无残留线程。
- 引擎状态映射到现有 `EnginePhase` 的平台无关子集；Android 不显示 UAC 状态。
- 单实例：重复启动/快速停止启动串行化。

## 验收

- [ ] Android 17 真机启动后界面显示引擎运行、peer 为空。
- [ ] 停止后引擎退出，再次启动可正常进入运行态。
- [ ] WebView 重载后通过 snapshot 恢复一致状态。
- [ ] 快速重复点启动不会产生两个引擎。
- [ ] Windows v0.2 行为不回归。
