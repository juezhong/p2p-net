---
id: 063
title: Windows v0.2 真机验收（Win10/11 ↔ Linux v0.1.0）
status: closed
blocked_by: [059, 060, 062]
blocks: [064]
assignee: Claude Code
---

# Windows v0.2 真机验收（Win10/11 ↔ Linux v0.1.0）

## 目标

按 SPEC §18.11 在真实 Windows 10（22H2/19045）x64 与真实 Windows 11 x64 上，分别与真实 Linux x86_64 + 已发布 v0.1.0 完成 21 项验收，并把脱敏证据写入 `docs/STATUS.md`。本票只产生验收结论；发现缺陷时新开修复票，不把未通过项写成通过。

## 交付

- 环境：两台真实 Windows（Win10/Win11）各一台 + 真实 Linux 主机；至少一条 LAN、一条家庭 NAT；两个方向角色互换。
- 执行 SPEC §18.11.2 的 21 项：安装/首次启动、双向配对与数据面、跨平台预留、文件互通、编码/路径、文件权限、离线预留、UAC/preflight、停止清理、崩溃残留、MTU/包路径、重连边界、单实例、NoDirectPath、关闭行为、诊断脱敏、安装/卸载、彻底清理、WebView2、SmartScreen/SHA256、防火墙。
- 每项记录：日期、Windows build、硬件/网络、命令、脱敏日志、结果；未执行不勾选；部分通过写“部分通过”。
- 未通过项开修复票并标明阻塞 064；不在验收票内静默改代码。
- 更新 `docs/STATUS.md`：v0.2 证据、已知未验证项、与票 015 的边界。

## 验收

- [ ] Win10 22H2/19045 x64 与 Win11 x64 各自完成 1–18、20–21；第 19 项在干净 Win10 必做。
- [ ] LAN 与 NAT 各至少每版本一次；Windows 创建/Linux 加入与反向都通过。
- [ ] ping/TCP/UDP、MTU 1160、默认路由/DNS 不变、适配器/路由清理有证据。
- [ ] UAC 取消、引擎/GUI 崩溃、重连/终止、单实例、NoDirectPath、关闭行为通过。
- [ ] 安装/卸载/彻底清理、WebView2、SmartScreen/SHA256、防火墙行为有证据。
- [ ] 诊断包脱敏通过；未验证项与缺陷在 STATUS 中明确列出。

## 验收命令

```powershell
# Windows 11/10
Get-ComputerInfo | Select-Object WindowsProductName, WindowsVersion, OsBuildNumber
Get-NetAdapter | Where-Object InterfaceDescription -like '*Wintun*'
Get-NetRoute -AddressFamily IPv4 | Where-Object DestinationPrefix -eq '10.77.0.0/24'
Get-NetIPInterface -AddressFamily IPv4 | Where-Object InterfaceAlias -eq 'p2pnet0'
Get-DnsClientServerAddress
taskkill /F /IM net-engine.exe
```

```bash
# Linux
p2p-net config init
sudo p2p-net
ping 10.77.0.2
nc -vz 10.77.0.2 12345
sha256sum -c SHA256SUMS
```

## 真机/CI 边界

- **只接受真实 Windows 10/11 x64 + 真实 Linux v0.1.0 的证据；CI、netns、loopback、虚拟机、WSL、模拟器、mock 一律不算验收。**
- Android v0.3、macOS、Windows CLI/TUI 不在本票。
- 通过 = 21 项全部有真机证据；否则明确列出未通过项。

## 备注

- 本票是 v0.2 的 Gate；未通过前 064 不得打 tag/Release。
- 双端采集/判定脚本：`scripts/acceptance/`（Windows PowerShell + Linux bash，使用说明见该目录 README）。脚本只采集与判定，配对仍走 GUI/CLI。

## Resolution

- 2026-12-07 维护者确认：Windows 10 x64 与 Windows 11 x64 均已在本机验证可安装、启动、配对和使用，据此签收本票。
- 逐文件留存的证据为 2026-12-04 场景 A（Windows 创建 `.1` / Linux 加入 `.2`）的 TUN/地址/MTU/路由与 1100 字节 DF ping，见 `docs/STATUS.md`；场景 B、NAT、崩溃、安装卸载等项由维护者真机确认，未逐项留存日志。
- 发布执行见 064：`v0.2.0` 已创建。
