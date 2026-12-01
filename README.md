# p2p-net

安全 P2P 虚拟网络（L3 TUN / 游戏）

> **状态：v0.1 规格已冻结，实现进行中（M0 起）。** 实现依据见 [docs/SPEC.md](docs/SPEC.md)，任务图见 [issues/](issues/)。上手顺序：[AGENTS.md](AGENTS.md) → [docs/WORKFLOW.md](docs/WORKFLOW.md) → [docs/STATUS.md](docs/STATUS.md) → [docs/SPEC.md](docs/SPEC.md)。

## 产品目标

在 Linux x86_64 上提供两节点（可扩展到 2–8 节点 full mesh）的三层虚拟私有网络：每台机器一个 L3 TUN 接口，虚拟 IPv4 包经 `p2p-sdk` 的已认证 QUIC 直连，用 **QUIC DATAGRAM** 传输。无中继、无 TURN/HTTP 代理、无中心数据节点、无信令服务器；配对由用户手工两两完成。

使用 Rust + Tokio，共享 [p2p-sdk](https://github.com/juezhong/p2p-sdk) 的 ICE、NAT/IPv4/IPv6、身份认证、Quinn/QUIC、诊断能力。所有业务数据直连、端到端加密，不经信令服务器中继。界面按版本交付：v0.1 CLI，v0.2 Android 自有 VpnService App，v0.3 桌面 TUI/GUI；三种桌面界面共享同一 `net-core`。

- 实现规格：[docs/SPEC.md](docs/SPEC.md)
- 高层结构与不变量：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 当前进度：[docs/STATUS.md](docs/STATUS.md)
