---
id: 056
title: 首个 Windows 真实端到端：引擎 + Wintun + Linux 配对
status: in-progress
blocked_by: [054, 055]
blocks: [058]
assignee: Claude Code
---

# 首个 Windows 真实端到端：引擎 + Wintun + Linux 配对

## 目标

把真实 Wintun provider 接进 `net-engine.exe`，用一个最小 headless 测试客户端走真实 UAC、命名管道、配置面和数据面，与 Linux v0.1.0 完成一次配对并 ping/TCP/UDP 互通。这是第一条贯穿 Windows 进程、IPC、TUN、SDK、Linux 互操作的 tracer bullet；不做 GUI。

## 交付

- 引擎在 Windows 上按平台选择 `WintunProvider`；UAC 后 preflight 覆盖令牌、DLL、适配器残留、路由权限、日志/数据目录可写。
- headless 测试客户端（非发布形态）复用真实管道协议与纯配置 API：启动引擎、`subscribe`、创建/加入配置、`reserve`/`reserve ack`、连接 INVITE/REPLY、显示 peer 事件、`stop`。
- 与 Linux v0.1.0 双向互操作：Windows 创建/Linux 加入，Linux 创建/Windows 加入；`p2pjoin1:`/`p2pack1:` 与 `p2pnet1:` 的 INVITE/REPLY 全链路。
- 记录脱敏证据：Windows build、UAC、管道握手、适配器/路由、MTU 读回、ping/TCP/UDP、退出清理。
- 发现协议/生命周期缺陷时在本票内修复；不引入 GUI 或安装包。

## 验收

- [ ] 真实 Win10 22H2/19045 x64 与真实 Win11 x64，各自与真实 Linux v0.1.0 双向配对成功。
- [ ] TUN 上双向 `ping`、TCP、UDP 通；有效 MTU 1160；无中继回退。
- [ ] UAC 取消/失败有明确错误；管道握手与 ACL 正常；over-the-shoulder 至少记录一次。
- [ ] 退出/`stop`/GUI 进程模拟退出后适配器与 `10.77.0.0/24` 路由清理；默认路由/DNS 不变。
- [ ] 引擎崩溃/`taskkill /F` 后下次启动按限定范围清理残留。
- [ ] 证据写入 `docs/STATUS.md`，未通过项明确列出。

## 验收命令

```bash
# Windows（管理员终端）/ Linux
net-engine.exe --pipe '\\.\pipe\p2p-net-test-<hex>' --nonce <hex> --gui-pid <pid> \
  --protocol-version 1 --config "C:\path\config.toml" --data-dir "C:\path\data" \
  --log-dir "C:\path\logs"
# 测试客户端按配置/配对流程驱动；Linux 端使用 v0.1.0 CLI
p2p-net config init
sudo p2p-net
ping 10.77.0.2
nc -vz 10.77.0.2 12345
# 清理复查
Get-NetAdapter | Where-Object InterfaceDescription -like '*Wintun*'
Get-NetRoute -AddressFamily IPv4 | Where-Object DestinationPrefix -eq '10.77.0.0/24'
Get-DnsClientServerAddress
```

## 真机/CI 边界

- CI 只能编译与跑 mock；**真实 UAC、Wintun 驱动、地址/路由、SDK Windows 行为、与 Linux 的配对都必须真机**。
- 不使用虚拟机/WSL/netns/loopback 冒充。
- 本票只证明 headless 端到端；GUI 的启动/停止归 058，配对界面归 059，最终 21 项验收归 063。

## 备注

- 本票可能暴露 `p2p-sdk` 的 Windows 行为问题；若需要修改 SDK，按跨仓规则在 `p2p-sdk` 立票，本仓库只升级 rev。

## Resolution（源码与 headless harness 完成；真机验收未执行，状态保持 open）

- 分支 `feat/056-windows-first-e2e`（基于 `feat/windows-v0.2` tip `830628e`）；提交见分支日志。
- 引擎：`net-engine` 在 Windows 上选择真实 `net_core::tun::WintunProvider`（ticket 054/055 已完成，本票复核无占位）。UAC 后 preflight 扩展为：令牌提升 → `wintun.dll` SHA256 + 强制加载（Authenticode `verify_binary_signature`）→ 残留适配器名称+确定性 GUID/活会话探测 → Administrators 成员资格（路由权限非破坏性代理）→ 数据/配置/日志目录可写；失败发 `fatal`、退出 11。
- Harness：隐藏的 `headless-e2e`（`--features test-tun`，非发布）复用真实管道协议与 `FileConfigApi`/`Engine` 命令面，支持创建/加入配置、离线/在线 `Reserve`/`ReserveAck`、`QueryInviteCandidates`、`Pair` 的 INVITE/REPLY、事件打印与 `stop`；另提供 `--smoke`（mock TUN、无真实对端）供 Windows CI 验证命令链路。运行命令与证据模板见 `docs/STATUS.md` 的票 056 条目。
- 自动化：Linux `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；Windows GNU 代理 `cargo clippy -p net-engine --target x86_64-pc-windows-gnu --features test-tun --all-targets -- -D warnings` 与 `cargo clippy -p net-core --target x86_64-pc-windows-gnu -- -D warnings` 通过（仅编译，未运行）。
- **验收框保持未勾选**：真实 Win10/11 x64、真实 UAC、真实 Wintun、真实 Linux v0.1.0 双向配对、ping/TCP/UDP、MTU 1160、路由/DNS 不变、崩溃残留清理、无中继回退均未执行；CI/mock 不替代真机证据。最终 21 项归票 063。
