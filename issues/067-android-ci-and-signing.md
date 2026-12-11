---
id: 067
title: Android CI 构建与签名基线
status: in-progress
blocked_by: [066]
blocks: [076]
assignee:
labels: [ready-for-agent]
---

# Android CI 构建与签名基线

## 目标

在 GitHub Actions 上稳定构建 `arm64-v8a` Android APK，并用 CI 托管的 release key 签名，产出可安装的 APK 与校验和。此票可与 066 同批推进，但需要 066 的空壳才能产出 APK。

## 交付

- Android CI job：JDK 17、Android SDK 37、Build-Tools 37.0.0、NDK 29.0.13846066、`ubuntu-24.04`；只构建 `aarch64-linux-android`。
- 预装 `platforms;android-37.0`，验证 AGP 对 `compileSdk 37` 的解析；记录必要的兜底。
- PR 构建 debug APK（无需 secret）；tag 时用 CI 托管的 release key 签名。
- 私钥只从 GitHub Actions secret 注入到临时目录；仓库只提交公开证书/指纹。
- 构建门禁：`zipalign -c -P 16 -v 4` 在 `apksigner` 之前；`apksigner verify` 比对指纹；解包后每个 `.so` 检查 16 KiB 对齐。
- 产出 APK 与 `SHA256SUMS`，上传为 CI artifact。

## 验收

- [ ] CI 在 PR 上构建出 debug APK，无需签名 secret。
- [ ] tag/手动触发构建出 release 签名 APK，`apksigner verify` 与指纹比对通过。
- [ ] `zipalign -P 16` 与 `.so` 对齐检查通过。
- [ ] 仓库中不存在私钥或 keystore 明文。
- [ ] 产出的 APK 可在 Android 17 真机安装。
