# p2p-net v0.1 开发规格

> 状态：**规格冻结，尚无实现代码**。本文是实现唯一依据；`docs/ARCHITECTURE.md` 只保留高层结构与不变量，冲突时以本文为准。
>
> 基线：2026-12-01。规格由 wayfinder 决策票汇总而成（见工作区 `.scratch/p2p-net-v0/`），采纳各票建议；与建议不一致之处在正文中单独说明。
>
> 证据标注：`【已验证】` 表示有源码/官方文档/实测支撑；`【未验证】` 表示设计推断，必须在对应里程碑实测，未实测前不得对用户宣称可用。

## 1. 目标与成功标准

### 1.1 目标

交付一个 Linux x86_64 上的两节点（可扩展到 2–8 节点 full mesh）三层虚拟网络：

- 每台机器创建一个 L3 TUN 接口，分配私有虚拟 IPv4。
- 节点之间通过 `p2p-sdk` 的已认证 QUIC 直连，使用 **QUIC DATAGRAM** 承载原始 IPv4 包。
- 无中继、无 TURN/HTTP 代理、无中心数据节点、无信令/协调服务器；配对由用户手工两两完成。
- v0.1 只交付 CLI；`net-core` 与界面解耦，后续 TUI/GUI/Android 复用同一 core。

### 1.2 成功标准（v0.1 Gate）

全部满足才算 v0.1 完成：

1. 两台独立的 Linux x86_64 机器（不是 localhost、不是同一 CI job 内的假连接）通过真实网络配对成功。
2. 双方虚拟 IP 互相 `ping` 通；跨机 `iperf3`/`nc` 的 TCP 与 UDP 均可通。
3. LAN 场景一次、至少一种 NAT 场景一次；记录脱敏证据。
4. 路径不允许直连时，明确报 `NoDirectPath` 并退出/标记失败，**不出现任何中继回退**。
5. 进程正常退出、`SIGINT`、崩溃三种情况下都不残留 TUN 接口与路由。
6. 默认路由不被接管；断开 p2p-net 后物理网络不受影响。
7. `cargo fmt --check`、`cargo clippy -D warnings`、`cargo test --workspace` 全绿。

### 1.3 非目标（v0.1）

- 通用 L2/TAP、以太网广播/组播、ARP、LAN 自动发现（理由与 Tailscale 先例见研究 004）。
- 中继、TURN、HTTP 代理、中心数据节点、信令/协调服务器。
- 自动组网、自动发现 peer、NAT 变化后的自动重配对。
- 持久身份与 known-peer 信任持久化（v0.2 再定）。
- IPv6、Android、Windows/macOS、TUI/GUI（版本路线见 §14）。
- 应用层分片/重组、FEC/冗余、自定义加密 UDP 后端、多路径调度。

## 2. 术语

| 术语 | 含义 |
| --- | --- |
| 虚拟网络 | 一组共享同一虚拟 IPv4 前缀、可互相直达的节点。v0.1 一个进程只服务一个虚拟网络。 |
| 虚拟 IP | 分配给某节点 TUN 接口的私有 IPv4 地址，如 `10.77.0.1`。同时作为 v0.1 的 peer 标识。 |
| Peer | 另一个已配对节点；由虚拟 IP 唯一标识。 |
| 会话 | 本端与某个 peer 之间的一条 SDK 认证 QUIC 连接及其托管生命周期。 |
| 链路（Link） | `net-core` 对“可收发 IP 包的数据通道”的抽象；v0.1 唯一实现是 QUIC DATAGRAM。 |
| DATAGRAM | RFC 9221 的不可靠 QUIC 数据报；不重传、不保证顺序、受拥塞控制。 |
| 配对 | 通过带外交换 INVITE/REPLY 并核对比较码，建立互信并拿到直连候选的手工流程。 |
| 配对即信任 | 本次会话内，配对成功后即信任对端；v0.1 不跨进程持久化。 |
| 直连 | 双方通过 SDK 打洞得到的 UDP 路径直接通信；不含任何第三方转发。 |
| 有效 MTU | TUN 实际生效的 MTU，取配置值与当前链路可承载包长的较小者。 |

## 3. 产品模型

### 3.1 虚拟网络模型

- 纯 L3：只承诺“虚拟 IP 可达”，等价于一条点对点/多点的 IP 链路。
- 默认虚拟子网 `10.77.0.0/24`；`.0` 为网络地址、`.255` 为广播地址，均不可分配。
- 每个节点静态配置自己的虚拟 IP，以及已知 peer 的虚拟 IP；交互模式按 §8.1 从 INVITE 生成本机地址，不做 DHCP 或运行时自动分配。
- 路由：只添加虚拟子网路由到 TUN，**不接管默认路由**，不修改 DNS。
- 广播/组播：TUN 是单播接口；广播依赖型 LAN 发现（mDNS/SSDP/游戏房间列表）不在承诺范围。
- 一个进程一个虚拟网络；多网络需要多进程/多 TUN，v0.1 不支持。

### 3.2 信任与授权

- 配对成功即在本会话内信任对端；比较码是唯一的人工身份确认手段。
- 所有 peer 流量必须走 SDK 已认证的 QUIC link（mTLS + 会话 HMAC）；`net-core` 不自行实现加密或身份。
- v0.1 不持久化身份，也不保存 known-peer；进程重启后必须重新配对。
- 无直连路径时的行为是**明确失败**，不是降级到中继。

### 3.3 关闭语义

