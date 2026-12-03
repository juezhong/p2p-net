---
id: 054
title: Wintun provider 与 Windows TUN 自检
status: in-progress
blocked_by: [053]
blocks: [056, 061]
assignee: Claude Code
---

# Wintun provider 与 Windows TUN 自检

## 目标

在真实 Windows 10/11 x64 上创建 Wintun L3 适配器、配置虚拟地址/MTU/仅 `10.77.0.0/24` 路由，并能收发完整 IPv4 包、退出时清理；同时提供一个仅用于验证的引擎自检模式，不新增用户 CLI。

## 交付

- `net-core` Windows TUN 实现：加载安装目录下的官方 AMD64 `wintun.dll`（完整路径 + `SetDefaultDllDirectories` 兜底），校验 SHA256/签名者；`wintun-bindings` 管理 adapter/session/ring。
- 适配器生命周期：`open`-first；确定性 GUID（由 `tun_name` 派生）+ tunnel type `P2PNet`；只清理可确认属于本产品的残留适配器；无法确认或会话占用时返回 `tun.device_busy`，绝不删除/重命名他人 Wintun 适配器。
- 地址/MTU/路由：`CreateUnicastIpAddressEntry`（`DadTransmits=0`，5 s 内到 Preferred）、`SetIpInterfaceEntry(NlMtu)` + `GetIpInterfaceEntry` 读回断言、`CreateIpForwardEntry2` 只加 `10.77.0.0/24` on-link（NextHop `0.0.0.0`）；禁止默认路由/DNS/netsh。
- `AsyncSession` 适配现有 `PacketSource`/`PacketSink`；清理顺序为停数据面 → 删路由 → 结束 session → 删适配器；写失败致命。
- `net-engine.exe --self-test-tun --config <绝对路径>`：提权后创建适配器/地址/MTU/路由，发送并接收一个测试包，清理后退出；失败给稳定错误码。该模式不是用户界面，不进入发布文档。
- Linux 路径逐项不变；Windows CI 只编译，不装驱动。

## 验收

- [ ] 真实 Win10/11 x64：适配器创建成功，地址与 MTU 1160 读回一致，路由只多出 `10.77.0.0/24`，默认路由/DNS 不变。
- [ ] 自检能读写 IPv4 包；退出后适配器与路由消失。
- [ ] 残留适配器可被下次启动限定清理；有他人 Wintun 适配器时不误删。
- [ ] `taskkill /F` 后残留并被下次启动清理。
- [ ] Windows 目标 `cargo check/clippy` 通过；Linux 测试不回归。

## 验收命令

```bash
# Linux / Windows CI
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check -p net-core -p net-engine --target x86_64-pc-windows-msvc

# 真实 Windows（管理员终端）
net-engine.exe --self-test-tun --config "C:\path\to\config.toml"
Get-NetAdapter | Where-Object InterfaceDescription -like '*Wintun*'
Get-NetIPInterface -AddressFamily IPv4 | Where-Object InterfaceAlias -eq 'p2pnet0'
Get-NetRoute -AddressFamily IPv4 | Where-Object DestinationPrefix -eq '10.77.0.0/24'
Get-DnsClientServerAddress
# 退出后复查：适配器/10.77.0.0/24 路由不存在
```

## 真机/CI 边界

- CI：Windows 编译/clippy、纯逻辑单测；**不安装驱动、不触发 UAC、不验证地址/路由实效**。
- 真机：驱动安装、DAD 时延、MTU 读回、路由/DNS 不变、残留清理必须在真实 Win10/11 x64 执行并记录。
- 仅完成本票不宣称 Windows 数据面可用；端到端归 056，最终验收归 063。

## 备注

- 不使用 `tun` 0.7 的 Windows 后端；不使用 WFP 替代 Wintun。
- 第一次创建适配器会安装官方签名驱动，这是预期系统落点。

## Resolution（源码完成；真机验收未执行）

- 分支 `worktree-agent-a990cca972f66789d`（基于 `feat/windows-v0.2` tip `9b39609`）；提交见分支日志。
- 源码：`net-core::tun::windows::WintunProvider`（`TunProvider`）替换占位；`net-core::tun::wintun_policy` 提供平台无关策略；`net-engine` 最小骨架与隐藏 `--self-test-tun`。
- 依赖：`wintun-bindings = "=0.7.40"`（`async` + `verify_binary_signature`）；`windows-sys` 新增 IP Helper/Ndis/WinSock/LibraryLoader features；`sha1`/`sha2` 用于 GUID 与 DLL SHA256。
- 自动化：Linux `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；Windows 代理 `cargo check -p net-core -p net-engine --target x86_64-pc-windows-gnu` 与同目标 `cargo clippy`（lib/bin）通过。
- 未勾选的真机项：驱动首装/UAC、DAD 实际耗时、MTU 读回、默认路由/DNS/NLA 不变、`taskkill /F` 残留、重名冲突、ICMP 自检往返、Authenticode 运行结果。本机为 Linux，无法执行；这些归票 063（§18.11），CI 只编译。

