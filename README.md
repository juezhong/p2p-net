# p2p-net

安全 P2P 虚拟网络（L3 TUN / 游戏）

> **状态：v0.2.0 已发布。** Windows 10/11 x86_64 GUI（普通权限 Tauri 2 GUI + 按需 UAC 的 `net-engine.exe` + Wintun）与 Linux x86_64 CLI（v0.1.0）在同一个 Release 提供；Android v0.3 计划中，macOS 未发布。Windows 安装包未签名，SmartScreen 会提示“未知发布者”，请用 `SHA256SUMS` 校验。Release：<https://github.com/juezhong/p2p-net/releases/tag/v0.2.0>。

## 项目简介

p2p-net 在 Linux x86_64 上提供两节点起步、目标 2–5 台（硬上限 8 个 peer）的三层虚拟私有网络。每台机器一个 L3 TUN 接口，虚拟 IPv4 包经 [p2p-sdk](https://github.com/juezhong/p2p-sdk) 的已认证 QUIC 直连，用 **QUIC DATAGRAM** 传输。

- **无中继**：不使用 TURN、HTTP 代理、中心数据节点或信令服务器；没有直连路径时明确返回 `NoDirectPath`，不会静默回退。
- **手工建立成员关系**：首次配对由用户在两台机器间交换 INVITE/REPLY；已连接成员可通过已认证控制流介绍新成员，介绍人只单跳转发配对信令，不转发任何数据。
- **端到端加密**：业务数据只在成员之间直连，信任与会话由 SDK 的 mTLS 和会话认证建立。

界面按版本交付：v0.1 Linux CLI（已发布）；v0.2 Windows 10/11 x64 GUI（已发布）；v0.3 Android 自有 VpnService App（计划中）；桌面 TUI 后置。所有界面共享同一 `net-core`。

## 核心特性

- **全互联、无中心**：任意两个成员直接建链；`.1` 只是初始网络创建者，不是常驻中心。
- **配置先行**：普通用户先 `p2p-net config init` 登记本机地址，再 `sudo p2p-net` 启动引擎；启动后进入命令菜单，用 `invite`/`join` 显式连接。
- **地址预留**：配置阶段的 `reserve` / `reserve ack` 生成短凭证与回执，地址跨进程持久化；没有自动过期、租约或定时回收。
- **可读的选择列表**：裸 `invite`/`disconnect` 始终列出候选并要求显式选择，不设默认项；支持本机 peer 显示名寻址。
- **可靠的离开与重连边界**：优雅退出会向所有已连接 peer 发送 `GoingAway`；对端崩溃/拔网约 30 秒检出并进入“重连中”；bootstrap 丢失后最多再尝试 60 秒，仍无新连接则进入可操作的“失败”状态，不伪造离线通知、不自动重新配对。
- **按需运行**：Linux v0.1 为单二进制；Windows v0.2 由普通权限 GUI + 按需 UAC 的提权引擎组成。都不提供常驻服务或服务管理器 unit；TUN、路由与控制通道仅在运行期间存在，退出时清理。
- **规模与地址**：2–5 台目标，硬上限 8 个 peer；固定 `/24` 虚拟子网，地址从 `.2` 递增到 `.254`，`.1` 固定；TUN MTU 1160。

## 平台与路线

| 版本 | 平台 / 界面 | 状态 |
| --- | --- | --- |
| v0.1 | Linux x86_64，CLI | 已发布 `v0.1.0` |
| v0.2 | Windows 10/11 x86_64，Tauri 2 GUI | 已发布 `v0.2.0` |
| v0.3 | Android，自有 VpnService App | 计划中 |
| 后续 | 桌面 TUI；macOS | 计划中 |

v0.1 支持 Linux x86_64；需要 `/dev/net/tun` 与 `CAP_NET_ADMIN`。Windows v0.2 使用普通权限 GUI + 按需 UAC 的 `net-engine.exe` 提权引擎 + Wintun，详见 [SPEC §18](docs/SPEC.md)；只增加 `10.77.0.0/24` 的直连路由，不接管默认路由与 DNS。Android v0.3 将使用自有 VpnService App，不依赖 root、Termux TUN 或 `CAP_NET_ADMIN`。L2/TAP、以太网广播、LAN 自动发现不在承诺范围内。

## 安装与启动

### Windows 10/11 x64

从 [v0.2.0 Release](https://github.com/juezhong/p2p-net/releases/tag/v0.2.0) 下载：

- `p2p-net-v0.2.0-windows-x64-setup.exe`
- `SHA256SUMS`

```powershell
Get-FileHash .\p2p-net-v0.2.0-windows-x64-setup.exe -Algorithm SHA256
Get-Content .\SHA256SUMS
```

校验一致后运行 `setup.exe`。全新安装要求手选安装目录；首次启动选择数据目录。安装包未签名，SmartScreen 提示“未知发布者”属于预期。

### Linux x86_64

从 Release 下载静态 musl 产物（任意 Linux x86_64，推荐）：

```bash
VERSION=v0.1.0
curl -LO "https://github.com/juezhong/p2p-net/releases/download/${VERSION}/p2p-net-${VERSION}-linux-x86_64-musl"
curl -LO "https://github.com/juezhong/p2p-net/releases/download/${VERSION}/SHA256SUMS"
sha256sum -c SHA256SUMS
chmod +x "p2p-net-${VERSION}-linux-x86_64-musl"
sudo install -m 0755 "p2p-net-${VERSION}-linux-x86_64-musl" /usr/local/bin/p2p-net
```

然后以普通用户初始化配置，再启动引擎：

```bash
p2p-net config init     # 唯一角色选择点：邀请方或加入方
sudo p2p-net            # 启动引擎并进入命令菜单
```

完整的配置、预留、配对、命令与排障说明见 [docs/USAGE.md](docs/USAGE.md)。

## 文档

- [使用指南](docs/USAGE.md)：安装、配置、配对、运行与常见问题
- [开发与构建](docs/DEVELOPMENT.md)：从源码构建、测试与发布产物
- [实现规格](docs/SPEC.md)：唯一实现规格
- [设计基线](docs/ARCHITECTURE.md)：高层结构、不变量与非目标
- [当前状态](docs/STATUS.md)：版本、验证结果与未验证项
- [发布产物](docs/ARTIFACTS.md)：平台矩阵、命名与校验
- [任务图](issues/)：实现票与依赖关系
- [Agent 开发入口](AGENTS.md) / [开发工作流](docs/WORKFLOW.md)

## 许可证

GNU General Public License v2.0，见 [LICENSE](LICENSE)。