- 用户主动 `disconnect`：只关闭该 peer 的会话，TUN 与其他 peer 不受影响。
- `run` 退出：停止接受新连接，关闭全部会话，关闭 TUN fd（内核删除接口与路由），删除控制 socket。
- 异常退出：依赖 RAII guard + `SIGINT`/`SIGTERM` 处理；仍有残留时，下次启动检测同名接口并报错，不静默接管。
- 底层链路断开不等于退出：TUN 保持，状态进入 `Reconnecting`，由 SDK managed link 重连。

### 3.4 明确不做

- 不做任何形式的数据转发/中继，包括“帮其他 peer 转发”的星型拓扑；对端只收发属于自己的流量。
- 不做 L2 网桥、不做 TAP、不做以太网帧封装。
- 不做跨进程/跨重启的会话恢复。
- 不做“一键组网”；新增 peer 必须重新手工配对。

## 4. 架构与 workspace

### 4.1 目标布局

```text
p2p-net/
├── Cargo.toml                 # workspace，固定 p2p-sdk rev
├── Cargo.lock                 # 提交
├── crates/
│   ├── net-core/              # 业务核心：配置、TUN、link、会话、诊断
│   └── net-cli/               # v0.1 唯一界面；bin 名 p2p-net
│   # net-tui/、net-gui/ 在 v0.3 落地时创建，不在 M0 建空 crate
├── android/                   # v0.2：Gradle 工程 + JNI 绑定 crate
├── docs/
│   ├── SPEC.md                # 本文（唯一实现规格）
│   ├── ARCHITECTURE.md        # 高层结构与不变量
│   ├── STATUS.md              # 进度与实测证据
│   └── WORKFLOW.md            # 开发流程
├── issues/                    # map 关闭后落地的实现票
└── README.md / AGENTS.md
```

- v0.1 只编译 `net-core` + `net-cli`；TUI/GUI 在 v0.3 加成员，避免空 crate 和虚假进度。
- Android 不在 workspace 内强行编译；Rust core 以 `cdylib` 供 JNI 使用（v0.2）。

### 4.2 边界

- `net-core` 不依赖任何 UI crate，不读 stdin/stdout，不做参数解析。
- `net-cli` 只做参数解析、Command 发送、Event 渲染；不直接接触 `quinn`、`p2p-sdk` 类型。
- 所有 SDK 调用集中在 `net-core::link`（QUIC 实现）与 `net-core::pairing`；其他模块只看到 `PacketLink`/领域类型。
- `quinn::Connection`、`ManagedAuthenticatedLink` 不进入公共 API；由 `QuicDatagramLink` 内部持有并保活。

### 4.3 数据面拓扑

- full mesh：N 个节点两两建立独立会话，每对一条数据 link。
- 每个 peer 独立状态、独立队列、独立失败域；一个 peer 断开不影响其他 peer。
- 规模：目标 2–5 台，硬上限 8 台（配置校验拒绝超过 8 个 peer）。
- 无中心节点；任何节点都不转发不属于自己的包。

### 4.4 依赖与 SDK 基线

- Rust + Tokio；QUIC 由 `p2p-sdk` 提供，禁止在本仓库复制 ICE/STUN/NAT/TLS/身份实现。
- v0.1 基线：`p2p-sdk` **0.2.0**，commit `e2f5cfb`（ADR-0004 评审修复后的 tip，已合入 SDK `main`）。相对旧的 `d4cdd2e` 基线，它提供 `TransportTuning`、`LinkOptions { prefer_shared_path }`、`max_datagram_size()` facade、`DirectPeerError::NoDirectPath` 与 `ManagedLinkStatus.local_udp/remote_udp`。
- workspace `Cargo.toml` 使用 `https://github.com/juezhong/p2p-sdk` + 固定 `rev`（`e2f5cfb…`），`Cargo.lock` 锁定同一 rev；干净 checkout 可直接构建，无需本地 SDK 检出。不使用 `path` 依赖，因为 `cargo fmt --all` 会格式化本地 path 依赖、改写 SDK 检出，且与发布形态不一致。见 [issues/001](../issues/001-workspace-skeleton.md) 与 `docs/STATUS.md`。
- 不使用已推送的 `d4cdd2e`：它没有 P0/P1 API，无法满足 §5.5、§6.5 与 §15 的验收。
- 依赖只允许通过 workspace 统一版本表引入；`net-cli` 不得直接依赖 `p2p-sdk` 或 `quinn`。

## 5. 包路径与线格式

### 5.1 线格式（v0.1）

- 一条 QUIC DATAGRAM 的 payload **就是**一个完整的 IPv4 包，不加应用层头、不做分片、不做重组。
- 接收方把 payload 原样写入 TUN。
- v0.1 要求两端运行同一 major 规格；无版本协商。若未来需要应用头/版本号，必须作为不兼容变更升级，并在升级前通过配置项显式声明。
- 选择“零头”的理由：TUN MTU 1160 与 1200 路径下的 DATAGRAM 上限（约 1162 字节）几乎没有余量；4 字节头会直接吃掉可用 MTU。诊断所需的丢包信息由链路计数与 QUIC 统计提供，不靠逐包序号。

### 5.2 发送路径

```text
TUN read → 解析目的 IPv4 → 查 peer 表
  ├─ 命中且链路 Connected → PacketLink::try_send
  ├─ 命中但队列满 → 丢最旧包，计数 drop_queue_full
  ├─ 命中但包长 > link.max_packet_size() → 丢包，计数 drop_too_large，按需回 ICMP
  └─ 未命中 → 丢包，计数 drop_unknown_destination
```

