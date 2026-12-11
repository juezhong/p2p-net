---
id: 066
title: Android 空壳与配置向导
status: in-progress
blocked_by: [065]
blocks: [067, 068]
assignee:
labels: [ready-for-agent]
---

# Android 空壳与配置向导

## 目标

在真实 Android 17 手机上安装并打开 App，用现有配置向导完成创建/加入网络，配置写入 App 私有目录，重启后仍显示已配置。此票不启动 VPN、不连接对端。

## 交付

- Tauri 2.13 Android 目标可构建出 `arm64-v8a` debug APK；`minSdk 26`、`compileSdk/targetSdk 37`。
- 提交 `gen/android` 中需要手改的 Gradle/Manifest/资源文件；忽略构建产物与生成资产。
- App 私有数据目录；复用现有 `config.toml`/`reservations.toml` schema，无 Android 专属字段。
- 现有配置向导在手机竖屏可用：创建/加入、本机地址、peer 名称；先配置、后启动。
- 手机基础适配：单列布局、`adjustResize`、safe-area、返回键不退出配置流程。
- Windows-only 插件与设置按平台门控；`gui/` MSRV 升到 Tauri 2.13 要求。
- Windows CI 继续通过。

## 验收

- [ ] Android 17 真机可安装并打开 debug APK。
- [ ] 创建网络与加入网络两条路径都能完成，配置写入 App 私有目录。
- [ ] 杀掉并重开 App 后仍显示已配置状态。
- [ ] 不启动 VpnService、不请求 VPN 授权、不建立 TUN。
- [ ] Windows v0.2 构建与测试不回归。
