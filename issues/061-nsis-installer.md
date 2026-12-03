---
id: 061
title: NSIS 安装包：路径页、WebView2、sidecar 与运行阻断
status: in-progress
blocked_by: [054, 058]
blocks: [062]
assignee: Claude Code
---

# NSIS 安装包：路径页、WebView2、sidecar 与运行阻断

## 目标

交付可安装的 Windows v0.2 单 `setup.exe`：per-user 安装、全新安装强制手选路径、升级预填、WebView2 兜底、`net-engine.exe`/`wintun.dll`/许可证布局正确、引擎运行时安装被阻断。此票只做基础安装/正常卸载；彻底清理归 062。

## 交付

- Tauri NSIS `setup.exe`，`installMode: currentUser`，x64，`SimpChinese` + `English`，GPL-2.0 许可证页与 Wintun Prebuilt Binaries License。
- 全新安装不预填路径，必须显式选择；校验非空、非盘符根、非 UNC、可写、非受保护路径；升级预填上次路径；取消不修改系统。
- `webviewInstallMode: downloadBootstrapper`；干净 Win10 缺失时联网安装；离线失败给明确指示。
- 布局：去 target triple 的 `net-engine.exe` 与 `p2p-net.exe` 同目录；`wintun.dll` 与许可证同目录；不写 `System32`/`ProgramData`/`HKLM`/机器级配置。
- `NSIS_HOOK_PREINSTALL`/`PREUNINSTALL` 调用 `CheckIfAppIsRunning "$INSTDIR\net-engine.exe"`；引擎运行时不强杀，提示先停止网络并中止。
- 基础卸载：删除应用目录与 `logs`，保留数据目录（含安装目录内的 `data` 跳过）；不调用管理员彻底清理。
- 未签名：发布物附 `SHA256SUMS`，文档明确 SmartScreen“未知发布者”；不提前打 tag。
- Windows CI：bundle、布局、未签名校验、SHA256、静默安装/卸载 smoke。

## 验收

- [ ] 真实 Win10/11：全新安装强制手选路径；空格/中文路径可用；不可写/盘符根/UNC 被拒；升级预填上次路径。
- [ ] 引擎运行时安装/卸载被拒并提示；GUI 运行时可被关闭或提示。
- [ ] 干净 Win10 缺 WebView2 时联网安装；离线失败提示正确。
- [ ] 安装后 `p2p-net.exe`、`net-engine.exe`、`wintun.dll` 同目录且可启动/停止。
- [ ] 正常卸载删除应用目录/日志、保留数据；SmartScreen 与 SHA256 说明一致。
- [ ] Windows CI bundle + 安装/卸载 smoke 通过。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --target x86_64-pc-windows-msvc
cargo tauri build
# Windows CI / 真机
setup.exe /S
sha256sum -c SHA256SUMS
```

## 真机/CI 边界

- CI 可验证 bundle、目录布局、未签名产物、SHA256 与静默安装/卸载；**NSIS 空目录页、路径校验、WebView2 联网兜底、SmartScreen 必须真机**。
- 彻底清理/共享 Wintun 驱动保护归 062；最终验收归 063。

## 备注

- 不做 MSI/ARM64/便携包/自动更新/机器级安装。