- TUN 读循环单任务、非阻塞发送；网络队列满**不得**阻塞 TUN 读。
- 每 peer 发送队列容量 **256 包**；满时丢最旧（游戏流优先新鲜度），计入统计。
- 单包超过链路可发送长度时：不回退到分片；若内层包带 DF 且来自本地，回 ICMPv4 Type 3 Code 4（fragmentation needed），否则丢弃计数。
- 按目的虚拟 IP 查 peer；v0.1 不做内核路由旁路，虚拟子网路由由系统路由表完成。

### 5.3 接收路径

```text
PacketLink::recv → 校验长度 → 写入 TUN
  ├─ 链路关闭/重建 → 丢弃缓冲，状态迁移
  └─ 包长异常（<20 或 >有效 MTU）→ 丢弃计数
```

- 接收循环每 peer 一个任务；单消费者。
- 写入 TUN 失败（如 fd 关闭）视为致命错误，进入关闭流程。
- 不校验源 IP 与 peer 虚拟 IP 的对应关系之外的内容；源地址由内层协议使用，伪造风险由“已认证 peer”边界承担（见 §10.4）。

### 5.4 MTU

- 默认 TUN MTU **1160**，可配置范围 **576–1160**（v0.1 仅 IPv4）。
- 启动时设置配置值；链路建立后计算 `有效 MTU = min(配置 MTU, 当前 max_datagram_size())`。
- 有效 MTU < 576 时拒绝启动该 peer 并报 `MtuTooSmall`，不静默降级。
- 不做应用层分片；不依赖外层 IP 分片（QUIC 的 UDP 包禁止 IP 分片）。
- TCP 的 MSS 由 TUN MTU 推导，天然被限制在有效 MTU 内；v0.1 不额外下发 nftables MSS clamp。若实测发现 PMTU 波动导致黑洞，再在 M3 补运行时 MTU 调整（记录为未验证项）。
- TUN MTU 变更只允许在启动阶段；运行中不动态改 MTU（避免已建立连接的状态混乱）。

### 5.5 拥塞、缓冲与丢包

- 拥塞控制使用 quinn 默认 Cubic；不启用实验性 BBR。
- DATAGRAM 发送缓冲 64 KiB、接收缓冲 256 KiB，通过 `TransportTuning` 在 `connect_transport_with_tuning` 时注入；其余 tuning 字段保持 SDK 默认。注入失败按 `TransportTuning` 错误处理，不静默回退。
- 不使用 `send_datagram_wait`；实时流量只允许非阻塞发送，队列满即丢。
- 不做 FEC/冗余；丢包统计用于诊断，不用于恢复。
- `max_datagram_size() == None` 时视为链路不可用，报 `DatagramUnsupported`，不尝试 Stream 回退。

## 6. net-core API 与领域模型

### 6.1 类型

```rust
pub struct NetworkConfig {
    pub name: String,              // 仅用于日志/展示
    pub virtual_ip: VirtualIp,
    pub prefix_len: u8,            // v0.1 固定 24，校验拒绝其他值
    pub mtu: u16,                  // 576..=1160，默认 1160
    pub tun_name: String,          // 默认 p2pnet0，1..=15 字符
    pub peers: Vec<PeerConfig>,    // 0..=8
}

pub struct PeerConfig {
    pub virtual_ip: VirtualIp,
    pub label: Option<String>,     // 仅展示
}

pub struct VirtualIp(Ipv4Addr);    // 必须是子网内单播地址

pub enum SessionState {
    Idle,
    Pairing,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
    Closed,
}
```

- v0.1 的 `PeerId` 就是 `VirtualIp`；虚拟 IP 在配置内唯一，作为 peer 主键。
- `PeerConfig` 不含公网地址/候选；那些由每次配对的 SDK 会话临时产生，不落盘。

### 6.2 Command / Event

```rust
pub enum Command {
    Start,
    Stop,
    Pair { peer: VirtualIp, action: PairAction },
    CancelPairing { peer: VirtualIp },
    Disconnect { peer: VirtualIp },
    DisconnectAll,
    QueryStatus,
}

pub enum PairAction {
    CreateInvite,                  // 生成本端 INVITE
    JoinInvite { invite: String }, // 粘贴对端 INVITE
    SubmitReply { reply: String }, // 创建端粘贴对端 REPLY
    Confirm { accept: bool },      // 比较码确认
}

pub enum Event {
    EngineState(EngineState),               // Starting/Running/Stopping/Stopped
    PeerState { peer: VirtualIp, state: SessionState },
    PairingPrompt(PairingPrompt),           // 需要用户带外传递的文本/比较码
    LinkStats { peer: VirtualIp, stats: LinkStats },
    Error(NetError),
    Log(LogRecord),
}
```

- core 以单个 actor 任务串行处理 Command，向外广播 Event；UI 不做业务判断。
- 同一 peer 同一时间只允许一个配对流程；新 `Pair` 覆盖旧的 `Pairing` 会话前必须先取消。
- `Event` 必须可序列化（CLI `--json` 与未来 GUI 复用），不含 SDK 类型。

### 6.3 PacketLink 抽象

```rust
#[async_trait::async_trait]
pub trait PacketLink: Send + Sync {
    /// 当前可发送的最大 IP 包字节数；随路径 MTU 变化，发送前读取。
    fn max_packet_size(&self) -> usize;

    /// 非阻塞发送。Full/TooLarge/Closed 由调用方计数并决定丢弃策略。
    fn try_send(&self, packet: bytes::Bytes) -> Result<(), SendError>;

    /// 接收一个完整 IP 包；链路关闭返回 Err。
    async fn recv(&mut self) -> Result<bytes::Bytes, LinkError>;

    /// 状态与 generation；generation 变化表示底层连接已重建。
    fn subscribe_state(&self) -> watch::Receiver<LinkState>;
    fn stats(&self) -> LinkStats;

    async fn shutdown(&self);
}

pub enum SendError { Full, TooLarge, Closed, Unsupported }
```

