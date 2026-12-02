# p2p-net 设计基线

> 高层结构与不变量。实现细节、参数、验收标准以 [docs/SPEC.md](SPEC.md) 为准；本文不重复规格内容。

## 不变量

- **纯 L3（TUN）**：只承诺虚拟 IPv4 可达；不提供 L2/TAP、以太网广播/组播、ARP 或 LAN 自动发现。
- **直连优先且只直连**：业务数据经 `p2p-sdk` 已认证的 QUIC 直连；无直连路径时明确失败，绝不回退到中继/TURN/HTTP 代理。
- **无中心节点**：没有中心数据节点，也没有信令/协调服务器。首次成员关系由用户手工两两建立；已认证节点可通过各自连接上的控制流交换 roster、转发配对信令和地址预留消息，介绍人/接收方按 `origin/ttl` 单跳或多跳转发，`ttl` 是跳数而非时间；控制流不转发业务数据，拓扑仍为 full mesh。
- **配置先行**：普通用户先用 `p2p-net config init` 选择创建/加入并写 XDG 配置，再用 `sudo p2p-net` 启动引擎；root 不代写 `/etc` 或 root 配置，只负责引擎与 TUN。
- **SDK 负责穿透与身份**：ICE/STUN/NAT、QUIC、mTLS 与会话认证、诊断全部由 `p2p-sdk` 提供；本仓库不复制这些实现。
- **core 与界面解耦**：CLI/TUI/GUI 只通过 `net-core` 的 Command/Event 交互，不接触 quinn/SDK 类型。
- **不接管默认路由**：只添加虚拟子网路由；不修改 DNS，不启用转发。

## 结构

```text
TUN (net-core::tun) ⇄ 包路由/泵 (net-core::engine) ⇄ PacketLink (net-core::link)
                                                          │
                                                          └─ QuicDatagramLink ⇄ p2p-sdk ⇄ QUIC DATAGRAM

控制面：(net-core::pairing / introduction / reservation) ⇄ 已认证 QUIC 双向流
        （Roster / PairOffer / PairAnswer / AddressReservation）
        —— 承载 roster、配对信令与地址预留；`ttl` 为跳数，不是时间；不承载业务数据
```

- `net-core`：配置、TUN 生命周期、虚拟 IP/路由、peer 会话、数据面包路径、诊断。
- `net-cli`：v0.1 唯一界面；参数解析与 Event 渲染。
- 后续：`net-tui`/`net-gui`（v0.3）、`android/`（v0.2，自有 VpnService App + JNI core）。

## 数据面

- 一条 QUIC DATAGRAM 承载一个完整 IPv4 包，v0.1 不加应用头、不分片、不重组。
- 每 peer 一条托管 link；TUN 按目的虚拟 IP 查表，队列有界，满时丢弃并计数。
- 链路断开时 TUN 保持，由 SDK managed link 重连；generation 变化时重置统计与队列。
- 介绍配对只在既有已认证连接上增加控制流；`PacketLink` 的数据面不变，介绍人的数据转发计数保持为 0。

## 平台路线

- v0.1：Linux x86_64 ↔ Linux x86_64，CLI。
- v0.2：p2p-net 自有 Android VpnService App（Kotlin + Compose + JNI core），无 root、无 Termux TUN。
- v0.3：桌面 TUI + GUI；Windows/macOS 在其后。

## 里程碑

M0 workspace/CI/配置骨架 → M1 TUN + MockLink → M2 真实 SDK 两机直连 → M3 失败/MTU/清理 → M4 CLI 完整 → rc.3 单层交互/XDG 配置/顺序地址/peer 介绍。详细验收见 [SPEC.md](SPEC.md) §12–13。

## 非目标

L2/TAP、广播/组播、LAN 自动发现、中继/TURN/HTTP 代理、中心数据节点、信令服务器、DHCP、公网自动发现与无人值守自动组网、超过 8 个 peer 的大规模 mesh、v0.1 的持久身份、IPv6、应用层分片/FEC、自定义加密 UDP 后端。详见 [SPEC.md](SPEC.md) §1.3。
