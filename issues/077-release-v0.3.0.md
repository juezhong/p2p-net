---
id: 077
title: Android v0.3.0 发布
status: open
blocked_by: [076]
blocks: []
assignee:
labels: [ready-for-agent]
---

# Android v0.3.0 发布

## 目标

在 Android 17 真机验收通过后，发布 `v0.3.0`：提供签名的 arm64 APK、校验和与准确的发布说明；不提前宣称可用。

## 交付

- 文档收口：README、SPEC §19、ARCHITECTURE、ARTIFACTS、AGENTS、STATUS 从“规格已定/实现中”改为“已发布”，只写有证据的能力。
- 打 `v0.3.0` tag；创建 Release，附 `p2p-net-v0.3.0-android-arm64.apk` 与 `SHA256SUMS`。
- 发布说明：自签名、侧载、Android 17 真机验证、Android 14–16 未真机验证、密钥丢失需卸载重装。
- 不发布 `x86_64`/模拟器/AAB；不修改 Windows v0.2.0 与 Linux v0.1.0 资产。
- 记录构建 commit、CI run、APK SHA256 到 `docs/STATUS.md`。

## 验收

- [ ] 076 真机验收全部通过。
- [ ] Release 资产与 SHA256 校验一致。
- [ ] 文档不再把未验证项写成可用。
- [ ] Windows/Linux 现有发布资产不受影响。