- 只有 6 个方法；不预设计“多路径调度器”接口。
- `QuicDatagramLink` 是唯一生产实现，内部持有 `ManagedAuthenticatedLink`（保活）与 `quinn::Connection`。
- 测试用 `LoopbackLink`/`MockLink` 实现同一 trait，不引入 SDK。
- `generation` 变化时，core 重置该 peer 的统计窗口并重新计算有效 MTU；发送队列按 §9.4 的 50 ms 重连缓冲处理——超过 50 ms 的包丢弃并计数，未超时的包在重连成功后继续发送（不无条件清空）。

#### 6.3.1 TUN 接缝（PacketSource / PacketSink）

为让 TUN 读写泵在 CI 中可测且不绑定 Linux，`net-core` 在 TUN 与引擎之间定义两个窄接口（内部 API，不属于稳定外部契约）：

```rust
#[async_trait::async_trait]
pub trait PacketSource: Send {
    async fn read_packet(&mut self) -> std::io::Result<bytes::Bytes>;
}

#[async_trait::async_trait]
pub trait PacketSink: Send + Sync {
    async fn write_packet(&self, packet: &[u8]) -> std::io::Result<()>;
}
```

- 生产实现 `TunDevice` 同时实现两者；`read_packet` 由单一 ingress 任务持有 `&mut`，`write_packet` 可被多个 egress 任务共享（`Arc<dyn PacketSink>`）。
- 测试实现 `MockIo` 直接注入/收集 IP 包，覆盖队列、路由与断链。
- 该接缝不替代 `PacketLink`：`PacketSource/Sink` 面向 TUN，`PacketLink` 面向 peer。

### 6.4 会话状态机

```text
Idle ──Pair──▶ Pairing ──成功──▶ Connecting ──认证完成──▶ Connected
  ▲               │                    │                      │
  │               └──失败──▶ Failed     └──失败──▶ Failed      │
  │                                                           │
  └──Disconnect/Cancel──────────────────────────────────────◀─┘
                                        Connected ──链路断──▶ Reconnecting
                                        Reconnecting ──重连成功──▶ Connected
                                        Reconnecting ──认证失败/会话关闭──▶ Failed
```

- `Failed` 是终态（对该 peer），只能由用户重新 `Pair` 或 `Disconnect` 清除。SDK managed link 自身无限退避重连，因此 `Reconnecting` 不会因“重试次数”自动变成 `Failed`；只有 SDK 报告 `AuthenticationFailed`/`Stopped` 或用户关闭会话时进入 `Failed`。
- 进入 `Connected` 的前提：SDK 链路已认证，且 `max_datagram_size()` 为 `Some`。
- `Reconnecting` 由 SDK managed link 驱动；core 只观察状态，不自己重拨。
- 状态迁移全部产生 `PeerState` 事件；UI 不推断状态。

### 6.5 错误模型

```rust
pub enum NetError {
    Config(ConfigError),        // 子网/地址/重复/MTU/peer 数
    Tun(TunError),              // Permission/DeviceBusy/Io
    Route(RouteError),          // 添加/删除失败
    Pairing(PairingError),      // Rejected/Timeout/CodeMismatch/InvalidText/Conflict/PeerMismatch
    Transport(TransportError),  // NoDirectPath/DatagramUnsupported/LinkClosed
    Packet(PacketError),        // TooLarge/UnknownDestination
    Internal(String),
}
```

- SDK 0.2.0 提供明确的 `DirectPeerError::NoDirectPath`：仅当 ICE 从未提名候选对且没有已认证 QUIC 时返回。`net-core` 必须直接映射该变体；其余 `DirectPeerError` 按类别映射（`ManualSignal` → `Pairing`，socket/QUIC 故障 → `Transport`），不得把所有连接失败都报成 `NoDirectPath`。
- 错误必须携带可展示原因与稳定类别；UI 展示“类别 + 原因”，不展示公网地址（除非 `--verbose`）。

## 7. Linux TUN 与路由生命周期

### 7.1 创建方式

- 使用 `tun` crate（底层 `open("/dev/net/tun") + ioctl(TUNSETIFF)`），标志 `IFF_TUN | IFF_NO_PI`。
- 不创建持久接口（不设 `TUNSETPERSIST`）；关闭 fd 即由内核删除接口与路由。
- 接口名默认 `p2pnet0`，可 `--tun-name` 覆盖；长度 ≤15 字符；同名已存在时报 `DeviceBusy`，不接管他人接口。

### 7.2 权限

- 需要 root 或 `CAP_NET_ADMIN`；程序以调用者已有的权限运行。
- 不提供服务管理器 unit；不使用 setuid root，不自行提权。
- 缺少权限时启动即失败，错误信息给出所需 capability。

### 7.3 地址、路由、MTU

```text
ip addr add <self>/24 dev p2pnet0          （点对点场景可用 peer 形式）
ip link set p2pnet0 up mtu 1160
ip route add 10.77.0.0/24 dev p2pnet0
```

- 只加虚拟子网路由；不删/不改默认路由，不改 DNS，不启用 `ip_forward`。
- 地址配置优先用 `tun` crate/ioctl + netlink；失败时回退调用 `ip` 命令并在日志标注。具体实现方式在 M1 验证后固定。
- `rp_filter`：若接口 strict 模式导致虚拟 IP 回包被丢，设置该接口 `rp_filter=0` 并在退出时恢复原值；改动必须记录。

### 7.4 清理

