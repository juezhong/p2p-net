---
id: 068
title: 启动 VPN 与 TUN fd
status: in-progress
blocked_by: [066]
blocks: [069]
assignee:
labels: [ready-for-agent]
---

# 启动 VPN 与 TUN fd

## 目标

用户点“启动”后，App 请求 VPN 授权，建立 `specialUse` 前台服务与 TUN 接口，Rust 侧能读写 fd 并看到包计数；点“停止”后接口、路由、通知与服务都清理干净。此票还不接引擎、不配对。

## 交付

- 独立 `VpnService`：`BIND_VPN_SERVICE`、`exported="false"`、`specialUse` 前台服务类型与 subtype property。
- 启动流程：`prepare()` 授权 → `startForegroundService` → `startForeground` → `establish()` → `detachFd()`；拒绝授权则不启动。
- TUN 配置：`10.77.0.x/24` 地址、只加 `10.77.0.0/24` 路由、MTU 1160、`allowFamily(AF_INET6)`、`addDisallowedApplication(self)`、非阻塞；不设置 DNS。
- Rust JNI 适配器：`OwnedFd` 独占 fd，`AsyncFd` 优先、阻塞线程 + `mpsc` 后备；按包语义读写，短写报错。
- 界面显示运行/停止；前台服务通知出现；停止顺序为停数据面 → Drop fd → `stopForeground/stopSelf`。
- `onRevoke` 走同一停止路径；fd 已关闭时忽略 `EBADF`。

## 验收

- [ ] Android 17 真机上点启动后出现 TUN 接口与 `10.77.0.0/24` 路由，包计数随流量增长。
- [ ] 点停止后 TUN、路由、通知、前台服务全部清理。
- [ ] VPN 授权拒绝时不启动，界面显示未运行。
- [ ] 系统撤销授权时停止并显示未运行。
- [ ] 默认路由与 DNS 前后不变。
