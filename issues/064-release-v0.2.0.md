---
id: 064
title: v0.2.0 发布与文档收口
status: closed
blocked_by: [063]
blocks: []
assignee: Claude Code
---

# v0.2.0 发布与文档收口

## 目标

在 063 真机验收通过后创建 `v0.2.0` 标签与 GitHub Release，发布 Windows x64 安装包与 SHA256SUMS，把 README/SPEC/STATUS/ARCHITECTURE/ARTIFACTS 从“规格已定、未实现”改为“已发布”，但只宣称已通过真机验收的能力。

## 交付

- `v0.2.0` tag 与 GitHub Release（prerelease 与否按发布时决定），资产 `p2p-net-v0.2.0-windows-x64-setup.exe` + `SHA256SUMS` + 发布说明。
- 发布说明：仅 Windows 10/11 x64；未签名 SmartScreen 警告；LAN/NAT 验证范围；已知未验证项；不提供自动更新。
- 文档收口：README 平台表/状态横幅、SPEC §18 状态、STATUS 发布记录、ARCHITECTURE 平台路线、ARTIFACTS 资产矩阵；Android 仍为 v0.3 计划，不宣称。
- 版本输出与资产一致性：`net-engine --version`、安装包版本、tag、资产名一致；Linux CLI 的 v0.1.x 版本声明不被 Windows v0.2 混淆。
- 不创建 macOS/Android 资产，不宣布 TUI。

## 验收

- [ ] `v0.2.0` tag 指向 063 验收的 commit；Release 资产可下载。
- [ ] 下载 `setup.exe`/`SHA256SUMS` 后校验通过；安装包版本与 `net-engine --version` 一致。
- [ ] README/SPEC/STATUS/ARCHITECTURE/ARTIFACTS 不再写“未实现”，也不夸大未验证项；Android 仍标计划中。
- [ ] 发布说明明确仅 Windows 10/11 x64、未签名、无自动更新与已知限制。
- [ ] 没有提前发布 Android/macOS/TUI 或未通过的 Windows 能力。

## 验收命令

```bash
gh release view v0.2.0
sha256sum -c SHA256SUMS
# Windows
net-engine.exe --version
# Linux（v0.1.x 仍可用）
p2p-net --version
```

## 真机/CI 边界

- 发布由 CI 构建 + 063 真机证据支撑；**没有 063 不得创建 tag/Release**。
- Release 资产的下载/校验可在任意机器执行；Windows 安装/运行证据以 063 为准。

## 备注

- 只增不改：v0.2 发布后再改 wire/配置需另立版本。

## Resolution

- 2026-12-07 创建 `v0.2.0` tag 与 GitHub Release；Windows `setup.exe` 与 Linux v0.1.0 的 gnu/musl 二进制同页提供，附 `SHA256SUMS`。
- README/SPEC/STATUS/ARCHITECTURE/ARTIFACTS/AGENTS 已从“规格已定、未实现”收口为“已发布”；Android 仍标计划中。
- 版本对应：GUI `0.2.0`、`net-engine 0.2.0 (protocol 1)`、Linux CLI `0.1.0`。