- RAII guard 负责：删除自定义路由、恢复修改过的 sysctl、删除控制 socket、关闭 TUN fd。
- 处理 `SIGINT`/`SIGTERM`，走同一清理路径；`SIGKILL` 无法清理时依赖“关闭 fd 内核删除接口”的语义。
- 启动时若发现同名接口，报错并提示 `ip link del`，不自动删除（可能是其他程序）。

### 7.5 运行生命周期

- v0.1 不提供服务管理器 unit；通过交互式 `p2p-net` 或前台 `p2p-net run` 按需运行。
- TUN 设备、路由与控制 socket 仅在进程运行期间存在；`q`/`SIGINT`/`SIGTERM` 退出时走同一 RAII 清理路径。
- 不设 `TUNSETPERSIST`；即使异常终止，关闭 fd 后内核也会删除接口与路由。
- `run` 的日志走 stdout/stderr；交互模式把本次拉起的子进程 stdout/stderr 追加到 `<runtime>/p2p-net/interactive.log`（0600），供启动失败时查看日志尾部。配对文本与密钥从不写入日志。

## 8. 虚拟 IP 与配置

### 8.1 子网与地址

- 默认 `10.77.0.0/24`；v0.1 只支持 /24（校验拒绝其他前缀）。
- 每节点静态指定自己的虚拟 IP；`.0`/`.255` 拒绝。
- 手写配置时地址完全由用户指定；交互初始化（§11）在首次运行时自动生成：
  创建方使用 `10.77.0.1`、peer `10.77.0.2`；加入方从 INVITE 读取对方虚拟 IP，
  在同一 /24 内把末位 `+1`（`.254` 时改为 `-1`）得到本机地址，因此默认加入方
  为 `10.77.0.2`。推导永不产生 `.0` 或 `.255`。
- v0.1 不做 DHCP、运行时地址分配或主动冲突探测；启动时只做本地配置校验。两端
  配置相同虚拟 IP 时，配对阶段检测并拒绝（比较码确认前报 `PairingError::Conflict`）。

### 8.2 配置文件

手写配置与交互模式共用同一 TOML 结构。`run`/`config check` 用 `--config` 指定路径（默认 XDG 路径）；交互模式按以下优先级选择路径并在缺失时自动生成：

1. `P2P_NET_CONFIG` 环境变量。
2. `euid == 0` 时：`/etc/p2p-net/config.toml`。
3. 其余用户：`$XDG_CONFIG_HOME/p2p-net/config.toml`（未设置时为 `~/.config/p2p-net/config.toml`）。

交互模式生成的文件权限为 0600，新建父目录为 0700；保存后会重新解析并校验，失败时打印具体字段且不启动引擎。生成后的文件仍是普通 TOML 配置，可继续手工编辑。TOML：

```toml
[network]
name = "home"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[[peers]]
ip = "10.77.0.2"
label = "desktop"

[log]
level = "info"        # error|warn|info|debug
```

- CLI 参数可覆盖 `--config`、`--tun-name`、`--mtu`、`--virtual-ip`；其余以文件为准。
- 不接受 JSON/YAML；v0.1 只有 TOML。
- 高级用户可完全手写上述配置并用 `run --config` 启动；交互模式只负责首次生成，不锁定或隐藏该文件。

### 8.3 校验规则

启动前必须全部通过，否则退出码 2：

1. 自身虚拟 IP 在子网内且非网络/广播地址。
2. peer 虚拟 IP 全部唯一、非自身、在子网内。
3. peer 数 ≤8。
4. `mtu` 在 576–1160。
5. 接口名 1–15 字符，不含 `/`、空白。
6. 未知字段报错（`deny_unknown_fields`），避免拼写错误被静默忽略。

### 8.4 与 TUN/路由的对应

- 自身虚拟 IP → TUN 地址；`prefix_len` → 子网路由；`mtu` → TUN MTU。
- peer 虚拟 IP 只用于包路由查表，不产生单独路由条目（由子网路由覆盖）。

## 9. 配对与会话生命周期

### 9.1 手工配对流程

沿用 SDK 的手工配对原语（`begin_creator`/`begin_joiner`、`connect_transport`、`ManualConfirmation`），CLI 只负责传递文本与展示比较码：

1. A 执行 `pair 10.77.0.2 --create`，得到 INVITE 文本（base64/二维码可选）。
2. B 执行 `pair 10.77.0.1 --join <INVITE>`，得到 REPLY 文本。
3. A 执行 `pair 10.77.0.2 --reply <REPLY>`。
4. 双方显示 6 位比较码；用户核对一致后 `--confirm`。
5. 双方进入 `Connecting → Connected`；失败则 `Failed` 并给出类别。

- 配对文本含候选与临时凭据，只通过用户选择的带外渠道传递；不写入日志、不落盘。
- p2p-net 在 SDK 文本外再包一层 `p2pnet1:<base64(JSON)>` 信封，JSON 只含 `sdk`（原始 INVITE/REPLY 文本）与本端 `virtual_ip`。用途：配对前发现双方配置了相同虚拟 IP（报 `PairingError::Conflict`），并核对对端虚拟 IP 与 `pair <PEER_IP>` 一致。信封不改变 SDK 文本，也不引入版本协商以外的能力。
- 任一步超时（默认 120 s）自动取消并回到 `Idle`。
- 配对是两两的；N 节点需要 N(N-1)/2 次配对，CLI 不提供批量捷径。

### 9.2 known peers 与持久化

- v0.1 不持久化身份、候选或信任；进程重启后全部重新配对。
- `peers` 只显示当前进程内的会话与配置中的静态 peer 列表，不表示“已信任”。
- v0.2 可引入 known-peer（身份指纹 + 最后可用候选），但不得引入信令服务器；是否做由 v0.2 重新决策。

