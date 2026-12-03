# 开发与构建

面向贡献者与本地构建。用户安装与日常使用见 [USAGE.md](USAGE.md)；实现规格见 [SPEC.md](SPEC.md)，高层结构与不变量见 [ARCHITECTURE.md](ARCHITECTURE.md)，Agent 入口见 [AGENTS.md](../AGENTS.md) 与 [WORKFLOW.md](WORKFLOW.md)。

## 从源码构建

需要 Rust 1.85+。

```bash
cargo build --release
sudo install -Dm0755 target/release/p2p-net /usr/bin/p2p-net
sudo install -Dm0644 README.md /usr/share/doc/p2p-net/README.md
```

不需要预先创建 `/etc/p2p-net`。首次使用时以普通用户运行 `p2p-net config init` 生成用户配置；`sudo` 只用于启动引擎与创建 TUN。


## 测试与门禁

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

真实双机、真实 NAT 与 v0.1 验收状态以 [STATUS.md](STATUS.md) 为准；未实测项不会在本文声称已验证。

## 发布产物

命名、平台矩阵与校验规则见 [ARTIFACTS.md](ARTIFACTS.md)；发布流程与 tag 约定见 [WORKFLOW.md](WORKFLOW.md) 与 `issues/` 中的发布票。

## Windows v0.2 NSIS 安装包（仅 Windows 构建机）

实现规格见 `docs/SPEC.md` §18.8。Windows 安装包无法在 Linux 上构建（需要
MSVC、Tauri/NSIS 与 WebView2 构建环境），仓库只提交配置、NSIS 模板/hook 与
CI 任务；**本仓库当前没有提交任何 `setup.exe`**。

### 1. Vendoring 官方 Wintun

仓库不提交 Wintun 二进制或许可证文本。构建前在 Windows 上运行：

```powershell
./scripts/windows/vendor-wintun.ps1
```

脚本下载官方 `wintun-0.14.1.zip`，先校验整个 ZIP 的 SHA256
`07c25618…4ef51`，再校验解出的 `wintun/bin/amd64/wintun.dll` 的 SHA256
`e5da8447…afce`，最后把 `wintun.dll` 与 `wintun/LICENSE.txt`（安装为
`wintun-LICENSE.txt`）复制到 `gui/src-tauri/third-party/`。任何哈希不符都会
中止，绝不打包或伪造非官方文件。输出目录已在 `.gitignore` 中；同目录的
`NOTICE.txt` 是仓库自有的事实性归属说明，随包安装为 `NOTICE.txt`。

两个哈希是不同文件，不能混用：ZIP 用于下载校验，DLL 用于运行时校验
（`net_core::tun::wintun_policy`）。

### 2. 构建 setup.exe

```powershell
./scripts/windows/bundle.ps1
```

脚本依次：vendor Wintun、`cargo build --release -p net-engine --target
x86_64-pc-windows-msvc`、把引擎按 target triple 放到
`gui/src-tauri/binaries/net-engine-x86_64-pc-windows-msvc.exe`（Tauri 打包时
去 triple，安装为 `net-engine.exe`）、构建前端并执行
`npx tauri build --target x86_64-pc-windows-msvc --config
<绝对路径>/tauri.bundle.conf.json`。sidecar 与 Wintun 文件只存在于
`gui/src-tauri/tauri.bundle.conf.json` 这个 overlay 中，`tauri.conf.json`
本身不引用它们，因此没有 Windows 资产的机器仍可 `cargo check`/`clippy` GUI。
产物重命名为 `dist/windows/p2p-net-v0.2.0-windows-x64-setup.exe` 并生成
`SHA256SUMS`。

`bundle.installMode` 为 `currentUser`，安装不需要管理员；`net-engine.exe`
仍由 GUI 在“启动网络”时按需 UAC 拉起。安装器不写 `System32`、
`ProgramData`、`HKLM` 或机器级配置。

### 3. 安装器行为

- `gui/src-tauri/nsis/installer.nsi` 基于 Tauri CLI **v2.13.0** 的上游模板
  （未修改模板 SHA256 `c9de2fe1…b6a551`），本地补丁均以 `p2p-net patch`
  标注。Tauri 升级时必须重新对照上游模板复核补丁。
- 全新交互安装不预填安装路径；目录页离开时校验非空、非盘符根、非 UNC、
  非受保护系统目录、可写（在最近的已存在父目录试写临时文件），失败留在
  页面提示。升级/覆盖安装从 HKCU 注册表预填上次路径；取消安装不创建目录。
- 静默/被动/更新安装（`/S`、`/P`、`/UPDATE`）保留 `%LOCALAPPDATA%\p2p-net`
  作为确定性默认路径，供 CI smoke 使用。
- `NSIS_HOOK_PREINSTALL`/`PREUNINSTALL` 检查 `net-engine.exe` 是否运行；引擎
  是提权进程，安装器无权限关闭，因此只提示“先在 p2p-net 中停止网络”并中止，
  **绝不强杀**。GUI 运行时按上游 Restart Manager 行为处理。
- 基础卸载删除应用文件、sidecar、`wintun.dll`、许可证与 `logs`，保留数据目录
  （默认 `$INSTDIR\data`，卸载器不递归删除）。
- 票 062：交互卸载默认选中“彻底清理（需要管理员）”，通过一次 UAC 运行
  `net-engine.exe --cleanup --config <DataDir>\config.toml --result-file <临时文件>`；
  从用户真实配置派生 `[tun] name`，仅当 HKCU 指针或 `config.toml` 不存在时才退回
  `--tun-name p2pnet0`。取消 UAC 仍删除应用文件，并给设备管理器/`pnputil`
  手动清理说明，不声称已清理成功。静默、被动与 `/UPDATE` 卸载跳过该交互。
  `--cleanup` 只删 p2p-net 自己的适配器（确定性 GUID + `P2PNet Tunnel` 描述），
  仅当系统没有其他 Wintun 适配器时才卸载共享驱动。`ExecShellWait` 不返回子进程
  退出码，因此引擎在退出前（包括 12/16）把 `ok`/`failed` 写入 `--result-file`；
  安装器读取该文件，只有 `ok` 才显示成功。数据目录与
  `HKCU\Software\p2p-net\DataDir` 保留。
- `webviewInstallMode` 为 `downloadBootstrapper`：干净 Win10 缺 WebView2 时联
  网安装；离线失败由安装器报错，发布说明需给出手动安装指引。
- `nsis/languages/{English,SimpChinese}.nsh` 通过 `customLanguageFiles` 覆盖
  Tauri CLI v2.13.0 的内置消息：WebView2 安装失败时给出 Evergreen Runtime 的
  手动安装 URL，引擎仍在运行时提示“先在 p2p-net 中停止网络”。这两个文件是
  完整替换，升级 Tauri 时必须重新对照上游语言文件复核。

### 4. 未签名与发布

v0.2 **不签名**。`SHA256SUMS` 由 `bundle.ps1` 生成；发布说明必须明确
Windows SmartScreen 会显示“未知发布者”，并提供 `sha256sum -c SHA256SUMS`
（或 PowerShell `Get-FileHash`）校验命令。不提前创建 tag/Release。

`windows-nsis` CI 任务（`windows-latest`）只验证 bundle 产物、安装后文件布局、
未签名状态、静默安装/卸载与数据保留、SHA256；**空目录页、路径校验、WebView2
联网兜底与 SmartScreen 必须真机验收（SPEC §18.11.2）**，CI 通过不代表这些项
通过。
