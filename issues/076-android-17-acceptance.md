---
id: 076
title: Android 17 真机验收
status: open
blocked_by: [067, 072, 073, 074, 075]
blocks: [077]
assignee:
labels: [ready-for-agent]
---

# Android 17 真机验收

## 目标

在真实 Android 17（API 37）arm64-v8a 手机上，按 SPEC §19.11 完成必测项，把脱敏证据写入 `docs/STATUS.md`；发现缺陷开修复票，不把未通过项写成通过。

## 交付

- 执行 SPEC §19.11.2 的全部必测项：安装/升级/卸载、创建/加入、与 Linux/Windows 双向互通、ping/TCP/UDP、MTU、路由/DNS、权限、生命周期、网络切换、通知、诊断、16 KiB、无 root。
- 对端至少覆盖真实 Linux x86_64（v0.1.0）与真实 Windows 10/11 x64（v0.2.0）各一次；LAN 与至少一种 NAT。
- 每项记录日期、设备型号、Android build、网络、命令、脱敏日志、结果；未执行不勾选，部分通过写“部分通过”。
- Android 14–16 不做验证，统一标“未在真机验证”；不使用模拟器。
- 未通过项开修复票并标明阻塞 077；不在验收票内静默改代码。

## 验收

- [ ] SPEC §19.11.2 必测项全部有 Android 17 真机证据。
- [ ] 与 Linux 和 Windows 两个方向都覆盖。
- [ ] 权限拒绝/撤销、任务划掉、进程被杀、网络切换都有证据。
- [ ] 16 KiB 与签名校验通过。
- [ ] `docs/STATUS.md` 记录已知未验证项与缺陷。