### 9.3 多 peer 管理

- 每个 peer 独立 actor/任务、独立队列、独立状态；任何 peer 的失败不改其他 peer 的状态。
- 并发配对允许，但同一 peer 串行；配对期间该 peer 的 `Connecting` 不阻塞其他 peer。
- 配置中的 peer 默认不自动连接；必须显式 `pair`。
- `disconnect --all` 关闭全部会话但保留 TUN（`run` 仍运行），用户可再次配对。

### 9.4 重连

- 依赖 SDK managed link：链路断开 → `Reconnecting`；SDK 重连成功 → 新 generation → `Connected`。
- core 不主动重拨、不重建 TUN；重连期间缓冲最多 50 ms，之后丢包并计数。
- 重连使用 SDK 当前行为（bootstrap 的旧远端地址）；NAT 映射变化导致失败属于已知风险，v0.1 不自行修复。
- SDK 的 managed link 无限退避重连，`net-core` 不自行重拨、不设次数上限。只有 SDK 报告认证失败/停止（`ManagedLinkPhase::AuthenticationFailed`/`Stopped`）时进入 `Failed`（`Transport(LinkClosed)` 或 `NoDirectPath`）；用户可随时 `disconnect` 终止重连。

### 9.5 断开语义

- `Disconnect`：关闭该 peer 的 link、清空队列、状态 `Closed`；配置与 TUN 不变。
- 进程退出：所有 peer 进入 `Closed` 后关闭 TUN。
- 用户取消配对：释放临时资源，状态 `Idle`。

## 10. 失败、诊断与安全

### 10.1 失败分类与退出码

| 类别 | 例子 | CLI 退出码 |
| --- | --- | --- |
| 成功 | 正常退出/命令成功 | 0 |
| 配置错误 | 子网非法、重复 IP、MTU 越界 | 2 |
| TUN/权限/路由 | 缺 `CAP_NET_ADMIN`、接口占用、路由添加失败 | 3 |
| 无直连路径 | ICE 无候选、打洞失败 | 4 |
| 配对/认证失败 | 比较码不一致、超时、拒绝 | 5 |
| 会话/链路失败 | 重连耗尽、DATAGRAM 不支持 | 6 |
| 内部错误 | panic 捕获、IO 异常 | 7 |

- `run` 模式下单 peer 失败不改变进程退出码；致命错误（TUN 关闭）才退出。
- 子命令（`pair`/`status`）失败按上表返回。

### 10.2 日志与审计

- 结构化日志（`tracing`），字段：`peer`、`session_generation`、`event`、`category`、`duration_ms`。
- 默认脱敏：不打印公网 IP/端口、不打印配对文本；`--verbose` 才显示，且仍不打印密钥。
- 审计事件：配对开始/成功/失败、连接建立/断开、路由变更、致命错误。
- 不记录 IP 包内容。

### 10.3 诊断

- `status` 展示：引擎状态、每 peer 状态、generation、RTT、发送/接收包与字节数、丢弃分类计数、有效 MTU。
- 复用 SDK 的 `TransportDiagnostic`/`ManagedLinkStatus`；p2p-net 只补 TUN、路由、队列、丢包统计。
- `doctor` 检查：`/dev/net/tun` 是否存在、`CAP_NET_ADMIN`、同名接口、配置校验、SDK DATAGRAM 支持（连接后）。
- `status --json` 输出稳定字段，供脚本/未来 GUI 使用。

### 10.4 安全姿态

- 配对即信任（本会话）；比较码不一致必须中止，不得“仍然继续”。
- 数据只走 SDK 认证的直连 QUIC；任何中继/代理路径都视为错误并报 `NoDirectPath`。
- 无监听的公网控制端口；控制面仅本机 Unix socket（0600，同用户）。socket 所在目录按 §11 的回退顺序解析（`$XDG_RUNTIME_DIR` → root 的 `/run` → 已存在且属于当前用户的 `/run/user/<uid>` → `$TMPDIR`（或 `/tmp`）下的 `p2p-net-<uid>`），并校验目录属于当前 euid。
- 不实现自定义加密；不导出 SDK 会话密钥；不公开 `Endpoint`。
- 内层源地址欺骗由“已认证 peer”边界承担：一个 peer 可以伪造其虚拟子网内的源 IP，这是 L3 隧道的固有信任模型，v0.1 明确接受并在文档声明。

### 10.5 崩溃与清理

- 所有资源用 guard 管理；panic 时 best-effort 清理。
- 清理失败要记录并给出人工命令；不得静默留下路由或 sysctl 修改。
- 崩溃后重启不自动接管同名接口。

## 11. CLI（v0.1）

二进制名 `p2p-net`，子命令：

```text
p2p-net run [--config PATH] [--tun-name NAME] [--mtu N] [--dry-run]
p2p-net pair <PEER_IP> --create
p2p-net pair <PEER_IP> --join <INVITE>
p2p-net pair <PEER_IP> --reply <REPLY>
p2p-net pair <PEER_IP> --confirm | --reject
p2p-net peers
p2p-net status [--json]
p2p-net disconnect <PEER_IP> | --all
p2p-net config check [--config PATH]
p2p-net doctor
```

- `run` 前台运行，创建 TUN 与本地控制 socket；`--dry-run` 只做配置/权限检查，不建 TUN。控制 socket 目录解析顺序：非空 `$XDG_RUNTIME_DIR` → `euid == 0` 时的 `/run` → 已存在且属于当前用户的 `/run/user/<uid>` → `$TMPDIR`（未设置时为 `/tmp`）下的 `p2p-net-<uid>`。已存在的候选目录必须属于当前 euid（缺失目录由程序创建）；socket 为 0600，目录为 0700。`run`、`pair`、`status`、`disconnect`、`doctor` 共用同一解析。
- 其余子命令通过本地 Unix socket 控制已运行的 `run`；socket 不存在时报“先运行 p2p-net run”（退出码 3）。
- `pair` 的交互文本只打印一次；支持从 stdin 读取，避免进入 shell 历史。
- `status` 默认人类可读，`--json` 输出事件/状态快照。
- 本地 socket 不是网络服务：不监听 TCP、不跨用户、不转发业务数据。
- 无子命令运行 `p2p-net` 进入交互模式（面向日常使用）；上面的子命令仍供脚本使用，行为不变：
  - 控制 socket 已可达：附着到已运行的 `run`，不重复启动引擎。
  - 控制 socket 不可达且 `euid == 0`：以 `p2p-net run --config <path>` 启动引擎，子进程 stdout/stderr 追加到运行时目录下的 `p2p-net/interactive.log`（0600），等待控制 socket 就绪；子进程提前退出或等待超时时打印日志尾部并返回失败。
  - 控制 socket 不可达且非 root：提示用 `sudo p2p-net` 运行，退出码 3。
- 交互菜单（中文）：状态 / peers / 创建邀请 / 加入邀请 / 断开一个 peer / 全部断开 / doctor / 帮助 / 退出。创建邀请依次显示 INVITE、请求粘贴对方 REPLY、显示 6 位比较码并确认；加入邀请依次粘贴 INVITE、显示 REPLY 与比较码并确认。配对复用控制 socket 上的同一 `Command::Pair` 流程，不复制 SDK 调用，也不跳过比较码确认。
- 交互模式配置路径优先级：`P2P_NET_CONFIG` >（root）`/etc/p2p-net/config.toml` > `$XDG_CONFIG_HOME/p2p-net/config.toml`（未设置时为 `$HOME/.config/p2p-net/config.toml`）。配置缺失时由交互流程按 §8.1 引导生成：创建方写 `10.77.0.1` 与 peer `10.77.0.2`；加入方粘贴 INVITE 后自动推导同一 /24 内的本机地址，INVITE 只在本次运行的内存中保留（不落盘，§9.1），引擎启动后自动执行 `JoinInvite`，无需再次粘贴。若自动加入失败，本次会话继续运行，可再用「加入邀请」重新粘贴。生成文件为 0600、新建目录为 0700，保存后重新校验。手写配置与 `run --config` 仍受支持。
- 退出时仅当引擎由本次交互进程拉起才询问是否停止（发送 `SIGTERM`）；附着的引擎保持运行。`Ctrl+C` 对本次拉起的引擎发送 `SIGTERM` 后再退出，避免留下本进程启动的引擎或 TUN。

## 12. 测试矩阵

### 12.1 自动化（CI，Linux x86_64）

| 层 | 内容 |
| --- | --- |
| 单元 | 配置校验、虚拟 IP 解析、状态机迁移、队列丢弃策略、MTU 计算、错误映射 |
| 组件 | `MockLink` 双向回环：TUN 读写泵、peer 路由、断链/重连 generation 重置 |
| 内核 TUN | 无特权 user+network namespace（测试自动 `unshare -Urn` 重入，需 `unshare`/`ip`）：地址、MTU、子网路由、读写 IP 包、退出无残留 |
| 集成（命名空间） | 两个 netns（PID 方式，不依赖 `ip netns`）+ veth + 两个 TUN：真实 SDK 配对后 ping、TCP、UDP、超大包丢弃、路由清理 |
| 静态 | `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings` |
| 契约 | 断言 SDK `ManagedAuthenticatedLink::max_datagram_size()` 为 `Some`（SDK 升级后防静默失效） |

- 无特权 netns 由测试自身创建：外层 `unshare -Urn --map-root-user` 重入测试二进制；两 netns 用子进程 `unshare -n` + `ip link set … netns <pid>` 建立（已验证内核 5.4 可行），不依赖 `ip netns add`（需要初始 userns 的 mount 权限）。
- 若 `unshare`/`ip` 缺失或内核禁止 user namespace，测试必须显式 skip 并打印原因，不得伪装通过。
- `CAP_NET_ADMIN` 只用于测试内的临时 namespace；生产运行仍按 §7.2 要求。
- 真实网络测试无法在 CI 完成，只能手工记录。

### 12.2 手工验收（v0.1 Gate）

两台独立 Linux x86_64：

1. LAN 直连配对 → 双向 ping → TCP（iperf3）→ UDP。
2. 至少一种 NAT（家庭路由）下配对成功。
3. 防火墙阻断时 `NoDirectPath`，无中继回退。
4. 拔网/切网后进入 `Reconnecting`，恢复后 `Connected`；失败时明确 `Failed`。
5. 发送大于有效 MTU 的包：被丢弃/ICMP 处理，不崩溃、不黑洞。
6. 默认路由与 DNS 未变；退出后 `ip link`/`ip route` 无残留。
7. 同时 3 台 full mesh 互通（可选，但 v0.1 Gate 建议覆盖一次）。

记录：日期、内核、网络类型、命令、脱敏日志、结果；写入 `docs/STATUS.md`。

## 13. 里程碑

### M0：workspace 与骨架

- workspace、`net-core`/`net-cli`、CI（fmt/clippy/test）、配置解析、错误类型、本文档。
- 无 TUN、无 SDK 连接。

### M1：TUN + MockLink

- Linux TUN 创建/地址/路由/清理；`PacketSource/PacketSink` + `PacketLink` + `MockLink`；组件回环收发 IP 包。
- 验收（自动）：无特权 userns/netns 内核测试证明地址/MTU/路由/读写/清理；组件测试证明队列入队、按目的 peer 路由、断链 generation 重置。真实 `ping` 依赖两 netns，归入 M2 集成测试。
- `--dry-run` 随 `run` 子命令在 M2 提供。

### M2：真实 SDK 两机直连

- `QuicDatagramLink`（managed link 保活、DATAGRAM 收发、generation）；配对流程；CLI `run/pair/status`。
- 验收（自动）：两个 netns + veth 中跑通真实 SDK 配对与双向 DATAGRAM；`run --dry-run` 可用。
- 验收（手工）：两台真实机器 LAN 配对、ping/TCP/UDP 通。

### M3：失败、MTU、清理

- `NoDirectPath`、重连语义、超大包/ICMP、路由冲突、权限错误、崩溃清理；NAT 场景实测。
- 验收：§12.2 的 1–7 项全部有证据。

### M4：CLI 完整

- `peers/disconnect/doctor/status --json/config check`、日志脱敏、发布产物。
- 验收：v0.1 Gate 全部通过。

## 14. 版本路线（非 v0.1 交付物）

- **v0.2：Android 自有 App**。Kotlin + Jetpack Compose；`VpnService.establish()` 提供 TUN fd，`protect()` 防环；Rust core 编为 JNI `cdylib`（Android 10+ 不能 `execve` App home 文件）；前台服务 + 通知；配对用粘贴码（二维码可选）；NDK r28、`aarch64-linux-android`、16 KiB 页对齐。无 root、无 Termux TUN、不依赖第三方 App。
- **v0.3：桌面 TUI + GUI**，共享 `net-core` 的 Command/Event；Windows/macOS 平台适配在 GUI 之后。
- 持久身份、IPv6、9 台以上规模：各自另行决策，不属于本规格。

## 15. SDK 依赖与跨仓改动

v0.1 依赖的 SDK 改动已在本地分支实现（ADR-0004，`p2p-sdk/docs/decisions/0004-transport-tuning-shared-path-datagram.md`，实现票 `p2p-sdk/issues/001`–`005` 全部关闭）：

| 优先级 | 改动 | 状态 | 用途 |
| --- | --- | --- | --- |
| P0 | `TransportTuning` 注入 | 已实现（loopback 验证） | 控制排队延迟与内存 |
| P0 | `LinkOptions { prefer_shared_path: true }` + `manage_link_with_options` | 已实现（loopback 验证） | 避免每条数据 link 新建 NAT 映射、对称 NAT 下少等 6 秒 |
| P1 | `ManagedAuthenticatedLink::max_datagram_size()` facade | 已实现 | 稳定 API、不直接依赖 `quinn::Connection` |
| P1 | `DirectPeerError::NoDirectPath` | 已实现 | 满足“无直连必须明确失败” |
| P1 | `ManagedLinkStatus.local_udp/remote_udp` | 已实现 | 诊断与 NAT 复用验证 |

- 上述 API 位于 `p2p-sdk` 0.2.0 的 `e2f5cfb`（已合入 SDK `main`）；p2p-net 通过 GitHub URL + 固定 `rev` 获取。真实 NAT 未验证（见 SDK STATUS）。
- 升级流程：单独变更改 `Cargo.toml` 依赖来源 + `Cargo.lock`，跑全量测试与双机回归，记录在 `docs/STATUS.md`。

## 16. 风险与未验证项

| 项 | 现状 | 验证点 |
| --- | --- | --- |
| TUN MTU 1160 与 1200 路径下 DATAGRAM 上限（约 1162）余量极小 | 【未验证】 | M2 实测 `max_datagram_size()` 分布；必要时降低默认 MTU |
| SDK `UdpOwner` 单收包循环、128 包队列、无 GSO/GRO/ECN | 【已验证】源码事实 | M3 吞吐/CPU/pps 基准；大流量 TCP 可能受限 |
| additional link 的 NAT 可达性 | 【未验证】SDK 文档承认 | 家庭 NAT/CGNAT/对称 NAT 各测；依赖 P0 shared-path |
| 重连使用 bootstrap 旧远端地址 | 【已验证】源码事实 | 切网/重绑定实测；失败时明确报错 |
| `NoDirectPath` 的触发条件（ICE 未提名且无认证 QUIC）是否符合真实 NAT 失败形态 | 【未验证】API 已明确，真实网络未实测 | M3 NAT 实测；文案只承诺“无直连路径” |
| 无应用层分片导致 PMTU 缩小时丢包 | 设计取舍 | M3 超大包/ICMP 测试；必要时 v0.2 引入分片 |
| 多节点 full mesh 的配对成本与并发稳定性 | 【未验证】 | 3–5 节点实测；8 节点仅做配置上限，不承诺体验 |
| 真机 TUN 创建与 rp_filter 行为 | 【未验证】宿主无 root，仅有无特权 userns | M1 用无特权 netns 覆盖；真实宿主（capability）仍待手工验收 |
| Android VpnService/JNI 性能与后台存活 | 【未实现】 | v0.2 原型验证；本规格不承诺 |

## 17. 交付约定

- 分支：`feat/<scope>`；PR 用中文描述变更、测试、阻塞与下一项。
- 每个里程碑结束更新 `docs/STATUS.md`，附命令与脱敏证据；未实测项明确写“未验证”。
- 实现票在 map 关闭后落在 `p2p-net/issues/`，按 M0–M4 组织；本规格是验收依据。
- 不修改旧 Go `p2p-friend`；不复制 `p2p-tunnel` 的业务代码；SDK 改动只走 `p2p-sdk`。
