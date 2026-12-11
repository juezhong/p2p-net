# p2p-net 开发规格

> 状态：**v0.1 Linux CLI 与 v0.2 Windows GUI 均已实现并发布；`v0.2.0` 于 2026-12-07 发布（§18）。v0.3 Android 规格已定、尚未实现（§19）。** 本文是实现唯一依据；`docs/ARCHITECTURE.md` 只保留高层结构与不变量，冲突时以本文为准。
>
> 基线：2026-12-03。§1–§17 是 v0.1（Linux x86_64 CLI）规格；§18 是 v0.2（Windows 10/11 x86_64 GUI）的新版本章节；§19 是 v0.3（Android 17 arm64-v8a App）的规格章节，均不改变 v0.1 行为。v0.1 正文中标为【未验证】的能力在实测并写入 `docs/STATUS.md` 前不得宣称可用。
>
> 证据标注：`【已验证】` 表示有源码/官方文档/实测支撑；`【未验证】` 表示设计推断，必须在对应里程碑实测，未实测前不得对用户宣称可用。v0.2 Windows 已按 §18.11 完成真机验收（维护者 2026-12-07 确认 Windows 10/11 均可用），证据记录见 `docs/STATUS.md`。

## 1. 目标与成功标准

### 1.1 目标

交付一个 Linux x86_64 上的两节点（目标 2–5 台，硬上限 8 个 peer 的 full mesh）三层虚拟网络：

- 每台机器创建一个 L3 TUN 接口，分配私有虚拟 IPv4。
- 节点之间通过 `p2p-sdk` 的已认证 QUIC 直连，使用 **QUIC DATAGRAM** 承载原始 IPv4 包。
- 首次成员关系由用户手工建立；已连接的节点可以把新成员介绍给其他已连接节点，由介绍人在已认证控制连接上**单跳转发配对信令**，双方随后建立**直连**。介绍人不转发任何业务数据。
- 无中继、无 TURN/HTTP 代理、无中心数据节点、无信令/协调服务器、无公网自动发现。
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
- 公网自动发现与无人值守的“一键组网”；介绍配对只能由已认证的既有成员发起，首次成员关系仍需人工建立。
- NAT 变化后的自动重配对。
- 持久身份与 known-peer 信任持久化（v0.2 再定）。
- 超过 8 个 peer 的大规模 full mesh 及其体验承诺；`.2`–`.254` 的 253 个可加入地址用尽后不再分配。
- IPv6、Android、Windows/macOS、TUI/GUI（v0.1 非目标；v0.2 起 Windows 进入 §18，Android/TUI/macOS 仍见 §14）。
- 应用层分片/重组、FEC/冗余、自定义加密 UDP 后端、多路径调度。

## 2. 术语

| 术语 | 含义 |
| --- | --- |
| 虚拟网络 | 一组共享同一虚拟 IPv4 前缀、可互相直达的节点。v0.1 一个进程只服务一个虚拟网络。 |
| 虚拟 IP | 分配给某节点 TUN 接口的私有 IPv4 地址，如 `10.77.0.1`。同时作为 v0.1 的 peer 标识。 |
| Peer | 另一个已配对节点；由虚拟 IP 唯一标识。 |
| 显示名（display name / 本机名称） | 仅用于本机 `status`/`peers`/邀请候选展示及命令输入寻址的 peer 别名（如 OS hostname，或用户用 `peers rename` 写入的 `[[peers]] label`）；允许重名，**不是身份**，不参与信任、路由、地址分配或成员判定。改名只写本机配置，不广播、不改变对端视图、不进入凭证/INVITE/REPLY。 |
| 会话 | 本端与某个 peer 之间的一条 SDK 认证 QUIC 连接及其托管生命周期。 |
| 优雅离开（GoingAway） | 已认证控制流上的直接通告：发送方正常退出（`shutdown`）或用户显式断开（`disconnect`）该会话。接收方立即关闭该会话并停止重连，可直接重新 `invite`；不转发、不改变信任/地址簿/预留。崩溃或断网不是优雅离开，仍进入 `Reconnecting`；若 bootstrap QUIC 以非优雅原因结束且 60 秒内没有恢复，则进入终止态 `Failed`（§9.4）。 |
| 链路（Link） | `net-core` 对“可收发 IP 包的数据通道”的抽象；v0.1 唯一实现是 QUIC DATAGRAM。 |
| DATAGRAM | RFC 9221 的不可靠 QUIC 数据报；不重传、不保证顺序、受拥塞控制。 |
| 配对 | 交换 INVITE/REPLY、建立互信并拿到直连候选的流程；分为手工配对与介绍配对。 |
| 手工配对 | 通过用户选择的带外渠道交换 INVITE/REPLY 后直接连接的配对流程；不做人工比较码，也无应用层配对/连接超时。 |
| 介绍配对 | 已连接节点（介绍人）通过已认证控制流转发 INVITE/REPLY，使两个尚未直连的成员建立直连；不要求人工核对比较码，自动确认。 |
| 介绍人 | 已与双方分别建立认证连接的节点；只单跳转发配对信令，不转发任何数据。 |
| 信任介绍人 | 介绍配对的信任模型：接收方接受介绍人给出的成员关系；介绍人可以冒充或替换成员，这是明确接受的安全边界（§9.6）。 |
| 地址簿（roster） | 本机虚拟 IP 与全部已知 peer（含当前离线、曾经加入过）虚拟 IP 的集合；用于顺序地址分配、介绍与配置写回。 |
| 分配地址（assigned IP） | 配置阶段由 `reserve` 按地址簿为加入方预留的虚拟 IP，经短入网凭证写入加入方配置；连接阶段的 `invite` **不再分配或推荐**地址，只复用该预留。 |
| 入网凭证（join credential） | 配置阶段的短文本 `p2pjoin1:<base64url>`：版本、网络标识、邀请方/分配地址末段、roster 末段与 8 字节 nonce；不含 SDK INVITE、证书或候选地址。 |
| 入网回执（join receipt） | 加入方接受入网凭证后生成的短文本 `p2pack1:<base64url>`：回显凭证 nonce 并带自己的 8 字节 nonce；只表示已写好本地配置，不建立信任。 |
| 地址预留（reservation） | 配置阶段在“凭证已发出”和“加入方已连接为 peer”之间的半状态：`Offered`（半预留）→ `Acknowledged`（半确认）→ `Released`（显式释放，终态）。正式成员（Committed）由持久化 peer/roster 表示，不是第四种预留状态。 |
| 预留文件（`reservations.toml`） | 每个节点在配置目录维护的 0600 文件（父目录 0700、原子写）：本机 owner 预留与收到的远程预留，含 inviter/assigned/nonce/state/owner/epoch/updated_at；不含凭证、回执、SDK INVITE 或过期时间。损坏/不可读时阻止新分配，绝不当作“无预留”。 |
| 预留广播 | 已认证控制流上的 `AddressReservation` 消息：owner 先写盘再向已连接成员广播；成员先校验/落盘再让分配器跳过该地址。全量快照在 roster 同步时交换，缺失条目不会静默删除远程预留。 |
| 邀请方（inviter） | 配置阶段 `reserve` 按地址簿为新成员预留虚拟 IP、连接阶段 `invite` 复用该地址生成 INVITE 的节点。任一经认证连接并完成 roster 同步的节点都可以是邀请方；`.1` 只是最初的网络创建者。 |
| 加入方（joiner） | config 阶段粘贴短入网凭证写入本机地址/地址簿；连接阶段在菜单粘贴一次 INVITE，**始终使用本机已配置地址**（不从 INVITE 改号）的节点。 |
| 配置与连接分离 | `config init`/配置文件只描述本机地址与已知地址簿，不连接、不配对、不建立信任；只有配对成功才提交成员关系并广播。 |
| 配对即信任 | 本次会话内，配对成功后即信任对端；v0.1 不跨进程持久化身份与信任。 |
| 直连 | 双方通过 SDK 打洞得到的 UDP 路径直接通信；不含任何第三方转发。介绍信令也只走双方各自与介绍人的直连，不是中继。 |
| 有效 MTU | TUN 实际生效的 MTU，取配置值与当前链路可承载包长的较小者。 |

## 3. 产品模型

### 3.1 虚拟网络模型

- 纯 L3：只承诺“虚拟 IP 可达”，等价于一条点对点/多点的 IP 链路。
- 默认虚拟子网 `10.77.0.0/24`；`.0` 为网络地址、`.255` 为广播地址，均不可分配。`.1` 是最初的网络创建者（第一个邀请方），固定且永不复用；可加入地址为 `.2`–`.254`，共 253 个；地址簿含自身最多 254 个（`.1`–`.254`）。
- 每个节点用自己的虚拟 IP 和地址簿（本机 + 全部已知 peer，含离线成员）。`config init` 只登记本机地址，不分配或提交任何其他地址（§9.7）；加入方在 config 阶段从短入网凭证取得地址，连接阶段 `join` 始终使用该已配置地址；不做 DHCP。
- `.1` 不是常驻中心，也不转发数据；它离线后网络继续运行，其他已同步节点仍可邀请，`.1` 的地址保留在地址簿中。
- 首次成员关系由用户手工建立；此后已连接节点可通过介绍配对扩展 full mesh（§9.6）。介绍人只转发配对信令，业务数据始终由两端直连收发。
- 路由：只添加虚拟子网路由到 TUN，**不接管默认路由**，不修改 DNS。
- 广播/组播：TUN 是单播接口；广播依赖型 LAN 发现（mDNS/SSDP/游戏房间列表）不在承诺范围。
- 一个进程一个虚拟网络；多网络需要多进程/多 TUN，v0.1 不支持。

### 3.2 信任与授权

- 配对成功即在本会话内信任对端。手工配对信任双方通过可信、私密渠道带外交换的 INVITE/REPLY，本地比较码只用于 SDK 自动确认，不要求人工核对；介绍配对自动确认，其信任来自介绍人，安全边界见 §9.6。
- 所有 peer 流量必须走 SDK 已认证的 QUIC link（mTLS + 会话 HMAC）；`net-core` 不自行实现加密或身份。
- v0.1 不持久化身份或跨进程信任；地址簿（虚拟 IP）持久化在配置中。进程重启后会话必须重新建立，介绍配对会按配置地址重新发起。
- 无直连路径时的行为是**明确失败**，不是降级到中继。

### 3.3 关闭语义

- 用户主动 `disconnect`：只关闭该 peer 的会话，TUN 与其他 peer 不受影响。
- `run` 退出：停止接受新连接，关闭全部会话，关闭 TUN fd（内核删除接口与路由），删除控制 socket。
- 异常退出：依赖 RAII guard + `SIGINT`/`SIGTERM` 处理；仍有残留时，下次启动检测同名接口并报错，不静默接管。
- 底层链路断开不等于退出：TUN 保持，状态进入 `Reconnecting`，由 SDK managed link 在同一引擎会话内重连。若 bootstrap QUIC 已非优雅关闭且 60 秒内没有新的 `Connected` generation，则进入终止态 `Failed` 并停止重试；此时需手动重新配对（§9.4）。

### 3.4 明确不做

- 不做任何形式的**数据**转发/中继，包括“帮其他 peer 转发”的星型拓扑；对端只收发属于自己的流量。介绍人转发的只是配对信令，不属于数据面。
- 不做 L2 网桥、不做 TAP、不做以太网帧封装。
- 不做跨进程/跨重启的会话恢复；重启后按配置地址重新配对。
- 不做公网自动发现或无人值守的“一键组网”；新增成员必须由已认证的介绍人介绍，或由用户手工配对。

## 4. 架构与 workspace

### 4.1 目标布局

```text
p2p-net/
├── Cargo.toml                 # workspace，固定 p2p-sdk rev
├── Cargo.lock                 # 提交
├── crates/
│   ├── net-core/              # 业务核心：配置、TUN、link、会话、诊断、embedded facade
│   ├── net-cli/               # v0.1 Linux CLI；bin 名 p2p-net
│   └── net-engine/            # v0.2 Windows x64 提权引擎；bin 名 net-engine（目标门控）
├── gui/                       # v0.2 Tauri 2 Windows GUI（独立 workspace，不参与 Linux 默认门禁）
├── android/                   # v0.3：Gradle 工程 + JNI 绑定 crate
├── docs/
│   ├── SPEC.md                # 本文（唯一实现规格）
│   ├── ARCHITECTURE.md        # 高层结构与不变量
│   ├── STATUS.md              # 进度与实测证据
│   └── WORKFLOW.md            # 开发流程
├── issues/                    # map 关闭后落地的实现票
└── README.md / AGENTS.md
```

- v0.1 只编译 `net-core` + `net-cli`；v0.2 增补 `net-engine` 与 `gui/`，但 Windows-only 目标必须由 `cfg`/Cargo 目标门控或独立 workspace 隔离，使 Linux 的 `cargo fmt/clippy/test --workspace` 不要求 Windows SDK/MSVC。
- Android 不在 workspace 内强行编译；Rust core 以 `cdylib` 供 JNI 使用（v0.3）。
- TUI 仍后置；不在 v0.2/v0.3 建空 crate。

### 4.2 边界

- `net-core` 不依赖任何 UI crate，不读 stdin/stdout，不做参数解析。
- `net-cli` 只做参数解析、Command 发送、Event 渲染；不直接接触 `quinn`、`p2p-sdk` 类型。
- 所有 SDK 调用集中在 `net-core::link`（QUIC 实现）与 `net-core::pairing`；其他模块只看到 `PacketLink`/领域类型。
- `quinn::Connection`、`ManagedAuthenticatedLink` 不进入公共 API；由 `QuicDatagramLink` 内部持有并保活。

### 4.3 数据面拓扑

- full mesh：N 个节点两两建立独立会话，每对一条数据 link。
- 每个 peer 独立状态、独立队列、独立失败域；一个 peer 断开不影响其他 peer。
- 规模：目标 2–5 台，硬上限 8 个 peer（配置校验拒绝超过 8 个 peer）。
- 无中心节点；任何节点都不转发不属于自己的包。
- 介绍信令复用各节点已认证连接上的双向控制流，不建立新的数据通道；介绍人的业务数据转发计数必须为 0（§9.6）。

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
  ├─ 命中但重连缓冲已过期 → 丢包，计数 drop_reconnecting
  ├─ 未命中且地址在地址簿（已配置/已知）→ 丢包，计数 drop_peer_offline
  └─ 未命中且地址未知 → 丢包，计数 drop_unknown_address
```

- TUN 读循环单任务、非阻塞发送；网络队列满**不得**阻塞 TUN 读。
- 每 peer 发送队列容量 **256 包**；满时丢最旧（游戏流优先新鲜度），计入统计。
- 单包超过链路可发送长度时：不回退到分片；若内层包带 DF 且来自本地，回 ICMPv4 Type 3 Code 4（fragmentation needed），否则丢弃计数。
- 按目的虚拟 IP 查 peer；v0.1 不做内核路由旁路，虚拟子网路由由系统路由表完成。
- 票 046 计数口径：`drop_unknown_address`、`drop_peer_offline`、`drop_invalid` 是数据面全局计数，自引擎启动以来累计，不随单次会话结束清零。地址簿包括配置 peer、活跃预留、已验证 roster 与曾进入数据面的地址；发往“已知但当前没有活动会话”的地址计入 `drop_peer_offline`，不再混入未知地址。
- `sent_packets`/`sent_bytes` 在 `try_send` 成功时增加，只表示包已交给本地链路（进入 QUIC DATAGRAM 发送缓冲），**不代表对端已收到**。每 peer 统计窗口在 `generation` 变化时重置。
- `drop_reconnecting` 是超过 50 ms 重连缓冲后的本地丢弃（§9.4），不是网络丢包或链路质量指标。

### 5.3 接收路径

```text
PacketLink::recv → 校验长度 → 写入 TUN
  ├─ 链路关闭/重建 → 丢弃缓冲，状态迁移
  └─ 包长异常（<20 或 >有效 MTU）→ 丢弃计数
```

- 接收循环每 peer 一个任务；单消费者。
- 写入 TUN 失败（如 fd 关闭）视为致命错误，进入关闭流程。
- 不校验源 IP 与 peer 虚拟 IP 的对应关系之外的内容；源地址由内层协议使用，伪造风险由“已认证 peer”边界承担（见 §10.4）。
- 每 peer 的 `drop_invalid`（收到畸形包）与 `drop_too_large`（超过有效 MTU）属于当前链路统计窗口，`generation` 变化时重置；它们与入口全局的未知地址/对端离线计数分开（§5.2、§9.4）。

### 5.4 MTU

- 默认 TUN MTU **1160**，可配置范围 **576–1160**（v0.1 仅 IPv4）。
- 启动时设置配置值；链路建立后计算 `有效 MTU = min(配置 MTU, 当前 max_datagram_size())`。
- 有效 MTU < 576 时拒绝启动该 peer 并报 `MtuTooSmall`，不静默降级。
- 不做应用层分片；不依赖外层 IP 分片（QUIC 的 UDP 包禁止 IP 分片）。
- TCP 的 MSS 由 TUN MTU 推导，天然被限制在有效 MTU 内；v0.1 不额外下发 nftables MSS clamp。若实测发现 PMTU 波动导致黑洞，再在 M3 补运行时 MTU 调整（记录为未验证项）。
- TUN MTU 变更只允许在启动阶段；运行中不动态改 MTU（避免已建立连接的状态混乱）。

### 5.5 拥塞、缓冲与丢包

- 拥塞控制使用 quinn 默认 Cubic；不启用实验性 BBR。
- DATAGRAM 发送缓冲 64 KiB、接收缓冲 256 KiB，通过 `TransportTuning` 在 `connect_transport_with_tuning` 时注入；同时按 §9.4/票 049 设置 `keep_alive_interval = 10 s` 与 `max_idle_timeout = 30 s`，用于在约 30 秒内发现非优雅断链。其余 tuning 字段保持 SDK 默认。注入或 `validate()` 失败按 `TransportTuning` 错误处理，不静默回退。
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
    CreateNewInvite,               // 旧 CLI 兼容路径：actor 按两级候选解析（Acknowledged 预留优先，否则已配置 peer），不分配；允许覆盖进行中的 Pairing。交互 CLI 不使用（票 042）；JSON {"type":"create_new_invite"}
    CancelPairing { peer: VirtualIp },
    Disconnect { peer: VirtualIp },
    DisconnectAll,
    QueryStatus,
    QueryInviteCandidates,         // 只读候选查询（票 038）；JSON {"type":"query_invite_candidates"}
}

pub struct InviteCandidate {
    pub peer: VirtualIp,                       // 可复用地址
    pub kind: InviteCandidateKind,             // reservation | configured_peer
    pub reservation: Option<ReservationState>, // kind=reservation 时的状态
    pub session: SessionState,                 // 当前会话状态（已连接即 Connected）
    pub label: Option<String>,                 // 来自 PeerConfig.label；空则省略
}

pub enum PairAction {
    CreateInvite,                  // 生成本端 INVITE
    JoinInvite { invite: String }, // 粘贴对端 INVITE
    SubmitReply { reply: String }, // 创建端粘贴对端 REPLY
    Confirm { accept: bool },      // 本地比较码确认（交互路径自动 accept）
}

pub enum Event {
    EngineState(EngineState),               // Starting/Running/Stopping/Stopped
    PeerState { peer: VirtualIp, state: SessionState },
    PairingPrompt(PairingPrompt),           // 需要用户带外传递的文本；比较码仅供参考，不阻塞
    IntroductionStarted { peer: VirtualIp, introducer: VirtualIp, session_id: String },
    IntroductionSucceeded { peer: VirtualIp, introducer: VirtualIp, session_id: String },
    IntroductionFailed { peer: VirtualIp, introducer: VirtualIp, session_id: String, error: NetError },
    PeerLeft { peer: VirtualIp, reason: GoingAwayReason }, // 对端优雅离开，本端已自动关闭会话
    PeerFailure { peer: VirtualIp, error: NetError }, // 终态失败的特定原因（票 050；仅重连耗尽）
    LinkStats { peer: VirtualIp, stats: LinkStats },
    Error(NetError),
    Log(LogRecord),
}
```

- core 以单个 actor 任务串行处理 Command，向外广播 Event；UI 不做业务判断。
- 同一 peer 同一时间只允许一个配对流程；新 `Pair` 覆盖旧的 `Pairing` 会话前必须先取消。
- `Event` 必须可序列化（CLI `--json` 与未来 GUI 复用），不含 SDK 类型。介绍事件的 `session_id` 带 `serde(default)`，旧 JSON 缺少该字段时按空串解码。
- 票 040：`Event::PeerLeft { peer, reason }` 在收到合法 `GoingAway` 时广播（`reason` 为 `shutdown`/`disconnect`；票 045 的关闭码兜底另用仅本地的 `remote_closed`）。`PeerStatus` 增加可选 `remote_left: Option<GoingAwayReason>`（`serde(default)`，旧快照仍可解码）；本地 `disconnect`、新配对、重连成功时清除。
- 票 046：`StatusSnapshot` 用 `drop_unknown_address`/`drop_peer_offline` 取代原来的单一 `drop_unknown_destination`（两者均 `serde(default)`，旧快照仍可解码）。`LinkStats` 移除从未使用的每 peer `drop_unknown_destination`；每 peer 保留 `drop_reconnecting`。
- 票 050：`Event::PeerFailure { peer, error }` 在重连终止窗口耗尽时与 `PeerState { Failed }` 一起广播，且**只**用于 `Transport(ReconnectExhausted)`；其它终态失败（`LinkClosed`/`MtuTooSmall`/`DatagramUnsupported`）仍只有 `Event::Error`。它不是 `PeerLeft`，不携带优雅离开原因。`PeerStatus` 增加可选 `last_failure: Option<NetError>`（`serde(default, skip_serializing_if = "Option::is_none")`，旧快照仍可解码）；只由该事件写入，新配对、新 `Connected`、本地 `disconnect` 或会话关闭时清除。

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

    /// 该链路已认证 QUIC 上的控制通道（介绍信令）；测试链路可返回 `None`。
    fn control(&self) -> Option<Arc<dyn ControlTransport>>;

    async fn shutdown(&self);
}

pub enum SendError { Full, TooLarge, Closed, Unsupported }
```

- 只有 7 个方法；不预设计“多路径调度器”接口。`control()` 是介绍信令复用已认证连接的唯一接缝，不新增数据通道。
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
                                        Reconnecting ──bootstrap 丢失后 60s 无新 Connected──▶ Failed
                                        Connected/Reconnecting ──已认证 GoingAway──▶ Closed
```

- `Failed` 是终态（对该 peer），只能由用户重新 `Pair` 或 `Disconnect` 清除。`Reconnecting` 只覆盖**同一引擎会话内**的传输短暂中断，不承诺跨对端引擎重启自动恢复。SDK managed link 自身继续无限退避重连；`net-core` 不会因重试次数进入 `Failed`，但在该 peer 的 **bootstrap QUIC** 以非优雅原因结束（不是应用关闭码 0）后启动 **60 秒本地终止窗口**：窗口内没有新的 `Connected` generation 时，把 peer 置为 `Failed` 并停止重试（`Transport(ReconnectExhausted)`，退出码 6）。SDK 报告 `AuthenticationFailed`/`Stopped` 仍立即进入 `Failed`；用户也可随时 `disconnect` 终止重连。
- 终止窗口是本地会话管理策略，不是配对/连接阶段的应用层超时；它不伪造 `GoingAway`/`PeerLeft`，不声称“对端已离线”，不改变地址、预留或配置，也不自动重新配对。对端引擎重启后用户可直接 `invite`/`join` 重新配对：`Failed` peer 仍是裸 `invite` 候选（必要时先 `disconnect` 清理，§8.1/§9.4）。
- 进入 `Connected` 的前提：SDK 链路已认证，且 `max_datagram_size()` 为 `Some`。
- `Reconnecting` 由 SDK managed link 驱动；core 只观察状态，不自己重拨。
- 状态迁移全部产生 `PeerState` 事件；UI 不推断状态。
- 票 040：收到合法 `GoingAway` 后该 peer 直接进入 `Closed`，移除数据面 link、控制通道与队列，清理介绍状态；后续 SDK `Reconnecting` 事件不得把它恢复为 `Reconnecting`。`Closed` 允许重新 `Pair`/裸 `invite`。`GoingAway` 不是连接失败，也不是应用层超时。

### 6.5 错误模型

```rust
pub enum NetError {
    Config(ConfigError),        // 子网/地址/重复/MTU/peer 数
    Tun(TunError),              // Permission/DeviceBusy/Io
    Route(RouteError),          // 添加/删除失败
    Pairing(PairingError),      // Rejected/CodeMismatch/InvalidText/Conflict/PeerMismatch/NoActiveSession/NotReady/AlreadyConnected/NotConnected
    Transport(TransportError),  // NoDirectPath/DatagramUnsupported/LinkClosed/MtuTooSmall/ReconnectExhausted
    Packet(PacketError),        // TooLarge/UnknownDestination
    Internal(String),
}
```

- SDK 0.2.0 提供明确的 `DirectPeerError::NoDirectPath`：仅当 ICE 从未提名候选对且没有已认证 QUIC 时返回。`net-core` 必须直接映射该变体；其余 `DirectPeerError` 按类别映射（`ManualSignal` → `Pairing`，socket/QUIC 故障 → `Transport`），不得把所有连接失败都报成 `NoDirectPath`。
- 票 050：`TransportError::ReconnectExhausted` 表示 bootstrap QUIC 非优雅丢失后终止窗口到期且没有新的 `Connected` generation；映射退出码 6，文案提示对端不可达或可能已重启、需重新配对。它不是优雅离开，不产生 `PeerLeft`。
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

- 默认 `10.77.0.0/24`；v0.1 只支持 /24（校验拒绝其他前缀）。`.0`/`.255` 拒绝。`.1` 固定为创建方；`.2`–`.254` 共 **253 个**可加入地址；地址簿含自身最多 254 个（`.1`–`.254`）。
- 初始创建者固定使用 `10.77.0.1`。地址簿 = 本机虚拟 IP + 配置中的全部 `[[peers]]`（含当前离线成员）。
- **显示名与地址簿分离（票 039/041）**：peer 的 OS hostname/`label` 只用于展示与命令输入寻址，写入配置后也不改变地址分配、成员判定或信任；名称允许重名，不能作为 peer 身份。地址簿与分配仍只使用虚拟 IP。用户可用 `peers rename <IP|名称> <新名称>` / `peers rename <IP|名称> --clear` 显式设置本机 `[[peers]] label`（原子写、0600，属主规则与配置写入相同）；名称去首尾空白、拒绝空/控制字符与“看起来像 IP”的名称、截断 64 字符。改名只写本机配置，不广播、不改变对端视图，也不进入凭证/INVITE/REPLY；自动学到的 hostname 只在 label 为空时写入，绝不覆盖显式名称。`invite`/`disconnect`/`pair` 的目标先按虚拟 IP、再按**引擎实时状态快照**的 `display_name` 精确解析；零匹配给出可操作错误，多重匹配列出全部 IP 并要求改用 IP，绝不静默选第一个。`reserve cancel`/`reserve forget` 仍只接受虚拟 IP。
- **任意已同步节点都可以邀请**：`.1` 只是第一个邀请方。已有 peer 的节点（包括重新上线的 `.1`）必须至少连接到一个 peer 并完成 roster 合并后才能**在 `reserve` 中分配新地址**，避免用过期地址簿分配；只有尚无 peer 的初始 `.1` 可直接为第一个成员预留地址。
- 分配**新地址**（仅 config 阶段 `reserve`）：邀请方从地址簿取最大末位 `+1`，从 `.2` 开始（`.1` 已属自身），`.254` 为最后可加入地址；超过 `.254` 返回明确的地址耗尽错误，不分配、不生成凭证。**连接阶段 `invite` 不分配地址**（票 034）。
- 地址分配**单调递增且永不复用离线地址**：某地址离线或缺席仍保留，后续新节点取当前最大末位 `+1`；重启/重入必须沿用自己配置中的地址，不重新分配。
- **地址预留与连接分离**：临时地址只由 config 阶段 `reserve` 写入 `reservations.toml`，与配对会话分离。配对取消、拒绝、连接失败或引擎退出**不释放**预留；只有显式 `reserve cancel`/删除或删除配置/预留文件才释放（票 030/033）。连接阶段 `invite` 只复用已有预留或已配置 peer 地址，不新建预留、不改预留状态；只有配对确认并建立认证连接后才写入本地配置并广播。配对失败可重试，占用不变。
- **预留持久化（票 033）**：配置阶段 `reserve` 从“持久 peer + 本地预留 + 远程预留”中取下一个空闲地址，生成 `p2pjoin1:` 短凭证，**先原子写入 `reservations.toml`（`Offered`），写盘成功后才广播并打印可用凭证**；写盘失败时不广播、不返回可用凭证。收到广播的成员先校验/落盘，再让分配器跳过该地址；成员写盘失败时内存仍跳过，但 `status` 标注“未持久化”并报错，不能假装已落盘。连接阶段的 `invite` 只读取该预留文件，不再新增或推进预留；连接成功提交为 peer 后删除对应预留。
- **离线 config 模式（票 035）**：无引擎的配置管理模式中，`reserve`/`reserve ack` **仅**在本机为初始 `.1` 且 `peers` 为空时可用。该路径加载 `config.toml` 与同目录 `reservations.toml`，从持久 peer + 本地/远程预留分配、生成短凭证、原子写入 `Offered`/`Acknowledged`，并标记 `pending_broadcast`；**不广播**，生成凭证与写盘不需要 root。其余节点或已有 peer 的场景必须启动引擎，完成“已连接控制流 + roster + 预留快照”同步后在线分配；否则返回可操作错误，提示先启动引擎并完成同步。
- **启动重播与冲突失败关闭**：引擎启动时加载预留文件并重播 `pending_broadcast` 的本地预留，只有成功广播/发送快照后才清除标记。若待广播地址与已同步 roster 中的成员或另一条活跃预留冲突，**失败关闭**：阻止新地址分配并要求显式 `reserve cancel <IP>`，不得静默覆盖或删除该预留。**已持久化 peer 优先**：若该地址已写入本机 peer 表，则视为已提交成员（连接成功后的正常状态），启动时删除对应预留而不要求取消；这修复了“提交 peer 后清除标记前崩溃”导致真实成员地址被当成冲突的问题（SPEC §8.1）。冲突期间快照不发布冲突条目；显式取消后（`Released` 墓碑）分配才恢复。
- **分区边界**：离线分配只服务于天然单节点的初始 `.1` 引导，不提供分布式唯一性保证；已有成员的网络增员必须在线串行完成。广播/持久化不是共识，分区期间仍可能冲突；程序在启动/分配前检测并失败关闭，但已交给加入方的凭证可能仍需人工重新配置。方案 C（任意节点离线生成 + 事后裁决）不采用。
- **三态与无自动过期**：`Offered`（半预留）< `Acknowledged`（半确认，收到 `p2pack1:` 回执）< `Released`（终态墓碑）。状态只前进：更高状态必须来自不更旧的 epoch，同状态只在 epoch 更新时刷新；更高 epoch **不得**把 `Acknowledged` 退回 `Offered`，旧 epoch/旧状态被忽略；`Released` 不能被旧广播复活。**没有 `expires_at`、租约或超时**：只有 owner 的 `reserve cancel`、删除配置/预留文件，或成员的显式 `reserve forget` 才结束预留。owner 的完整快照只合并已有状态，快照缺失某条远程预留不会静默删除它。
- **远程预留与同步门槛**：远程 `Offered`/`Acknowledged` 参与地址分配，但只在“已连接控制流 + 至少一次 roster + 预留快照已交换”之后；未完成同步前拒绝分配新地址。`status`/`peers` 分区显示已持久化成员 / 本机半预留 / 本机半确认 / 远程半预留/半确认，并标注未上线/未持久化。
- **快照不发送收件人自己的地址（票 048）**：向某个 peer 发送预留快照时跳过 `assigned == 该 peer` 的条目；该地址即将/已经成为对端的持久化 peer，对端会以“assigns this node's own address”拒绝，属于协议冗余。其余条目照常发送，预留状态机与文件不变；过滤只影响本次发送，不释放、不过期预留。
- **预留文件损坏**：`reservations.toml` 读取、解析或校验失败时**失败关闭**：报错并阻止新地址分配，直到修复或显式删除；不得按空预留继续分配。
- **并发冲突**：A、B 在收到彼此广播前同时预留同一地址时，按确定性 `(inviter_ip, nonce, epoch)` 较小者胜；败方把本地预留写为 `Released` 并广播，提示自己的加入方重新配置。连接阶段地址冲突仍然拒绝。广播/持久化不能解决网络分区，不声称强一致；用户串行加入、立即广播 `Offered` 与同步门槛是主要防线。
- `reserve` 的地址分配只在 actor 或 config 模式预留路径的单写路径内执行：分配时同时考虑配置地址簿与本地/远程预留；连接阶段不参与分配。CLI 不基于状态快照自行分配。
- 连接阶段 `invite` 的地址解析（票 034/038/042）：
  - `invite <IP>` 只接受**已有配置 peer** 或**本机活跃预留（`Offered`/`Acknowledged`）**，直接复用该地址；对未配置/未预留的显式地址（例如 `invite 10.77.0.9` 而地址簿只有 `.1`–`.3`）返回稳定的配置类错误 `PeerNotConfigured`（退出码 2）。若该地址已有活动会话，actor 返回 `AlreadyConnected`；CLI 给出精确的 `disconnect <IP>`（有本机名称时同时给出 `disconnect <名称>`）提示，但**绝不自动断开**。
  - 裸 `invite` 由 actor 按两级候选解析；CLI 通过只读控制命令 `QueryInviteCandidates` 获取候选，**始终**编号列出（序号 + IP + 名称 + 类型/状态）并要求显式选择，即使只有一个候选也不自动复用、不设默认；空行取消且不建会话，最终仍以 `Pair { peer, CreateInvite }` 交给 actor 复核，不使用 CLI 的过期快照直接建会话：
    1. **优先：地址未处于活动会话的本机活跃 `Acknowledged` 预留。** 存在时只在这些预留中选择，绝不把已配置 peer 混入；多个列出并要求显式选择。
    2. **第二级：没有可用 `Acknowledged` 预留时，使用 `config.peers` 中会话状态为 `Idle`/`Closed`/`Failed` 的已配置成员。**
  - 候选**排除** `Pairing`/`Connecting`/`Connected`/`Reconnecting` 的活动会话，也排除与活动会话同址的预留；这些目标只能先通过裸 `disconnect` 的活动会话列表显式清理，不得把活动 peer 放进候选让用户“重新邀请”。
  - 仅有 `Offered`（尚未回执）的预留**不是候选**，提示先 `reserve ack`。所有已配置 peer 都在活动会话且没有可用预留时，返回可操作错误，提示先裸 `disconnect` 从活动列表中选择要断开的 peer 再 `invite`；真正零候选时说明新成员先 `reserve`/`reserve ack`、已有成员先写入配置或显式 `invite <IP>`。选择阶段不修改 `reservations.toml`/`config.toml`、不启动配对会话、**绝不自动分配新地址**。
  - 同一地址的重复邀请复用同一预留/配置地址，不产生新分配。`status`/`peers` 把未确认的预留单列并标注“未上线/未持久化”，不得与已持久化 peer 混淆；已配置但未连接的 peer 显示“已配置、当前未连接（可 invite 重新配对）”。
- **重新配对已有 peer（票 042）**：正常优雅退出后对端会话由票 040 自动关闭为 `Closed`，可直接裸 `invite` 并在候选列表中显式选择；崩溃/断网留下的 `Reconnecting` 不是候选，须先用裸 `disconnect` 从活动会话列表中显式清理。终止窗口耗尽后的 `Failed` 与 `Closed`/`Idle` 一样是裸 `invite` 候选，可直接重新配对，必要时先 `disconnect` 清理。`invite <IP>` 显式复用配置中的原地址（活动会话返回 `AlreadyConnected`）。两种方式都不分配新地址；离线或全部重启后也可使用，用于重启/重入/重新信任。
- 加入方不得自行推导或重新分配：`join` 始终使用本机 `config init` 写入的地址。连接阶段 INVITE 不再携带 `assigned_ip`；`join` 校验 INVITE 的邀请方 `ip` 与本机已知 peer/地址簿一致、roster 同 /24 去重且包含邀请方与本机地址。旧版 INVITE（含 `assigned_ip`）仍可解码；其值与配置不一致时返回可操作错误，说明“连接阶段不分配地址，请让邀请方使用同一预留地址重新 `invite`”，**绝不建议加入方改号**（§9.1）。
- `config init` 创建方只写 `.1` 与空 peer 表。加入方在 `config init` 粘贴邀请方生成的短入网凭证（`p2pjoin1:`，格式见 §9.1）：`assigned` 写为本机 `virtual_ip`，roster 去重并去掉自身后写为 peer 表；随后打印 `p2pack1:` 短回执让加入方回传。加入方**不需要知道或输入 IP**。配置阶段只写本地配置，不连接、不建立信任。保留 `config init --address ADDR` 作为脚本兼容（只写地址与空 peer 表），以及 `config set-address ADDR`（仅在 peer 表为空、尚未加入时纠正地址；已有 peer 时拒绝）。不粘贴、不保存 SDK INVITE。
- v0.1 不做 DHCP、不做主动冲突探测；启动时只做本地配置校验。邀请串行由用户保证；程序仍在 join/配对阶段检测地址冲突（同一地址、`PeerIsSelf`、roster 不一致），明确报错并提示重新生成邀请，不静默改号。两端配置相同虚拟 IP 时，配对阶段检测并拒绝（连接前报 `PairingError::Conflict`）。
- 规模：目标 2–5 台，硬上限 8 个 peer（配置校验拒绝超过 8 个 peer）；`.2`–`.254` 的 253 个可加入地址用尽后拒绝新增，不因上限 8 而放宽地址规则。

### 8.2 配置文件

手写配置与 `config init` 共用同一 TOML 结构。配置路径按以下优先级解析：

1. `P2P_NET_CONFIG` 环境变量。
2. 显式 `--config PATH`（全局选项，可用于无子命令交互、`config init/path/show/check/set-address`、`run`、`doctor`）。
3. `sudo` 调用者的配置：以 `SUDO_UID` 查询 passwd 得到调用者 home，使用其 `~/.config/p2p-net/config.toml`。不读取 root 的 `HOME`。调用者的 `XDG_CONFIG_HOME` 在 `sudo` 下通常不保留、不可靠，v0.1 不承诺读取；需要非默认位置时由调用者设置 `P2P_NET_CONFIG` 或显式 `--config`。
4. 当前用户的 XDG 配置：`$XDG_CONFIG_HOME/p2p-net/config.toml`（未设置时为 `$HOME/.config/p2p-net/config.toml`）。直接 root 登录时使用 root 自己的 XDG 配置。

- `P2P_NET_CONFIG`/显式 `--config` 的基准路径可指向配置文件或目录：已存在且为目录，或以 `/` 结尾（目录可以尚不存在），解析为 `<路径>/config.toml`；已存在的普通文件（含符号链接，沿用既有符号链接拒绝覆盖规则），或不存在且未以 `/` 结尾的路径，视为配置文件本身。已存在但不是普通文件/目录（FIFO、socket、设备等）明确报“路径类型不支持”。
- 规范化结果统一用于 `config init/path/show/check`、`run`、`doctor` 与无子命令交互模式。发生“目录 → 配置文件”规范化时打印 `配置目录: … → 配置文件: …`；`config init` 打印最终配置文件绝对路径。
- **不存在 `/etc/p2p-net/config.toml` 默认路径**。root 只用于启动引擎与创建 TUN；提权不会把配置写进 root 或 `/etc`。
- 配置文件 0600、新建 `p2p-net` 目录 0700、属主为调用者。`sudo` 场景由 root 写入后 `chown` 到 `SUDO_UID:SUDO_GID`；已存在的共享父目录不修改权限。
- 写入使用同目录临时文件，**先在临时文件上完成解析/校验，再 `rename`** 到目标；拒绝跟随符号链接覆盖。`rename` 之后的回读若仍失败，按持久化失败处理，并从磁盘重新读取以对齐内存（不得继续用旧内存配置覆盖新磁盘内容）。
- `config init` 的“拒绝覆盖”是原子的：临时文件以 `O_EXCL` 创建，最终通过 `link` 发布（目标已存在即 `EEXIST`），因此并发 `config init` 或引擎写回不会被最后一次检查后的覆盖。`config init`/配置写回后重新解析并校验，失败时打印具体字段且不启动引擎。生成后的文件仍是普通 TOML 配置，可继续手工编辑。
- `config init` 只写 `config.toml`；仓库不再生成任何 `pending-*` 文件，也没有 `--pending` 参数。配置目录迁移只需移动 `config.toml`。
- 配置与连接分离：配置阶段不连接、不配对、不建立信任、不修改其他节点配置、不提交全局地址；只有连接/配对成功才写本地 peer 表、广播 roster 并更新已连接节点（§9.7）。

TOML：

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

配置阶段与连接阶段使用两种不同文本。**配置阶段**（`config init`，无需 root）只交换短入网凭证/回执：邀请方在地址预留流程中按地址簿分配地址并生成 `p2pjoin1:<base64url>`，加入方粘贴一次后写入本机地址与 peer 表并打印 `p2pack1:<base64url>` 回执；配置阶段不连接、不建立信任、不提交成员关系。**地址预留在 rc.6 完整实现（票 033）**：owner 执行 `reserve` → 分配地址、生成 nonce/凭证、**先写 `reservations.toml`（`Offered`）再广播**并打印短凭证；加入方 `config init` 选 2 粘贴凭证；owner 执行 `reserve ack` 粘贴回执，**先写 `Acknowledged` 再广播**；此阶段仍不写 peer/roster。**票 037 起，引擎模式的 `reserve ack` 在确认落盘后，于同一 actor 串行命令路径内复用该预留地址生成连接阶段 INVITE**（不重新分配地址），输出以“连接阶段”分隔标题明确标注；若 INVITE 生成失败，确认不回滚，报告确认成功与可操作错误（提示完成同步后用 `invite <IP>` 重试）。交互菜单提供“邀请新成员”向导串联 `reserve` → 回执 → `reserve ack` → 连接 INVITE，每一步落盘、可取消、失败关闭；多个活跃预留时必须显式选择，不静默选择，也不自动连接或持久化信任。**连接阶段**沿用下面的 SDK 手工配对原语（`begin_creator`/`begin_joiner`、`connect_transport`、`ManualConfirmation`），CLI 只负责传递文本；拿到 REPLY 后用本端已算出的比较码自动确认（与 `p2p-transfer` 的 `verify_user` 一致），不要求人工核对 6 位码。连接阶段仍使用 `invite <已有预留地址>`/裸 `invite` 与 `join`，与配置阶段的 `reserve` 明确区分：

1. 邀请方执行 `reserve ack` 成功后直接得到该预留地址的连接阶段 INVITE（票 037）；也可稍后在菜单执行 `invite <预留地址>`（`invite <IP>`）或裸 `invite` 重新生成。裸 `invite` 的候选按票 038/042 解析：先看地址未处于活动会话的本机活跃 `Acknowledged` 预留（有则只在这些预留中选择），没有可用预留时才列出会话状态为 `Idle`/`Closed`/`Failed` 的已配置成员；**始终**编号列出（IP + 名称 + 类型/状态）并要求显式选择，即使只有一个也不自动复用、不设默认，空行取消。`Pairing`/`Connecting`/`Connected`/`Reconnecting` 的活动会话不是候选，须先裸 `disconnect`；`invite <IP|名称>` 指向活动会话时返回 `AlreadyConnected` 并提示精确的 `disconnect` 命令，不自动断开。两者都**复用 config 阶段已确定的地址**，不分配、不推荐新地址。连接阶段输出只有可复制粘贴的 INVITE 和一句“让对方启动引擎后 `join`”，不含配置性地址、短凭证或 config 阶段步骤。所有目标都在活动会话时返回可操作错误，提示先 `disconnect`；真正零候选时说明新成员先 `reserve`/`reserve ack`、已有成员需先写入配置或显式 `invite <IP>`。
2. 加入方在菜单执行 `join` 并**粘贴一次** INVITE（或脚本用 `pair 10.77.0.1 --join <INVITE>`），得到 REPLY 文本。引擎**始终使用本机已配置地址**；校验邀请方 `ip` 与已知 peer/roster 一致、roster 同 /24 去重且包含邀请方与本机地址。旧版 INVITE 的 `assigned_ip` 与本机配置不一致时返回可操作错误，说明连接阶段不分配地址、请邀请方使用同一预留地址重新 `invite`，**不得建议加入方 `config set-address` 改号**。
3. 邀请方执行 `pair 10.77.0.2 --reply <REPLY>`。
4. 拿到 REPLY 后，双方用本端比较码自动 `Confirm { accept: true }` 并进入连接，不显示、不要求输入 6 位码。连接前打印一行安全提示：`INVITE/REPLY 已验证；请确保两个连接码通过可信、私密渠道交换。` 手工配对的安全边界是信任带外交换的 INVITE/REPLY。
5. 双方进入 `Connecting → Connected`；失败则 `Failed` 并给出类别。**只有连接成功后才**把新 peer / 导入的 roster 持久化到本地配置并立即向已连接 peer 广播完整 roster；取消/失败/进程退出不写 peer 表，也不自动释放临时地址（显式释放见 §8.1）。
   - **先写盘、后报成功**：成功回调必须先完成地址簿写盘，只有写盘成功才向 CLI 返回成功、打印“配对成功/地址簿已从 INVITE 导入”并广播 roster。写盘失败时命令以配置/I/O 错误失败（退出码 2），文案明确“peer 已连接，但地址簿未保存”，CLI 不得打印成功或导入。
   - 写盘失败但连接仍可用时，该 peer 保持已连接并在 `status`/`peers` 的“已连接但未持久化”一栏显式列出；随后的成功 merge 必须把它一并写盘，绝不能从过期 `self.config` 重建 peer 表而把它丢掉。临时预留继续占用该地址，直到写盘成功或显式取消预留。

- **显示名（票 039/041）**：连接建立后，每端在已认证控制面的 `Roster` 中携带本机 OS hostname；接收方只在该 peer 的 `label` 为空时持久化，**绝不覆盖用户手写 label**。用户用 `peers rename` 设置的本地别名不会重新广播，改名只影响本机显示（票 041）。hostname 去首尾空白、拒绝空值/控制字符、截断到 64 字符；非法值忽略。名称只用于展示与命令输入寻址，不进入 `p2pjoin1:`/`p2pack1:`/INVITE/REPLY，也不参与信任、路由、地址分配或成员判定；写盘失败只记录告警，不影响连接或 roster 合并。
- 配对文本含候选与临时凭据，只通过用户选择的带外渠道传递；**不进入配置、不写入日志**。`config init` 只粘贴短入网凭证，不粘贴、不保存 SDK INVITE；INVITE 只在连接阶段使用，且没有任何 `pending-*` 文件。
- **配置阶段短凭证格式（v0.1）**：`p2pjoin1:<base64url(payload)>`，payload 为 version=1、net=0、邀请方末段、分配地址末段、roster（1–9 个末段，去重、含邀请方与分配地址；地址簿最多 8 个 peer 加邀请方自身）、8 字节 nonce；固定 `10.77.0` 前缀不写入。加入方校验版本/网络、`assigned` 在 `.2`–`.254` 且不等于邀请方、roster 同 /24 去重且含邀请方与 `assigned`。**回执**：`p2pack1:<base64url(payload)>`，payload 为 version、邀请方末段、分配地址末段、凭证 nonce、8 字节 joiner nonce；邀请方校验 nonce/地址后才推进预留。凭证/回执不含 SDK INVITE、证书、候选地址或过期时间，只通过可信带外渠道交换。
- **预留命令与传播（票 033）**：
  - `reserve`：分配、生成 nonce/凭证、写 `Offered`、广播；**只打印短凭证和加入方步骤（`config init` → 选 2 → 粘贴），不打印需要抄写的 IP**。写盘失败时不打印可用凭证、不广播。
  - `reserve ack <p2pack1:>`：校验 inviter/assigned/nonce，写 `Acknowledged` 后广播；不修改 roster/peer。引擎模式下随后复用该地址生成连接 INVITE（票 037），以分隔标题标明连接阶段；生成失败不回滚确认。
  - `reserve cancel <IP>`：owner 显式释放；先写 `Released` 再广播；无自动过期；旧 nonce/epoch 不再复用，新预留使用新 nonce/epoch。
  - `reserve forget <INVITER> <IP>`：成员显式删除一条孤儿远程预留，需确认，**只改本机文件、不广播**；提示加入方可能仍在使用该地址。
  - **离线配置模式（票 035）**：无引擎时，初始 `.1` 且 `peers` 为空可直接 `reserve`/`reserve ack`，落盘 `Offered`/`Acknowledged` 并标记待广播，不需要 root；引擎启动后补播。离线路径无法生成 SDK INVITE，输出保持配置阶段，只提示启动引擎后用 `invite <IP>` 获取连接 INVITE，不声称已建立连接。其他节点/场景必须先启动引擎并完成 roster 与预留快照同步。
  - 控制消息 `AddressReservation{state, inviter, assigned, nonce, roster, epoch, origin, ttl}` 只在已认证控制流上接受；按 `(inviter, assigned, nonce)` 去重、忽略旧 epoch，`Released` 为墓碑。成员不改 peer/roster、不广播 roster。`ttl` 是跳数（默认 1），不是时间；必要时按 `origin/ttl` 单跳/多跳转发。roster 同步时交换预留快照并幂等合并。
- 配置阶段的凭证/回执解析失败时必须重新提示而不是退出；空行/EOF/`q` 取消且不写任何文件；错误与终端/日志不得回显完整凭证、回执或 INVITE。
- p2p-net 在 SDK 文本外再包一层 `p2pnet1:<base64(JSON)>` 信封（**v2**）。v0.1 固定 `10.77.0.0/24`，地址段只携带**最后一段**（JSON 数字，如 `1`/`2`/`4`）；解码时补回 `10.77.0` 前缀。旧版完整 IP 字符串（`"10.77.0.1"`）与点分末段（`".1"`）仍可解码。**新编码的连接阶段 INVITE 不再携带 `assigned_ip`**；JSON 字段：

  ```json
  {"sdk": "<原始 INVITE/REPLY 文本>", "ip": 1, "roster": [1, 2]}
  ```

  - `ip`：邀请方自己的虚拟 IP 末段。
  - `roster`：邀请方当前地址簿（含邀请方自身、本次复用的预留地址、全部已知成员，含离线成员）的末段。它只用于校验，不是地址推荐。
  - 加入方校验：`ip` 与本机已知 peer/地址簿一致；`roster` 去重、同一 /24，且**包含邀请方 IP 与本机已配置地址**；重复条目、越界或缺少任一地址一律拒绝并报 `PairingError`。SDK 配对文本仍由 SDK 校验。
  - `assigned_ip`：**仅旧版信封兼容**。旧 v2 信封可能仍携带它；值与本机配置一致时接受，不一致时返回可操作错误（见下），新编码不再生成该字段。
  - 加入方持久化的配置：连接成功后 `peers` 为校验通过的 `roster` 去掉自身；legacy 时 `peers` 至少包含邀请方 `ip`。不得把自身重复写入 peer 表。
  - 旧 `p2pnet1` 信封仍可解码：有 `assigned_ip` 时按旧值校验；完全无 `assigned_ip`/`roster` 时按旧的“对方 IP `+1`（`.254` 时 `-1`）”规则校验本机已配置地址。匹配才继续并标注 legacy；不匹配返回可操作错误，说明连接阶段不分配地址、请邀请方用同一预留地址重新 `invite`；**不得建议加入方 `config set-address` 或修改本机地址**。
  - 新信封仍使用 `p2pnet1:` 前缀；未知字段保持 `deny_unknown_fields` 拒绝，不做版本协商。
  - `invite` 不再打印地址摘要（不输出 `已用`/`给你的地址`），只输出可复制粘贴的 INVITE 文本与一句连接阶段说明。
- 信封用途：配对前发现双方配置了相同虚拟 IP（报 `PairingError::Conflict`），核对对端虚拟 IP 与目标一致，并让加入方校验 `roster` 含邀请方与本机；信封不改变 SDK 文本，也不再向加入方推荐配置地址。
- **手工配对无应用层超时**：INVITE/REPLY 的人工复制/粘贴和连接阶段都没有 120 秒或任何人类可感知的截止时间。会话只在显式取消、引擎停止、进程退出、成功提交或连接失败时结束；SDK 自身的传输/信令超时保留，但不再叠加 p2p-net 的短截止。地址预留不因配对会话结束/失败而释放（§8.1）。
- REPLY 的信封/对端错误（缺少 `p2pnet1:` 前缀、base64/JSON 无效、对端 IP 不符、分配地址不符）可在同一会话内重新粘贴，不销毁配对会话、不需要重新生成 INVITE。**SDK 层拒绝**（SDK 文本无效、截断或与本次 INVITE 不匹配）不在此列：`PendingCreator` 的一次性状态已被消耗，必须重新生成 INVITE 并让加入方重新 `join`，不能沿用同一 INVITE 重试；错误明确提示需要新的 INVITE，而不是“pairing is not ready”。只有显式取消/会话不存在/已连接才结束会话。加入方失败路径清理配对会话，但保留地址预留。
- 手工配对是两两的；N 节点若全部手工需要 N(N-1)/2 次。rc.3 起，已连接成员可用介绍配对补全其余边（§9.6），但首次成员关系仍逐个人工建立。

### 9.2 known peers 与持久化

- v0.1 不持久化身份、候选或跨进程信任；地址簿（虚拟 IP）与分配地址持久化在配置中。进程重启后会话重新建立，介绍配对按配置地址重新发起。
- `peers` 显示配置中的地址簿与当前进程内的会话；已配置但当前未连接的 peer 标注“已配置、当前未连接（可 invite 重新配对）”。地址持久化不等于身份或信任持久化。
- 已连接但地址簿写盘失败的 peer 不会被 `status`/`peers` 隐藏：它们出现在独立的“已连接但未持久化”一栏，并继续参与后续 merge；只有写盘成功后才转为已持久化 peer。写盘失败后的内存状态以磁盘为准（回读失败时重新读取配置文件），避免内存与磁盘分叉。
- v0.2 可引入 known-peer（身份指纹 + 最后可用候选），但不得引入信令服务器；是否做由 v0.2 重新决策。

### 9.3 多 peer 管理

- 每个 peer 独立 actor/任务、独立队列、独立状态；任何 peer 的失败不改其他 peer 的状态。
- 并发配对允许，但同一 peer 串行；配对期间该 peer 的 `Connecting` 不阻塞其他 peer。
- 配置中的 peer 默认不主动连接；首次成员关系必须显式手工配对。此后已连接成员可经介绍配对自动连接地址簿中尚未连接的 peer（§9.6）。
- 运行时新增 peer：邀请创建时把未知 peer 以 `Idle` 注册进 actor 配置，配对确认后再 `add_peer` 进入数据面；配置写回使用 §8.2 的原子写入，0600、恢复调用者属主。写盘失败时命令失败并从磁盘对齐内存；若 rename 已发生则以磁盘内容为准，不以旧内存覆盖。
- 地址簿合并：去重、忽略自身、校验同一 /24、拒绝超过 8 个 peer；重复条目幂等。
- `disconnect` 只关闭该 peer 的会话；后续介绍/重连事件可重新发起配对（受退避限制）。
- `disconnect --all` 关闭全部会话但保留 TUN（`run` 仍运行），用户可再次配对。
- 配置 peer 上限仍为 8；介绍不会突破该上限。

### 9.4 重连

- 依赖 SDK managed link：链路断开 → `Reconnecting`；SDK 重连成功 → 新 generation → `Connected`。
- core 不主动重拨、不重建 TUN；重连期间缓冲最多 50 ms，之后丢包并计数。
- 票 046：超过 50 ms 缓冲后的丢弃计入每 peer 的 `drop_reconnecting`，它是**本地重连策略**计数，不是网络丢包、链路质量或对端丢失指标；它单独展示，不与队列满/过大/非法等本地丢弃混为“丢包”。每 peer 统计在 `generation` 变化时重置；数据面全局的 `drop_unknown_address`/`drop_peer_offline` 自引擎启动累计。
- 发往已配置/已知但当前没有活动会话的地址的包计入全局 `drop_peer_offline`；地址不在地址簿时才计入 `drop_unknown_address`。`sent_packets` 只表示已交给链路，不代表对端已收到。
- 重连使用 SDK 当前行为（bootstrap 的旧远端地址）；NAT 映射变化导致失败属于已知风险，v0.1 不自行修复。
- SDK 的 managed link 在单个引擎会话内无限退避重连，`net-core` 不自行重拨、不设次数上限；可恢复的是同一引擎会话内的短暂路径故障（路径抖动、managed link 辅助连接短暂断开而 bootstrap 仍存活等）。SDK 报告认证失败/停止（`ManagedLinkPhase::AuthenticationFailed`/`Stopped`）时立即进入 `Failed`（`Transport(LinkClosed)` 或 `NoDirectPath`）；用户可随时 `disconnect` 终止重连。
- **有界终止窗口（票 050）**：对端引擎重启、重新配对或换监听端口后，本端旧的重拨目标与内存凭据不再匹配，SDK 的重拨不会成功。为避免长期显示“重连中”并暗示一个不会发生的自动恢复，当该 peer 的 **bootstrap QUIC** 以非优雅原因结束（不是应用关闭码 0）时，`net-core` 把“bootstrap 已丢失”永久记录在该链路生命周期内，并使用可重新布防的 `RECONNECT_TERMINAL_WINDOW = 60s` 本地终止窗口：
  - bootstrap 丢失时若 SDK 已处于 `Reconnecting`，立即从丢失时刻起布防 60 秒窗口；若当时仍为 `Connected`，则在之后观察到 `Reconnecting` 时布防；
  - 出现**更新的** `Connected` generation（`session_generation` 递增）表示同一引擎会话内恢复，解除当前窗口但保留“bootstrap 已丢失”事实；之后再次进入 `Reconnecting` 会重新布防一个新的 60 秒窗口，不会永久失去终止能力；
  - 窗口到期时：若 peer 已为 `Connected`，仅防御性解除窗口；否则（`Connecting`/`Reconnecting`/`AuthenticationFailed`/`Stopped`）把该 peer 置为 `Failed` 并停止重试，错误为 `Transport(ReconnectExhausted)`（退出码 6，文案提示对端不可达或可能已重启、可直接 invite 重新配对）；
  - bootstrap QUIC 以应用关闭码 0 正常结束仍按票 045 立即 `Closed`（`remote_left = remote_closed`），不等待窗口。
  终止窗口只读取 bootstrap 关闭原因并计时，不新增保活、心跳或配对超时；它是本地会话管理策略，不是连接/配对阶段的应用层超时。终止时**不得**伪造 `GoingAway`/`PeerLeft`，不得声称对端离线，不改变地址簿/预留/配置，也不自动重新配对。`Failed` peer 仍是裸 `invite` 候选；用户可直接裸 `invite`/`invite <IP>`/`join` 重新配对（必要时先 `disconnect` 清理）即可恢复。
- **非优雅断链的检测上限（票 049）**：对端崩溃（如 `SIGKILL`）或拔网不发关闭帧，本端只能在 QUIC 空闲超时到期后判定链路断开。`transport_tuning()` 把 SDK 默认的 `max_idle_timeout` 从 120 s 调为 **30 s**，并显式设置 `keep_alive_interval = 10 s`（SDK 校验要求 idle ≥ 30 s 且 ≥ 3×keepalive）；该配置同时作用于 bootstrap QUIC 与 managed link。因此非优雅断链通常在最后一次收到对端数据约 30 s 后被检测并进入 `Reconnecting`，**不是立即检测，也不是应用层配对/连接超时**。链路很卡但仍在传输时可能被本地策略更早判为 `Reconnecting`；这仅改变本地“发现断链”的时机，不改变数据面转发、队列或重连缓冲语义。票 050 的 60 秒终止窗口从 bootstrap QUIC 的非优雅关闭时刻起算，与 049 的检测时延叠加后，`SIGKILL` 到终态通常约 90 秒。
- **优雅离开与故障的区分（票 040/045/049/050）**：对端正常退出或显式断开时，本端在已认证控制流上收到 `GoingAway`，立即 `Closed` 并停止重连；该路径不等 idle timeout，也不受票 049 的 30 s 空闲判定影响。对端崩溃、拔网或丢包没有该消息，先在约 30 s 后进入 `Reconnecting`；若票 050 的终止窗口到期仍无新的 `Connected` generation，则转 `Failed`。不新增应用层心跳或配对/连接超时；保活与空闲判定由 SDK 传输层 `TransportTuning` 配置（见上一条）。发送端的退出清理等待上限（每 peer 500 ms、整体约 2 s）只用于递送通告，不是连接/配对超时。
- **有界 flush（票 045）**：`GoingAway` 仍为 best-effort。所有写入完成后，发送端在既有整体预算内保留至多 150 ms 的 flush 窗口，再关闭 managed link 与 endpoint；SDK 公开 API 没有“关闭帧已发出”的 future，因此在 `AuthenticatedQuicLink::shutdown` 返回后再保留至多 100 ms，让 quinn 驱动有机会发出 `GoingAway` 流数据与 CONNECTION_CLOSE。这是投递窗口，不是应用层超时，也不改变“配对/连接无应用层超时”的约定；停止总时长增加有界且很小。
- **关闭码兜底（票 045）**：若 `GoingAway` 丢失，接收端在 SDK 会话的 **bootstrap QUIC** 以应用关闭码 0 结束时，视为对端优雅离开：关闭该 peer 会话、设置 `remote_left = remote_closed`（通用原因，见下）、广播 `PeerLeft`，不进入重连。不能使用 managed link 自身的 `Connection::close_reason()`：SDK worker 在发布 `Reconnecting` 前会先本地 `shutdown` 该连接，把远端关闭原因覆盖为 `LocallyClosed`（loopback 测试已确认）。bootstrap QUIC 不会在本端被本地关闭，因此其关闭原因可可靠区分“对端主动结束会话”（码 0）与超时/传输错误/重置（保持 `Reconnecting`）。该判定只读取关闭原因，不引入新的超时或心跳；崩溃、拔网仍按 `Reconnecting`。
  - **已知限制**：quinn 的 `ConnectionRef::drop` 隐式关闭同样使用应用关闭码 0 与空 reason，因此干净 drop 或 panic unwind 也可能被判为优雅离开。`SIGKILL`、拔网没有关闭帧，仍为 `Reconnecting`；把“有码 0 关闭帧的干净关闭”按离线处理是有意取舍，避免重新引入长时间假 `Connected` 窗口（票 049 已把该窗口收紧到约 30 s），不额外叠加脆弱的时序启发式。
  - **原因语义**：关闭码本身无法区分 `shutdown` 与 `disconnect`，因此兜底路径使用仅本地产生的 `remote_closed`，CLI 显示“对端已关闭本连接（未收到原因）”，不得把 disconnect 误报成 shutdown。该原因不写入控制线，只出现在本地事件/状态快照。

### 9.5 断开语义

- `Disconnect`：先向该 peer 发送 `GoingAway { reason: disconnect }`（尽力而为、有界等待），再关闭 link、清空队列、状态 `Closed`；配置与 TUN 不变。
- 裸 `disconnect`（交互菜单，票 042）：读取引擎实时 `QueryStatus`，**只列出当前可断开的活动会话** `Connecting`/`Connected`/`Reconnecting`/`Failed`；`Idle`/`Closed`/`Pairing` 不列入。统一显示“序号 + IP + 名称 + 状态”，**即使只有一个也要求显式序号**；空行取消、`0`/越界/非数字报错且不断开任何会话。零个活动会话报告“当前没有可断开的活动会话”，不得提示 `config init`。已连接但地址簿写盘失败、快照 `unpersisted_peers` 中的 peer 也是活动会话，必须同样列入并标注“已连接但未持久化”。`disconnect <IP|名称>` 与 `disconnect --all` 保持显式行为。
- `DisconnectAll`：对每个活动 peer 各发一条 `GoingAway { reason: disconnect }`，再全部关闭；TUN 保留。
- 进程退出（`Command::Stop`、`SIGINT`、`SIGTERM`）：在关闭任何 peer 链路前，向**每一个有已认证控制流的 peer**各发一条 `GoingAway { reason: shutdown }`；full mesh 下即广播所有活动会话，不经介绍人转发。发送为 best-effort：单条至多 500 ms、整体至多约 2 s，失败只记日志，绝不阻止退出。发送后保留 §9.4 所述的有界 flush 窗口，再关闭 link/endpoint；之后所有 peer 进入 `Closed`，再关闭 TUN。
- 接收 `GoingAway`：仅在 `channel_from == message.from`、`message.to == 本机`、发送方是已配置 peer/已知会话时接受；否则按既有 rejected 统计丢弃且不改变状态。接受后立即关闭该 peer 的 link、移除控制通道/队列、清理介绍状态，状态 `Closed` 并记录 `remote_left`；不写 `config.toml`/`reservations.toml`，不改变地址簿、预留、信任或成员关系。之后可直接裸 `invite`/`invite <IP>` 重新配对，无需先手动 `disconnect`。
- 混合版本：旧版本收到 `GoingAway` 按 malformed 丢弃并计数；自动关闭只在双方均为票 040 之后版本时生效，不作为跨版本保证。
- 用户取消配对：释放临时资源，状态 `Idle`。

### 9.6 peer 介绍（rc.3）

已直连的成员可以在**已认证的连接**上把彼此介绍给对方，使两个尚未直连的 peer 自动建立直连。介绍人只转发配对信令，不转发数据，也不改变“无直连即失败”的语义。

#### 9.6.1 控制通道

- 复用每条 peer 的已认证 managed QUIC 连接上的**双向流**；不新增数据通道，不使用 UDP 控制包，不破坏 DATAGRAM 数据面。
- 每条消息一帧：长度前缀 + JSON；单帧上限 **64 KiB**；字段至少含 `version`、`msg_id`、`from`、`to`、`kind`。
- `msg_id` 只需在**发送方引擎实例**内唯一：每次引擎启动生成随机实例标识（128 bit），形如 `"{virtual_ip}/{instance}-{counter}"`。重启后 `counter` 可从 1 重新开始，但实例部分不同，因此对端不会把新会话的消息误判为重放。`msg_id` 始终是不透明字符串，协议版本仍为 1；旧对端只做 `(from, msg_id)` 比较。
- 接收任务随连接 generation 重建；连接重连后重新接受流；发送失败返回可重试错误。
- 消息按 `(from, msg_id)` 去重，按 `session_id` 关联请求与响应；过期/重放消息丢弃并计数（`introduction.replays`，`status --json`/`doctor` 可见；拒绝时以 DEBUG 记录 peer、`msg_id` 与累计数）。
- 建立新的已认证控制通道（新的会话/配对）时，清理该 peer 的旧 `(from, msg_id)` 去重记录。这仅是对实例唯一 ID 的防御性补充，不替代随机会话实例标识。

#### 9.6.2 消息类型

| 消息 | 字段 | 语义 |
| --- | --- | --- |
| `Roster` | `members: [VirtualIp], epoch, names?: {VirtualIp: String}` | 发送方地址簿；接收方按 §9.3 合并，并可继续介绍。`names` 为可选的**仅显示**名称映射（票 039），只携带发送方本机 hostname；用户设置的本地别名不会重新转发（票 041）。旧消息无此字段仍可解码；名称可重名，不参与信任/路由/地址分配，接收方只在 peer `label` 为空时持久化。 |
| `PairOffer` | `from, to, session_id, invite, roster` | 创建方发给目标；通常经介绍人单跳转发。 |
| `PairAnswer` | `from, to, session_id, reply` | 加入方回复，沿介绍人回传。 |
| `PairCommit` | `from, to, session_id` | 创建方已接受 REPLY，通知目标可以自动确认并连接；用于消除创建方尚未 Ready 的时序竞争。 |
| `PairReject`（可选） | `from, to, session_id, reason` | 目标拒绝、校验失败，或介绍人无路径时由介绍人代发。接收方按 `(channel_from, session_id)` 关联，不以 `from` 关联。 |
| `AddressReservation` | `state, inviter, assigned, nonce, roster, epoch, origin, ttl` | 配置阶段地址预留广播；只让成员/owner 跳过地址，不建立成员、不修改 roster、不转发数据。按 `(inviter, assigned, nonce)` 去重，忽略旧 epoch，`Released` 为墓碑；`ttl` 是跳数（默认 1），不是过期时间。 |
| `GoingAway` | `from, to, reason: shutdown｜disconnect`（票 040） | 发送方优雅离开本会话。只走直连已认证控制流：`is_forwardable() == false`、`session_id() == None`，不经介绍人转发、不承载业务数据。接收方校验 `channel_from == from`、`to == 本机`、发送方为已配置 peer/已知会话后，立即移除 link/控制通道/队列并置 `Closed`，记录 `remote_left`；不写配置/预留，不改 roster/信任。新代码缺少 `reason` 时按 `shutdown` 解码；旧代码收到该变体按 malformed 丢弃并计数。该消息仍可能丢失：票 045 起，若对端随后以应用关闭码 0 结束会话的 bootstrap QUIC，本端同样按优雅离开关闭会话并记录 `remote_left = remote_closed`（不进入重连）；关闭码无法区分 shutdown/disconnect，且 quinn 隐式关闭也用码 0，详见 §9.4；崩溃/拔网没有关闭帧，仍为 `Reconnecting`。 |

表中所有消息共享 §9.6.1 的信封；`msg_id` 的唯一性范围是发送方引擎实例，不是全局唯一，也不要求跨进程或跨重启可预测。接收方的去重只应把“同一实例、同一 `msg_id`”视为重放；新实例（重启）重置计数器是合法的。

#### 9.6.3 自动建链流程

1. 直连配对确认后，向所有已连接 peer 发送 `Roster`。
2. 对地址簿中尚未连接的 peer，按确定性规则发起：**虚拟 IP 较小的一方为创建方**，较大的一方等待，避免双向同时发起。
3. 创建方生成针对目标 IP 的 INVITE，通过能到达目标的已连接 peer（介绍人）发送 `PairOffer`。介绍人收到 `to != self` 的消息只做**单跳转发**，不再向外扩散。
4. 目标收到发给自己的 `PairOffer` 后校验字段，自动 `JoinInvite`，生成 `PairAnswer` 沿介绍人回传；创建方 `SubmitReply` 成功后发送 `PairCommit`，目标收到后才确认并连接，避免创建方尚未 Ready 的时序竞争。
5. **自动确认**：介绍配对不要求人工比较码，`PairAnswer`（创建方）与 `PairCommit`（目标）到达后直接 `Confirm { accept: true }`；日志/事件记录 `introducer`、`session_id`，并明确标注“信任介绍人”。

- 已连接、正在配对、或在地址簿中且状态满足的 peer 跳过；失败可重试，但必须设置上限/退避，避免风暴。介绍配对同样**没有应用层超时**：失败由控制消息（`PairReject`）或 SDK/连接错误驱动；失败时清理介绍会话、发出 `IntroductionFailed`、按次数退避，并在下一次 `Roster`/连接事件后允许重试；尝试次数只在发起介绍时计一次。
- 介绍人离线或目标不可达：记录事件，等待下一次 `Roster`/连接事件后重试；不允许数据中继，`NoDirectPath` 仍按 §10.1 失败。
- 控制消息不持久化 INVITE/REPLY；进程重启后按配置地址重新介绍/配对。
- 目标必须校验 `PairOffer` 的 `from`/`to`/`assigned` 与 INVITE、`roster` 自洽：roster 去重、同 /24、含创建方与自身、可被地址簿合并（最多 8 个 peer）；不要求目标已有对称的本地地址簿。校验通过后先只读校验合并可行性并开始 `JoinInvite`；**只有介绍配对成功建立认证连接后才合并并持久化 offered roster 并广播**，失败/拒绝不留下孤儿 peer 或临时预留。不符则拒绝并记录。

#### 9.6.4 信任边界（已知风险）

- 首次手工配对信任双方带外交换的 INVITE/REPLY（交换渠道必须可信、私密），不做人工比较码；介绍配对自动确认，安全性完全依赖介绍人。
- **介绍人可以冒充或替换成员**，因为它为双方提供配对文本与地址。只应在自己控制的介绍人网络中使用。
- 目标端校验只能防止字段自相矛盾，不能证明介绍人诚实。该风险写入 §16 与发布说明。

### 9.7 配置与连接分离、重新配对

- **配置阶段**：`config init` 与配置文件只描述本机地址和已知地址簿。加入方粘贴短入网凭证（`p2pjoin1:`）后写本机地址与 roster 去自身的 peer 表，并打印回执（`p2pack1:`）；该 peer 表只表示已知地址，**不表示已连接或已信任**。兼容路径 `config init --address ADDR` 只写地址与空 peer 表。它不连接、不配对、不建立信任、不修改其他节点配置、不提交全局地址。`reserve` 生成的预留写入 `reservations.toml` 并向已连接成员广播；`reserve ack` 只推进半确认状态，同样不创建成员。
- **提交阶段**：只有配对成功（认证连接建立）才写本地 peer 表、广播完整 roster、更新已连接节点。连接成功时该地址的预留（本机或远程）由 roster/peer 持久化替代并从 `reservations.toml` 删除。邀请取消、拒绝、Ctrl+C 或进程退出不产生任何全局成员关系；但 config 阶段预留的地址**不会**因这些事件自动回到可用池，只有显式 `reserve cancel`/删除或删除配置/预留文件才释放（票 030/033）。连接阶段 `invite` 不新建或改变预留。成员收到包含该地址的 roster 后删除对应远程预留并落盘。
- **持久化边界**：地址簿（虚拟 IP）与配置阶段预留跨进程保留；会话信任不跨进程持久化。重启后需要重新配对/信任，但沿用原地址与预留，不重新分配。owner 重启/重连后重新广播本地预留快照；成员重启从文件恢复并继续跳过。
- **重新配对已有成员（票 042）**：裸 `invite` 只列出可新连接的候选（未处于活动会话的本机活跃 `Acknowledged` 预留优先，其次 `Idle`/`Closed`/`Failed` 的已配置成员），始终要求显式选择；活动会话不是候选，须先用裸 `disconnect` 从活动会话列表中清理。`invite <已有IP>` 显式复用配置中的原地址，活动会话返回 `AlreadyConnected` 并提示精确的 `disconnect` 命令，不自动断开。两者都不分配新地址，可用于离线/全部重启后重入。全部节点退出后，2、3 可在没有 1 的情况下互相 `invite <已有IP>` + `join` 重组原网络；1 返回后可和任一成员重新配对，再由介绍补齐 full mesh。
- 首次成员关系仍由用户手工建立；此后已认证连接上的介绍配对可补全其余边（§9.6），介绍成功同样只在成功后提交 roster，失败不留下孤儿 peer 或临时预留。

## 10. 失败、诊断与安全

### 10.1 失败分类与退出码

| 类别 | 例子 | CLI 退出码 |
| --- | --- | --- |
| 成功 | 正常退出/命令成功 | 0 |
| 配置错误 | 子网非法、重复 IP、MTU 越界、地址耗尽、配置属主/路径错误 | 2 |
| TUN/权限/路由 | 缺 `CAP_NET_ADMIN`、接口占用、路由添加失败 | 3 |
| 无直连路径 | ICE 无候选、打洞失败 | 4 |
| 配对/认证失败 | 配对文本无效、会话不存在/未就绪、peer 已有活动会话、拒绝、介绍校验失败 | 5 |
| 会话/链路失败 | 重连耗尽、DATAGRAM 不支持 | 6 |
| 内部错误 | panic 捕获、IO 异常 | 7 |

- `run` 模式下单 peer 失败不改变进程退出码；致命错误（TUN 关闭）才退出。
- 子命令（`pair`/`status`）失败按上表返回。

### 10.2 日志与审计

- 结构化日志（`tracing`），字段：`peer`、`session_generation`、`event`、`category`、`duration_ms`。
- 默认脱敏：不打印公网 IP/端口、不打印配对文本；`--verbose` 才显示，且仍不打印密钥。
- 配对文本（INVITE/REPLY）绝不写入日志；配置文件只记录路径事件，不记录内容。
- 审计事件：配对开始/成功/失败、介绍的 started/succeeded/failed（事件与日志均含 `introducer`、`session_id`）、连接建立/断开、路由变更、致命错误。
- 不记录 IP 包内容。
- **正常传输拆除不产生 ERROR（票 048）**：SDK 的 UDP demux 在连接/进程正常停止时拆除，`quinn` 会把该 `io::Error` 以 `ERROR I/O error: UDP demultiplexer shut down` 透传；CLI 日志层只过滤这一条已知消息、且只在 ERROR 级别。真正的 TUN/传输错误仍按原级别输出；同一文本出现在其他级别时不过滤。

### 10.3 诊断

- `status` 展示：引擎状态、每 peer 状态、generation、RTT、发送/接收包与字节数、丢弃分类计数、有效 MTU。
- 复用 SDK 的 `TransportDiagnostic`/`ManagedLinkStatus`；p2p-net 只补 TUN、路由、队列、丢包统计。
- `doctor` 检查：`/dev/net/tun` 是否存在、`CAP_NET_ADMIN`、同名接口、配置校验、SDK DATAGRAM 支持（连接后）。
- `status --json` 输出稳定字段，供脚本/未来 GUI 使用。

### 10.4 安全姿态

- 手工配对即信任（本会话）；安全性来自带外 INVITE/REPLY 交换渠道的可信与私密，本地比较码只做 SDK 自动确认。介绍配对自动确认，信任来源是介绍人，边界见 §9.6.4。
- 数据只走 SDK 认证的直连 QUIC；任何中继/代理路径都视为错误并报 `NoDirectPath`。介绍控制流不得承载业务数据。
- 无监听的公网控制端口；控制面仅本机 Unix socket（0600，同用户）。socket 所在目录按 §11 的回退顺序解析（`$XDG_RUNTIME_DIR` → root 的 `/run` → 已存在且属于当前用户的 `/run/user/<uid>` → `$TMPDIR`（或 `/tmp`）下的 `p2p-net-<uid>`），并校验目录属于当前 euid。
- **同一控制 socket 只有一个引擎**：绑定前先取得同目录 `control.lock` 上的排他 `flock` 并连接探测现有 socket；已有活引擎时第二个 `run` 被拒绝（退出码 3），不会删除或夺走原 socket。socket guard 记录自己绑定 socket 的 `(device, inode)`（并用硬链接钉住 inode 防止复用），退出时只删除自己创建的那个 socket。控制服务器的 `accept()` 遇到 `EINTR`/瞬时错误会重试，不退出服务循环。
- 不实现自定义加密；不导出 SDK 会话密钥；不公开 `Endpoint`。
- 内层源地址欺骗由“已认证 peer”边界承担：一个 peer 可以伪造其虚拟子网内的源 IP，这是 L3 隧道的固有信任模型，v0.1 明确接受并在文档声明。

### 10.5 崩溃与清理

- 所有资源用 guard 管理；panic 时 best-effort 清理。
- 清理失败要记录并给出人工命令；不得静默留下路由或 sysctl 修改。
- 崩溃后重启不自动接管同名接口。

## 11. CLI（v0.1）

二进制名 `p2p-net`。**配置先行、单层交互**：普通用户先运行 `p2p-net config init`（唯一的角色选择点），再运行 `sudo p2p-net` 启动引擎。配置只登记本机地址与已知地址簿；启动只进入命令菜单，不自动分配地址或生成 INVITE；邀请/加入在菜单中显式执行。子命令：

```text
p2p-net [--config PATH]
p2p-net config init [--config PATH] [--address ADDR]
p2p-net config path [--config PATH]
p2p-net config show [--config PATH]
p2p-net config check [--config PATH]
p2p-net config set-address ADDR [--config PATH]
p2p-net run [--config PATH] [--tun-name NAME] [--mtu N] [--dry-run]
p2p-net pair <PEER_IP|名称> --create
p2p-net pair <PEER_IP|名称> --join <INVITE>
p2p-net pair <PEER_IP|名称> --reply <REPLY>
p2p-net pair <PEER_IP|名称> --confirm | --reject
p2p-net reserve
p2p-net reserve new
p2p-net reserve ack [<RECEIPT>]
p2p-net reserve list
p2p-net reserve cancel <PEER_IP>
p2p-net reserve forget <INVITER_IP> <PEER_IP> [--yes]
p2p-net peers [rename <PEER_IP|名称> <新名称> | rename <PEER_IP|名称> --clear]
p2p-net status [--json]
p2p-net disconnect <PEER_IP|名称> | --all
p2p-net doctor [--config PATH]
```

- 脚本 `pair <PEER_IP|名称> --create` 只用于已有配置 peer 的重新配对；为新成员分配地址请使用 config 阶段 `reserve`，连接阶段 `invite`/`invite <IP|名称>` 只复用配置地址或活跃预留。裸 `invite` 优先复用地址未处于活动会话的本机活跃 `Acknowledged` 预留，没有可用预留时才列出 `Idle`/`Closed`/`Failed` 的已配置成员；**始终**要求显式选择（即使只有一个候选），活动会话不在候选内，始终不分配新地址（票 038/042）。未配置/未预留的显式地址返回配置类错误（退出码 2）。
- 名称寻址（票 041）：`pair`/`disconnect` 及菜单 `invite`/`disconnect` 的目标可以是虚拟 IP 或本机唯一显示名。解析先按 `VirtualIp`，失败再在**引擎实时 `QueryStatus` 快照**的 `display_name` 中精确保匹配（trim 后）；不得使用 CLI 启动时的旧 `NetworkConfig`。零匹配提示用 `peers` 查看名称，多个同名列出全部匹配 IP 并要求改用 IP，绝不静默选第一个。发给 actor 的仍是虚拟 IP，actor 继续做最终校验。`reserve cancel`/`reserve forget` 只接受预留地址，不支持名称。
- `peers rename <PEER_IP|名称> <新名称>` / `peers rename <PEER_IP|名称> --clear`：仅已配置 peer；经 `sys::sanitize_display_name` 净化（trim、拒绝空/控制字符、截断 64 字符）并拒绝 IP 形名称；原子写回 `config.toml` 的 `[[peers]] label`（0600、属主规则同配置），写盘失败报错且内存不变。名称只在本机显示和输入寻址，允许重名；不广播、不改变对端视图，也不进入凭证/INVITE/REPLY 或信任/路由/地址/成员判定。`--clear` 后对端下一次 roster 可能重新填入 hostname。
- `reserve` 系列是**配置阶段地址预留**，不是连接阶段的 SDK `invite`：裸 `reserve` 在**没有活跃本地预留**时分配地址、生成短 `p2pjoin1:` 凭证、写盘并广播，只打印凭证与加入方步骤；已有活跃本地预留时不静默再分配，而是列出并提示 `reserve list`/`reserve ack`/`reserve cancel <IP>`/显式 `reserve new`。`reserve new` 显式为另一个加入方新建；`reserve ack [<RECEIPT>]` 交互粘贴或内联粘贴 `p2pack1:` 回执（内联保留原始大小写），引擎模式下确认成功后**直接生成并以分隔标题打印该预留地址的连接 INVITE**（票 037），不再要求单独执行 `invite`；`reserve list` 列出本机/远程活跃预留；`reserve cancel` 显式释放；`reserve forget` 在本机删除孤儿远程预留（需确认，`--yes` 跳过，不广播）。无引擎的配置管理模式中，**初始 `.1` 且 peer 表为空**可直接离线执行 `reserve`/`reserve new`/`reserve ack`/`reserve list`（写入并标记 `pending_broadcast`，不需要 root；启动引擎后补播）；离线 `reserve ack` 不生成连接 INVITE，只提示启动引擎后用 `invite <IP>`。`reserve cancel`/`forget` 以及已有 peer 后的 `reserve`/`reserve ack` 需要运行中的引擎并完成 roster 与预留快照同步。交互菜单另提供 `wizard`（邀请新成员）向导，串联 `reserve` → 回执 → `reserve ack` → 连接 INVITE，每步可取消，多个预留必须显式选择。

#### 11.1 首次使用顺序

1. 普通用户运行 `p2p-net config init [--config PATH]`，在**唯一**的角色选择点选择邀请方或加入方；不需要 root：
   ```text
   1) 邀请方：创建网络并邀请其他机器（本机 10.77.0.1）
   2) 加入方：接受邀请（粘贴邀请方给你的入网凭证）
   ```
   - 邀请方：只写本机 `10.77.0.1` 与空 peer 表。
   - 加入方：粘贴以 `p2pjoin1:` 开头的短入网凭证；校验后把分配地址写为本机地址、roster 去自身写为 peer 表，并打印 `p2pack1:` 回执。**不需要输入或记忆 IP**。`--address ADDR` 可跳过交互直接登记加入方地址（空 peer 表，脚本兼容）。
2. 运行 `sudo p2p-net [--config PATH]` 启动引擎并**直接进入命令菜单**。启动不分配地址、不打印 INVITE，也不再询问角色。
3. 配置阶段：邀请方在菜单或脚本执行 `reserve`，生成短入网凭证并广播 `Offered`；加入方 `config init` 选 2 粘贴凭证，把回执发回；邀请方 `reserve ack` 粘贴回执。**引擎模式下 `reserve ack` 成功后会直接打印该预留地址的连接 INVITE**（票 037，以分隔标题标明连接阶段，不重新分配地址）；也可稍后用 `invite <预留地址>`（或裸 `invite`：优先复用未处于活动会话的本机活跃半确认预留，没有可用预留时列出可新连接的已配置成员，并始终要求显式选择）重新生成。**初始 `.1` 且尚无 peer 时**，也可在普通用户的配置管理模式（无引擎、无 root）直接执行 `reserve`/`reserve ack`：写入 `reservations.toml` 并标记待广播，不广播；随后启动引擎时补播。离线 `reserve ack` 不生成连接 INVITE，启动引擎后用 `invite <IP>` 获取。已有 peer 的节点必须先启动引擎并完成 roster 与预留快照同步，再在引擎内分配。加入方用 `join` 粘贴一次 INVITE，始终使用本机已配置地址。首次手工配对无需比较码：拿到 REPLY 后自动确认并连接；等待没有超时，可随时回车取消。交互菜单的 `wizard`（邀请新成员）向导可把上述配置与连接步骤串起来，多个预留时必须显式选择。
4. 已有配置：直接进入命令菜单。
5. `sudo p2p-net` 发现没有**调用者**配置时，只打印“先用普通用户运行 `p2p-net config init`，再运行 `sudo p2p-net`”并退出；**绝不**生成 root 配置或 `/etc` 配置，也不进入角色选择。

#### 11.2 配置命令

- `config init [--config PATH] [--address ADDR]`：普通用户可运行；按角色生成**单个** `config.toml`（0600，新建目录 0700，属主为当前用户；`sudo` 场景下写回时归 `SUDO_UID:SUDO_GID`）。加入方交互路径粘贴短入网凭证（`p2pjoin1:`），写入分配地址与 roster 去自身的 peer 表并打印 `p2pack1:` 回执；无效凭证重新提示，空行/EOF/`q` 取消且不写文件。`--address ADDR` 是脚本兼容路径，只写地址与空 peer 表。`--config` 可指向目录，此时写入 `<目录>/config.toml` 并打印最终文件路径；目录规范化时额外打印 `配置目录: … → 配置文件: …`。目录内已有 `config.toml` 仍拒绝静默覆盖。不写任何 `pending-*` 文件；没有 `--pending` 参数。下一步命令使用当前可执行文件与最终配置文件绝对路径；来源不是默认 XDG 路径（显式 `--config`、`P2P_NET_CONFIG`、自定义 `XDG_CONFIG_HOME`）时一律打印 `sudo <当前可执行文件> --config <配置文件>`。
- `config set-address ADDR [--config PATH]`：仅在 peer 表为空、尚未加入时纠正本机地址；已有 peer 时拒绝并说明已经加入。地址校验同加入方（`.2`–`.254`）。
- `config path [--config PATH]`：分别打印配置目录、配置文件的绝对路径与来源（env / 显式 `--config` / sudo 调用者 / 当前用户）；迁移时只需移动 `config.toml`。
- `config show [--config PATH]`：打印配置内容；**不显示 INVITE/REPLY**。
- `config check [--config PATH]`：只做解析与校验，不启动引擎。
- 交互模式启动时始终打印配置目录与配置文件（含来源）。

#### 11.3 引擎与控制 socket

- `run` 前台运行，创建 TUN 与本地控制 socket；`--dry-run` 只做配置/权限检查，不建 TUN。控制 socket 目录解析顺序：非空 `$XDG_RUNTIME_DIR` → `euid == 0` 时的 `/run` → 已存在且属于当前用户的 `/run/user/<uid>` → `$TMPDIR`（未设置时为 `/tmp`）下的 `p2p-net-<uid>`。已存在的候选目录必须属于当前 euid（缺失目录由程序创建）；socket 为 0600，目录为 0700。`run`、`pair`、`status`、`disconnect`、`doctor` 共用同一解析。
- 其余子命令通过本地 Unix socket 控制已运行的 `run`；socket 不存在时报“先运行 p2p-net run”（退出码 3）。
- `status` 快照包含 `config_path`（引擎实际加载的配置绝对路径；无写路径时省略，兼容旧输出）。附着已有引擎时，CLI 将它与本次请求的路径规范化后比较；不一致时明确警告两个路径并禁用 `invite`/`join`，不得用请求配置做地址预检而混用引擎的地址簿。
- `pair` 的交互文本只打印一次；支持从 stdin 读取，避免进入 shell 历史。
- `status` 默认人类可读，`--json` 输出事件/状态快照；介绍建立的 peer 标注介绍人，手工配对标注 manual。`peers`/`status` 在已知显示名时渲染为 `10.77.0.2 (fedora-vm)`，并始终保留虚拟 IP；没有名称时只显示 IP。`StatusSnapshot::PeerStatus` 的 `display_name` 为可选字段，旧 JSON（无该字段）仍可反序列化。名称仅用于本机展示与命令输入寻址（`invite`/`disconnect`/`pair` 先 IP 后名称，名称取自引擎实时快照），断言/路由/信任逻辑不得依赖它；改名用 `peers rename`，只写本机 `[[peers]] label`，不广播（票 039/041）。
- 本地 socket 不是网络服务：不监听 TCP、不跨用户、不转发业务数据。
- 无子命令运行 `p2p-net` 进入交互模式（面向日常使用）；上面的子命令仍供脚本使用，行为不变：
  - 控制 socket 已可达：附着到已运行的 `run`，不重复启动引擎；直接进入命令菜单。
  - 控制 socket 不可达且 `euid == 0`：有调用者配置时以 `p2p-net run --config <path>` 启动引擎，子进程 stdout/stderr 追加到运行时目录下的 `p2p-net/interactive.log`（0600），等待控制 socket 就绪；子进程提前退出或等待超时时打印日志尾部并返回失败。启动成功后直接进入命令菜单。
  - 控制 socket 不可达且非 root：不因 `XDG_RUNTIME_DIR`/无法创建 TUN 直接退出；进入配置管理（至少 `config path/show/init`、`doctor`、`help`、`quit`），需要引擎的操作提示使用 `sudo p2p-net`。

#### 11.4 命令菜单

- 命令：`status`、`peers`（含 `peers rename`）、`invite`、`join`、`wizard`（`邀请新成员`）、`reserve`、`disconnect`、`doctor`、`config`、`help`、`quit`。
- `peers` 形式：裸 `peers` 列出地址簿与会话；`peers rename <IP|名称> <新名称>` 设置本机显示名，`peers rename <IP|名称> --clear` 清除。目标可用虚拟 IP 或本机唯一显示名（按引擎实时快照解析），名称本地持久化、允许重名、不是身份，不广播也不改变对端视图；空/控制字符/IP 形名称拒绝，超长截断。`peers --help`/菜单帮助列出该形式。
- `reserve` 子形式：`reserve`（无活跃本地预留时生成凭证；有则列出并拒绝再分配）、`reserve new`（显式为另一个加入方新建）、`reserve ack`（交互粘贴回执）、`reserve ack <回执>`（内联粘贴，保留回执原始大小写）、`reserve list`（列出本机/远程活跃预留及状态）、`reserve cancel <IP>`（显式释放）、`reserve forget <邀请方> <IP> [--yes]`（确认后仅删除本机远程孤儿预留，`--yes` 跳过确认）。帮助逐条列出上述形式，不使用含糊的 `[ack|cancel|forget]`。
- 配置管理模式头部/帮助直接显示 `path | show | init | set-address <ADDR> | doctor | help | quit`，同时保留 `config path/show/init/set-address` 别名；引擎模式也接受 `path`/`show` 直观别名。粘贴以 `p2pack1:` 开头的回执时提示 `reserve ack <回执>`，粘贴 `p2pjoin1:` 凭证时提示运行 `config init` 并选择加入方，输入裸 `ack` 时提示 `reserve ack`；完整凭证/回执仍脱敏。
- 分阶段文案：`invite`/`join` 只输出连接阶段内容，不出现短凭证、`config init`、`reserve`；`reserve`/`config init` 只输出配置阶段内容，不出现 `invite`/`join`/连接 INVITE。**唯一例外**：无引擎的 config 模式 `reserve ack` 无法生成 SDK INVITE，必须提示后续步骤，允许在配置阶段结果之后以明确分隔的“下一步（启动引擎后，连接阶段）”行指向 `invite <IP>`；该行不得包含连接 INVITE 文本、短凭证、回执，也不得声称已连接或已配对。引擎模式 `reserve ack` 成功后的连接阶段 INVITE 仍必须与配置阶段结果明确分隔。
- 启动时打印一次完整命令菜单；之后提示符为 `p2p-net> `，不再重复打印整屏；`help` 重新打印。
- 不再显示数字选择；数字不作为主界面（解析层可保留兼容别名或直接拒绝，以实现为准）。
- `invite` 说明为“连接阶段生成邀请（候选列表 + 显式选择，不分配）”：`invite <IP|名称>` 只对已有配置 peer 或本机活跃预留（`Offered`/`Acknowledged`）复用地址；名称为本机唯一显示名，按引擎实时快照解析（票 041）；目标已有活动会话时 actor 返回 `AlreadyConnected`，CLI 提示精确的 `disconnect <IP>`（有名称时同时给出 `disconnect <名称>`），但**不自动断开**。裸 `invite` 通过只读 `QueryInviteCandidates` 取得候选：优先地址未处于活动会话的本机活跃 `Acknowledged` 预留（有则绝不混入已配置 peer），没有可用预留时才列出 `Idle`/`Closed`/`Failed` 的已配置成员；**始终**编号列出地址、显示名（来自 `PeerConfig.label`，为空时只显示 IP）与类型/状态并要求显式选择，即使只有一个候选也不自动复用、不设默认，空行取消且不建会话。`Pairing`/`Connecting`/`Connected`/`Reconnecting` 不在候选内；全部目标都在活动会话时提示先裸 `disconnect`，若目标全部在 `Pairing`（裸 `disconnect` 不列出配对中的 peer），提示用显式 `invite <IP>` 重新发起并替换进行中的配对，或等待配对结束；不得把活动 peer 当作“重新邀请”候选。选择后打印“已选择 `<IP> (<名称>)`，复用该地址（半确认预留/已配置成员）”，最终以 `Pair { peer, CreateInvite }` 交 actor 复核，不使用 CLI 快照直接建会话，也绝不分配新地址。输出只含连接阶段可复制粘贴的 INVITE 文本与一句“让对方 `join`”，不打印 `已分配地址`/`给你的地址`/`已用`，不出现 config 阶段内容。配置阶段的短入网凭证由 `reserve` 生成，不在菜单 `invite` 中输出。`status`/`peers` 把已持久化 peer、本机半预留/半确认、远程半预留/半确认分开展示，后两者标注“未上线”，写盘失败标注“未持久化”；已连接但地址簿写盘失败的 peer 另列“已连接但未持久化”，不得隐藏。预留文件损坏时 `status` 显示错误并说明新地址分配已被阻止。
- `disconnect` 说明（票 042）：`disconnect <IP|名称>` 关闭一个 peer（名称为本机唯一显示名，按引擎实时快照解析）；裸 `disconnect` 读取引擎实时快照，**只列出当前可断开的活动会话**（`Connecting`/`Connected`/`Reconnecting`/`Failed`），统一显示“序号 + IP + 名称 + 状态”，即使只有一个也要求显式序号；空行取消、`0`/越界/非数字不断开任何会话，零个活动会话报告“当前没有可断开的活动会话”（不提示 `config init`）；`disconnect --all` 关闭全部会话但保留 TUN。列表中的 IP 始终保留。已连接但地址簿写盘失败的 peer（`StatusSnapshot::unpersisted_peers`）同样是活动会话，必须列入裸 `disconnect` 列表并标注“已连接但未持久化”，不得隐藏。
- `join` 说明为“加入网络（连接阶段，粘贴 INVITE）”：配置阶段已在 `config init` 用短入网凭证完成；这里粘贴一次 INVITE，使用 v2 信封，但**不从中改号**：校验邀请方 `ip` 与已知 peer/地址簿一致、roster 含邀请方与本机后显示 REPLY，随后自动确认并连接（不显示/不要求 `[y/N]` 比较码），连接前打印安全提示。本机 peer 表非空时邀请方必须已在表中；peer 表为空时只有 legacy 规则派生的本机地址被接受，否则返回可操作错误，要求先用 `config init` 粘贴 `p2pjoin1:` 短入网凭证（或使用与 legacy 规则一致的旧版 INVITE），不接受仅用 `--address` 登记地址后直接 join 任意邀请方。旧版 `assigned_ip` 不匹配时提示邀请方用同一预留地址重新 `invite`，不提示改本机地址或 `config set-address`。**只有自动确认、连接成功且地址簿写盘成功后**才提示“地址簿已从 INVITE 导入”；写盘失败时不提示。`join` 不输出 config 凭证/回执/`config init` 等内容。
- **优雅离开文案（票 040）**：对端发来 `GoingAway` 后，本端立即关闭该会话并停止重连（核心行为，不依赖 UI）。前台 `run` 的事件流立即打印 `peer <IP>: 对端已离线，会话已自动关闭（可直接 invite 重新配对）`（`shutdown`）或 `peer <IP>: 对端已断开本连接，会话已自动关闭（可直接 invite 重新配对）`（`disconnect`），不能只显示笼统的“已关闭”。交互菜单不订阅事件流，在下一次 `status`/`peers`/空行刷新时反映自动关闭后的离线状态。`peers`/`status` 仍保留 `peer <IP> (<显示名>)`，状态行分别为“已配置、当前未连接（对端已离线，可 invite 重新配对）”与“已配置、当前未连接（对端已断开本连接，可 invite 重新配对）”。本地 `disconnect`、新配对开始或重连成功清除该标记。
- 升级兼容：新 CLI 的裸 `invite` 先使用只读 `Command::QueryInviteCandidates` 获取候选，再以 `Command::Pair { action: CreateInvite }` 启动；旧引擎不认识候选查询命令。升级后必须先停止旧引擎（`quit` 不会停止附着的引擎，需要另行结束其进程）再启动新引擎；不承诺新 CLI 与旧引擎跨版本互通。`Command::CreateNewInvite` 保留兼容，仍由 actor 按两级候选规则解析（旧客户端可覆盖进行中的 `Pairing`；新 CLI 不使用）。
- UI 统一称呼为**邀请方**与**加入方**。
- `config` 显示路径/来源/内容入口（调用 11.2）。
- 菜单动作失败打印错误后继续，不因一次无效 INVITE/REPLY 退出会话或停止引擎；配对复用控制 socket 上的同一 `Command::Pair` 流程，不复制 SDK 调用。
- 退出时仅当引擎由本次交互进程拉起才询问是否停止（发送 `SIGTERM`）；附着的引擎保持运行。`quit`/`Ctrl+C`/`SIGINT`/`SIGTERM` 只停止本进程拉起的引擎并走清理路径，避免留下引擎或 TUN。
- 手写配置与 `run --config` 仍受支持；配置路径见 §8.2。

## 12. 测试矩阵

### 12.1 自动化（CI，Linux x86_64）

| 层 | 内容 |
| --- | --- |
| 单元 | 配置校验、虚拟 IP 解析、状态机迁移、队列丢弃策略、MTU 计算、错误映射；顺序地址分配（`reserve` 的 `.2/.3/.4`、离线保留、不复用空洞、`.254` 后耗尽报错）；actor/config 单写路径分配（配对取消/失败不释放预留、确认后才持久化、`status` 分离预留与已持久化 peer）；新地址分配要求已连接且有已合并 roster；连接阶段裸 `invite` 优先复用地址未处于活动会话的本机活跃 `Acknowledged` 预留（不混入已配置 peer）、无可用预留时使用 `Idle`/`Closed`/`Failed` 的已配置成员、单候选也要求显式选择、空行取消不建会话、活动会话排除、全活动错误提示先 `disconnect`、只读候选查询不写配置/预留、不分配 `.4`；显式 `invite <IP>` 接受配置 peer/活跃预留并拒绝未配置地址，活动会话返回 `AlreadyConnected`；裸 `disconnect` 活动列表含 `Connecting`/`Connected`/`Reconnecting`/`Failed`、排除 `Idle`/`Closed`/`Pairing`、单会话仍需选择、空行/非法序号不断开、零活动会话提示正确；peer 上限返回配置类错误；新 INVITE 信封不含 `assigned_ip`、roster 含邀请方与本机、legacy 完整 IP/旧 `assigned_ip` 兼容；legacy `join` 地址匹配成功/不匹配提示邀请方重新 `invite`；地址簿合并/去重/上限；短入网凭证/回执往返、末段编码、roster 去重、版本/网络/子网/重复地址/nonce 拒绝与错误不回显全文；`config init` 凭证重试与 EOF/`q` 取消、写入分配地址与 roster、打印回执；`config init --address` 的 `.2`–`.254` 校验与 `config set-address`；未知命令与错误不回显凭证/INVITE；`disconnect` 拒绝序号 0/越界；`--config`/`P2P_NET_CONFIG` 启动指引使用当前可执行文件与最终配置路径；任意已同步节点邀请前置条件；配对成功才持久化/取消不写；手工配对无应用层超时；信封/对端错误的 REPLY 可重试，SDK 拒绝 REPLY 后必须重新生成 INVITE；介绍配对失败不残留 roster；配置路径优先级、`SUDO_UID` 映射、0600/0700 与属主、原子写入/符号链接拒绝；命令解析与默认启动只进菜单；peer 显示名交换/净化/持久化、不覆盖手写 label、重名与旧控制消息/旧快照兼容（票 039） |
| 组件 | `MockLink` 双向回环：TUN 读写泵、peer 路由、断链/重连 generation 重置；介绍控制帧编解码、64 KiB 上限、坏帧不影响数据面、去重、确定性发起方、单跳转发、目标字段校验；介绍人数据面收发包计数为 0 |
| 内核 TUN | 无特权 user+network namespace（测试自动 `unshare -Urn` 重入，需 `unshare`/`ip`）：地址、MTU、子网路由、读写 IP 包、退出无残留 |
| 集成（命名空间/loopback） | 两个 netns（PID 方式，不依赖 `ip netns`）+ veth + 两个 TUN：真实 SDK 配对后 ping、TCP、UDP、超大包丢弃、路由清理；三节点模拟或 QUIC loopback：A-B、A-C 直连后 B-C 自动建链，A 不转发数据 |
| 静态 | `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings` |
| 契约 | 断言 SDK `ManagedAuthenticatedLink::max_datagram_size()` 为 `Some`（SDK 升级后防静默失效） |

- 三节点模拟/loopback 只证明控制流与自动建链逻辑，不冒充真实三机；真实三机由 §12.2 与票 015 执行。
- 地址耗尽（`.2`–`.254` 的 253 个可加入地址用尽）在自动化中用缩小上限或直接构造地址簿验证，不要求真实耗尽网络。

- 无特权 netns 由测试自身创建：外层 `unshare -Urn --map-root-user` 重入测试二进制；两 netns 用子进程 `unshare -n` + `ip link set … netns <pid>` 建立（已验证内核 5.4 可行），不依赖 `ip netns add`（需要初始 userns 的 mount 权限）。
- 若 `unshare`/`ip` 缺失或内核禁止 user namespace，测试必须显式 skip 并打印原因，不得伪装通过。
- `CAP_NET_ADMIN` 只用于测试内的临时 namespace；生产运行仍按 §7.2 要求。
- 真实网络测试无法在 CI 完成，只能手工记录。
- 上表是 v0.1 Linux 自动化门禁。v0.2 的 Windows 自动化门禁（MSVC 构建、管道/互斥量、NSIS smoke）见 §18.11；Linux CI、netns、loopback 不能作为 Windows 验收证据。

### 12.2 手工验收（v0.1 Gate）

两台独立 Linux x86_64：

1. LAN 直连配对 → 双向 ping → TCP（iperf3）→ UDP。
2. 至少一种 NAT（家庭路由）下配对成功。
3. 防火墙阻断时 `NoDirectPath`，无中继回退。
4. 拔网/切网后进入 `Reconnecting`，恢复后 `Connected`；失败时明确 `Failed`。非优雅断链（拔网/崩溃）由 QUIC idle timeout 检测，当前约 30 s；优雅 `quit`/`disconnect` 仍在秒级自动离线。
5. 发送大于有效 MTU 的包：被丢弃/ICMP 处理，不崩溃、不黑洞。
6. 默认路由与 DNS 未变；退出后 `ip link`/`ip route` 无残留。
7. 同时 3 台 full mesh 互通：A-B、A-C 手工配对后，B-C 由介绍配对自动建链并 `ping` 通；断开 A 后 B-C 数据仍直连可用。
8. 配置先行：普通用户 `p2p-net config init` 只生成 0600 `config.toml`（无 `pending-*`）；`sudo p2p-net` 打印“配置: <路径>（sudo 调用者）”并直接进入菜单，不生成 INVITE、不分配地址，不写 `/etc` 或 root 配置；无配置时只打印引导。
9. 顺序地址与任意邀请方：A（`.1`）连续邀请得到 `.2/.3/.4` 并持久化；B 同步地址簿后邀请 C 得到下一个地址；某地址离线后新邀请取当前最大 `+1`，离线节点用自己的配置重启仍是原地址；2/3 可在 1 离线时用 `invite <已有IP>` 重新配对。

记录：日期、内核、网络类型、命令、脱敏日志、结果；写入 `docs/STATUS.md`。未执行项不得勾选。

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

### rc.3：单层交互、XDG 配置、顺序地址、peer 介绍

- 配置先行：`config init|path|show`、XDG/`SUDO_UID` 路径、0600/0700 与属主；删除 `/etc` 默认。（rc.3 的一次性待办已在 rc.5/票 026 移除。）
- 单层交互：`config init` 唯一角色选择；命令式菜单启动打印一次。（rc.5 起启动只进菜单，不再自动消费待办或生成 INVITE。）
- 顺序地址：config 阶段 `reserve` 按地址簿分配 `.2/.3…`、永不复用、`.254` 后耗尽报错；连接阶段 `invite` 只复用地址（票 034）。INVITE v2 新编码为 `{sdk, ip, roster}`（不含 `assigned_ip`），旧 `{sdk, ip, assigned_ip?, roster?}` 与 legacy 仅解码兼容；运行时新增 peer 与配置写回。
- peer 介绍：已认证控制流上的 `Roster/PairOffer/PairAnswer`、确定性发起、单跳转发、自动确认、信任介绍人边界；介绍人不转发数据。
- 验收（自动）：§12.1 新增单元/组件/三节点模拟全部通过；2 节点流程不回归。
- 验收（手工）：§12.2 第 7–9 项及真实三机介绍建链归票 015；未执行前标注【未验证】。

### rc.5：配置与连接分离、地址生命周期

- 移除全部 `pending-*` 与一次性待办；`config init` 只写 `config.toml`，默认启动只进菜单。
- 配置只登记本机地址与已知地址簿；加入方只输入地址，菜单 `join` 粘贴一次 INVITE；`config init --address` / `config set-address`。
- 任意已同步节点可邀请并分配连续地址；`invite <IP>` 复用原地址；INVITE 地址段改为末段编码并保留 legacy 完整 IP。
- 只有配对成功才写 peer 表并广播 roster；取消/失败/重启不提交（详细生命周期归票 027）。
- 验收（自动）：§12.1 对应单元/集成测试；`cargo fmt/clippy/test` 全绿。

## 14. 版本路线（非 v0.1 交付物）

- **v0.1：Linux x86_64 CLI（已发布）**。继续维护，不改变既有行为。
- **v0.2：Windows 10/11 x86_64 GUI（已发布 `v0.2.0`）**。Tauri 2 Web 前端 + 普通权限 GUI + 按需 UAC 的 `net-engine.exe` 提权 sidecar + Wintun。详见 §18。
- **v0.3：Android 自有 App（规格已定，未实现，未真机验证）**。Tauri 2.13 移动端复用 `gui/src` + Kotlin `VpnService`（`specialUse` 前台服务）+ 进程内 Rust `net-core` 经 JNI；`VpnService.establish()` 提供 TUN fd；无 root、无 Termux TUN。详见 §19。
- **桌面 TUI**：仍后置，不排入 v0.2/v0.3 的交付承诺。
- macOS、持久身份、IPv6、9 台以上规模：各自另行决策，不属于本规格。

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
| 多节点 full mesh 的配对成本与并发稳定性 | 【未验证】；rc.3 加入介绍配对 | 3–5 节点实测；8 节点仅做配置上限，不承诺体验 |
| 介绍配对“信任介绍人” | 已知且接受的安全边界 | 介绍人可冒充/替换成员；只在自己控制的介绍人网络使用；首次关系仍由用户带外交换 INVITE/REPLY |
| 介绍环路、重复消息与重试风暴 | 设计约束 | `(from,msg_id)` 去重、按 `session_id` 关联、虚拟 IP 小者确定性发起、单跳转发、重试退避；§12.1 组件测试 |
| 介绍人离线或目标不可达 | 设计降级 | 记录并等待下一次 `Roster`/连接事件重试；不中继数据；`NoDirectPath` 仍失败 |
| 地址永不复用导致耗尽 | 已持久化地址永不复用；未确认邀请的临时预留只在显式取消/删除时回收，不自动过期；`.1` 固定为初始创建者；`.2`–`.254` 共 253 个可加入地址；地址簿含自身最多 254 个（`.1`–`.254`） | 目标 2–5 台、硬上限 8 peer；`.254` 后明确报错；§12.1 单元测试 |
| 临时预留地址的生命周期 | 【已验证】actor 单写路径分配；rc.6 起预留持久化到 `reservations.toml`（`Offered`/`Acknowledged`/`Released`）；配对取消/失败/连接失败/引擎退出不释放，只有显式 `reserve cancel`/删除或删除配置/预留文件才释放 | 创建→取消配对后地址仍被跳过；显式释放后才可再次分配；重启后仍跳过；`status` 分离预留与已持久化 peer；SPEC §8.1/§9.7；§12.1 单元测试 |
| 预留广播与网络分区 | 设计约束 | owner 先写盘再广播；成员先落盘再使用；roster 同步时交换快照；`Released` 墓碑；确定性 `(inviter_ip, nonce, epoch)` 冲突裁决。**不声称分区强一致**：分区期间新建的预留，其他节点收到广播前仍可能不知道 | 写盘后崩溃/重启重新广播；A 下线 B 在线/重启仍跳过；旧 Offered 不覆盖 Acknowledged；Released 不被旧广播复活；并发同址冲突双方明确报错并释放败方；§12.1 单元测试 |
| 预留文件损坏/写盘失败 | 失败关闭 | 损坏/不可读时阻止新地址分配直到修复或删除；owner 写盘失败不广播/不打印可用凭证；成员写盘失败仍内存跳过但报错并标“未持久化” | 损坏文件启动后 `reserve`/`invite` 返回配置错误；写盘失败注入测试；§8.1/§11.4 |
| 初始 `.1` 离线生成凭证（config 模式） | 【已验证】单元测试（票 035） | 仅初始 `.1` 且 peer 表为空可离线 `reserve`/`reserve ack`；写入 `Offered`/`Acknowledged` 并标记 `pending_broadcast`，不广播、无需 root；引擎启动或控制流连接后补播并清标记；其他节点/已有 peer 拒绝；待广播冲突失败关闭并要求显式 `reserve cancel` | §12.1 单元测试；真实双机验收归票 015 |
| 手工配对/连接无应用层超时 | 【已验证】actor 无 pairing deadline；SDK 内部超时保留 | 等待数分钟后 REPLY 仍被同一会话接受；无 `no pairing in progress`；§12.1 可控时间测试 |
| 任意节点邀请使用过期地址簿 | 设计约束 | 已有 peer 的节点必须完成一次连接与 roster 同步才能分配新地址；§12.1 单元测试 |
| 配置与连接混淆 | 设计约束 | `config init` 用短入网凭证登记本机地址与已知 roster，不连接、不信任；连接成功后才提交成员关系；§9.7、§12.2 |
| 配置阶段短凭证与回执 | 设计约束 | `p2pjoin1:`/`p2pack1:` 只含末段地址、roster、nonce，不含 SDK INVITE/证书/候选/过期；错误与未知命令不回显全文；§8.1/§9.1/§9.7/§11；§12.1 单元与 CLI 集成测试 |
| INVITE 末段编码与 legacy 兼容 | 设计约束 | 固定 `10.77.0` 前缀补全；接受数字、`.n` 与完整 IP；legacy 仅解码，`join` 要求本机已配置地址符合旧推导，匹配才继续、不匹配报错；§12.1 往返与 join 测试 |
| 配置属主/权限（`sudo` 调用者） | 设计约束 | `SUDO_UID` 映射、0600/0700、`chown` 调用者、路径来源展示；§12.1 与 §12.2 验证 |
| 真机 TUN 创建与 rp_filter 行为 | 【未验证】宿主无 root，仅有无特权 userns | M1 用无特权 netns 覆盖；真实宿主（capability）仍待手工验收 |
| Windows v0.2 GUI（Wintun/UAC/IPC/打包） | 【已验证】维护者 2026-12-07 确认 Windows 10/11 均可用；逐文件证据见 `docs/STATUS.md` | §18.11 的 Win10/11 x64 ↔ Linux v0.1.0 真机清单；CI/netns/loopback 不替代 |
| Android VpnService/JNI 性能与后台存活 | 【未验证】 | §19 已定规格；实现票 065–073 与 Android 17 真机验收覆盖；未通过前不宣称可用 |

## 17. 交付约定

- 分支：`feat/<scope>`；PR 用中文描述变更、测试、阻塞与下一项。
- 每个里程碑结束更新 `docs/STATUS.md`，附命令与脱敏证据；未实测项明确写“未验证”。
- 实现票在 map 关闭后落在 `p2p-net/issues/`，按 M0–M4 与 rc.3 任务图组织；本规格是验收依据。
- rc.3 起，配置先行交互、XDG/`SUDO_UID` 路径、顺序地址与介绍配对以本文 §8–§9、§11 为准；`README.md`、`AGENTS.md`、`docs/ARCHITECTURE.md` 与本文冲突时以本文为准，并应同步修订。
- v0.2 Windows GUI 以 §18 为准；§18.11 真机验收已写入 `docs/STATUS.md` 并发布 `v0.2.0`，README/SPEC/ARCHITECTURE/STATUS 已同步为已发布。
- 不修改旧 Go `p2p-friend`；不复制 `p2p-tunnel` 的业务代码；SDK 改动只走 `p2p-sdk`。

## 18. Windows v0.2 GUI 规格（已发布 `v0.2.0`）

> 状态：**已实现并在 Windows 10/11 x64 真机验证，`v0.2.0` 已发布。** 本节是 v0.2 的实现规格；§1–§17 的 v0.1 Linux CLI 行为、数据面、配对、配置与错误语义继续有效，Windows 平台差异以本节为准。
>
> 版本：**v0.2.0**。Android 为 v0.3.0，不在本节范围。真机证据与限制记录见 `docs/STATUS.md`。

### 18.1 范围、目标平台与非目标

- 目标：Windows 10（22H2 / build 19045 为验收基线）与 Windows 11，x86_64；两者共用同一套实现。
- 交付：普通权限 Tauri 2 GUI + 按需 UAC 的短生命周期提权引擎 `net-engine.exe` + Wintun 数据面；与 Linux v0.1.0 CLI 双向互操作。
- 数据面、配对、地址、配置 schema 与 Linux v0.1 相同；Windows 不新增 wire 版本、不新增配置字段、不使用不同 `p2p-sdk` rev（§4.4）。
- 非目标：Windows CLI/TUI；托盘常驻、后台运行、开机自启、自动连接；MSI/ARM64/便携 zip/自动更新；机器级安装或常驻服务/计划任务；接管默认路由/DNS；IPv6、L2/TAP、广播/组播、LAN 自动发现、中继/TURN/代理/信令；Android；macOS；超过 8 peer；持久身份。
- 本节不写业务代码；实现票在规格锁定后进入 `p2p-net/issues/`。

| 术语 | 含义 |
| --- | --- |
| GUI | `p2p-net.exe`，Tauri 2 应用；普通用户完整性运行，只做配置面与 UI。 |
| 引擎 | `net-engine.exe`，Tauri sidecar；提权运行，是唯一创建 Wintun/地址/路由与 `net-core` 运行时的进程。 |
| 控制管道 | GUI↔引擎的本机命名管道，JSON Lines；不是 peer wire，也不是 Linux 的 Unix control socket。 |
| 数据目录 | 用户选择的配置/预留目录；平铺 `config.toml`、`reservations.toml`。 |
| 一次性文本 | `p2pjoin1:`、`p2pack1:`、连接 INVITE、REPLY；不落盘、不进快照。 |
| 实例 ID | 引擎进程生命周期内的 128 位随机 hex；GUI 用它判断引擎是否换新。 |
| 无直连路径 | 沿用 §1.3：返回 `NoDirectPath`，不回退中继。 |

### 18.2 进程模型与生命周期

#### 18.2.1 进程与文件布局

```text
<install>\
  p2p-net.exe          # Tauri GUI，普通权限
  net-engine.exe       # 提权引擎 sidecar
  wintun.dll           # 官方 AMD64 预编译 DLL（0.14.1）
  wintun-LICENSE.txt   # Prebuilt Binaries License 全文
  logs\                # gui-*.log / engine-*.log
  data\                # 默认数据目录（可改）
  uninstall.exe
```

- GUI 与引擎同安装目录；GUI 通过 Tauri sidecar 解析引擎**绝对路径**，不依赖 `PATH`/CWD。
- v0.2 仅 x64；不安装服务、不建计划任务、不写 `System32`、`ProgramData`、`HKLM` 或机器级配置。
- 业务数据只走 SDK 已认证的直连 QUIC；GUI、引擎、日志与 IPC 都不改变 §3/§5 的数据面语义。

#### 18.2.2 普通权限 GUI + 按需提权

- GUI 以 **asInvoker** 普通权限运行；配置、日志读取、诊断导出都在 GUI 侧完成。
- 每次“启动网络” = **一次 UAC + 一个新引擎进程**；“停止网络” = 引擎清理后退出。v1 不保留空闲高权限进程。
- 引擎清单为 **asInvoker**，由 GUI 用 `ShellExecuteExW(verb="runas", SEE_MASK_NOCLOSEPROCESS, SW_HIDE)` 拉起；不经 `cmd.exe`，不用 `std::process::Command`。引擎启动后自检令牌已提升，未提升则以固定退出码 10 退出。
- 启动参数（全部为绝对路径/普通值；GUI 负责加引号，支持空格与中文）：
  - `--pipe \\.\pipe\p2p-net-<32 hex>`：GUI 生成的 128 位随机名。
  - `--nonce <32 hex>`：GUI 生成的 128 位随机值；不是秘密，只作纵深防御。
  - `--gui-pid <pid>`：GUI 进程 PID，用于 SID、会话与管道客户端校验。
  - `--protocol-version 1`：GUI↔引擎管道协议版本。
  - `--config <绝对 config.toml>`、`--data-dir <绝对目录>`、`--log-dir <绝对目录>`。
  - 可选 `--display-name <名字>`：GUI 保存在 HKCU 的本机显示名；提权引擎运行在另一管理员账户时无法可靠读取 GUI 的 HKCU，因此由 GUI 显式传入。引擎经 `sanitize_display_name` 后作为 `EngineOptions.hostname`，缺省使用系统 hostname。该参数只影响显示名，不进入配置 schema。
- `net-engine.exe --version` 不要求提权，输出 `net-engine <version> (protocol <n>)`，供 GUI 的 UAC 前 preflight 与 CI 使用。`--cleanup`（配合 `--config`/`--data-dir`/`--tun-name` 与可选 `--result-file`）只供卸载彻底清理（§18.8.5），不建管道、不启动数据面。
- **UAC 前 preflight（GUI）**：配置解析/`validate()`、引擎文件存在、`engine_version` 与管道 `protocol_version` 精确匹配、WebView2 可用、数据/日志目录可写；失败显示明确错误并留在“已配置”，**不弹 UAC**。
- 引擎拒绝 UNC 路径、reparse point、符号链接、相对路径与非普通文件/目录；失败退出码 2。

#### 18.2.3 单实例与进程绑定

- GUI 使用 Tauri 单实例插件：第二个 GUI 只聚焦已有窗口，不拉新引擎。
- 引擎持有命名互斥量 `Global\p2p-net-<tun_name>`；拿不到锁时以退出码 12 退出，GUI 显示“已有引擎在运行”或“引擎正在退出，请稍候重试”，不尝试连接或强杀。
- v1 只有一张虚拟网络，因此实际表现为每机一个引擎；不支持两个 GUI 共享一个引擎，也不支持 GUI 重新附着到已存在的引擎。
- 引擎持有 GUI 进程句柄（`OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION)`），并监听唯一管道连接；管道断开或 GUI 进程退出 → 停数据面、删 Wintun 适配器、删 `10.77.0.0/24` 路由、删管道、退出。无法打开 GUI 进程句柄时，以管道断开为主信号。

#### 18.2.4 启动、停止与关闭矩阵

| 场景 | GUI 行为 | 引擎行为 |
| --- | --- | --- |
| 启动网络（已停止） | UAC 前 preflight；UAC；等待 `HelloAck`；进入“启动中” | 建管道、握手、UAC 后 preflight、`Engine::start`、开始运行 |
| UAC 取消 | `ERROR_CANCELLED (1223)` → “需要管理员授权”；配置不变 | 无进程 |
| UAC 其它失败 | “引擎错误”并给出错误码/详情；不自动重试 | 无进程或提前退出 |
| UAC 后 preflight 失败 | 收到 `fatal` 帧 → “引擎错误”；不静默降级 | 发 `fatal`，清理，退出码 11 |
| 停止网络 | 二次确认；发 `stop`；进入“停止中”；等待进程退出 | 优雅关闭会话、清理 TUN/路由、退出 0 |
| 停止超时（15 s） | 显示“引擎未退出”；可继续等待或退出 GUI，不假装成功 | 继续清理；GUI 退出后按管道断开路径处理 |
| 关闭窗口（运行中/重连中/成员失败） | 二次确认“停止网络并退出？”；确认后同“停止网络”再退出 | 同停止 |
| 关闭窗口（已停止/未配置） | 直接退出；向导有未提交输入时二次确认丢弃 | 无进程 |
| 关闭窗口（UAC 弹窗中） | 忽略应用内关闭，等系统弹窗结果 | 尚未启动或正在握手 |
| 关闭窗口（引擎错误） | 二次确认后退出，提示适配器/路由可能残留，下次启动清理 | 已退出或正在退出 |
| 引擎崩溃 | “引擎错误”；不自动重拉；下次“启动”重新 UAC | 退出；残留由下次启动限定清理 |
| GUI 崩溃 | — | 管道断开/GUI 进程退出 → 清理并退出 |
| 引擎尚在退出时再次启动 | 显示“引擎正在退出，请稍候重试” | 互斥量仍被占用，新进程退出码 12 |
| 安装/卸载时引擎运行 | 安装器提示先在 GUI 停止网络 | 安装器不强杀提权进程 |

- 引擎在 GUI 连接前最多等待 **30 s**；超时或 `--gui-pid` 已不存在则以退出码 15 退出，避免留下无人控制的提权进程。
- 关闭窗口是 Windows 的唯一退出路径；v1 没有托盘、没有后台常驻、没有开机自启/自动连接。

#### 18.2.5 引擎退出码

| 退出码 | 含义 | GUI 映射（`UiError.code`） |
| --- | --- | --- |
| 0 | 正常停止 | — |
| 2 | 参数/配置无效 | `config.invalid` / `engine.preflight_failed` |
| 10 | 令牌未提升 | `engine.not_elevated` |
| 11 | UAC 后 preflight 失败 | `engine.preflight_failed` |
| 12 | 单实例互斥量被占用 | `engine.already_running` |
| 13 | 管道/握手/协议失败 | `ipc.pipe` / `ipc.handshake` / `ipc.protocol_mismatch` |
| 14 | 运行时致命错误 | `engine.runtime_fatal` |
| 15 | GUI 未连接/已退出/连接超时 | —（正常退出路径） |
| 16 | 清理未完成 | `engine.cleanup_incomplete` |

- 退出码只用于 GUI 与日志，不改变 §10.1 的 CLI 退出码契约。
- 管道建立成功时，引擎优先用 `fatal` 帧送达具体 `UiError`；只有管道不可用时 GUI 才退化为“退出码 + 日志尾部”的通用提示。

### 18.3 引擎 IPC（命名管道）

#### 18.3.1 管道与安全

- 名称 `\\.\pipe\p2p-net-<32 hex>`；字节模式；启用 `PIPE_REJECT_REMOTE_CLIENTS`；**引擎是服务端，GUI 是客户端**。
- 管道 DACL 只授予 **GUI 调用者用户 SID** + `SYSTEM`；标准用户经 over-the-shoulder 提升时，使用 GUI 进程的 SID，不使用引擎令牌的 SID。强制完整性标签显式设为 **Medium**，保证中完整性 GUI 能读写高完整性引擎创建的管道。
- 只接受**一条连接**；连接建立后 `Hello` 校验：
  - `nonce` 与启动参数一致；
  - `GetNamedPipeClientProcessId() == --gui-pid`；
  - 客户端令牌 SID 与 GUI 进程令牌 SID 一致，会话一致。
- 校验失败 → 关闭连接并以退出码 13 退出。nonce 不是秘密；真正的门是 DACL + 客户端 PID/SID 绑定。

#### 18.3.2 帧格式

- UTF-8 JSON Lines；一行一个 JSON 对象，`\n` 结尾；单行上限 **64 KiB**，超长拒绝并断开。
- 握手：
  - GUI → 引擎：`{"type":"hello","nonce":"<hex>","gui_pid":1234,"protocol_version":1}`
  - 引擎 → GUI：`{"type":"hello_ack","protocol_version":1,"engine_version":"0.2.0","instance_id":"<32 hex>"}`
- 请求：复用现有 `ControlRequest` 单行 JSON，即 `{"command":…}`；同一时刻只允许一条在途请求，客户端串行发送，不需要 request id。
- 响应：
  - `{"type":"response","ok":true,"error":null,"snapshot":null,"invite_candidates":null,"event_seq":"12"}`
  - `error` 是 `UiError`；`snapshot` 只在 `QueryStatus` 时为 `EngineSnapshot`；`event_seq` 是该命令最后一条事件的十进制字符串，无事件时省略/`null`。
- 事件：
  - `{"type":"event","seq":"12","event":{…}}`
  - 事件只走事件帧；响应不携带 events（与 Unix control socket 的 `ControlResponse.events` 不同，互不影响）。
- 致命：
  - `{"type":"fatal","error":{"code":"…","category":"…","message_zh":"…","detail":"…"}}`
- 停止：
  - `{"type":"stop"}` → 引擎回 `{"type":"response","ok":true,…}`，随后走正常清理并退出 0。`Stop` 由管道服务端拦截，不进入 `Engine::send`。
- 协议版本从 1 开始、**精确匹配**；任何线格式变化递增版本并同步 §18.11。管道协议不是 peer wire 版本，不得与 `p2pnet1`/`p2pjoin1`/`p2pack1` 混用。

#### 18.3.3 服务端启动顺序

1. 解析参数并校验路径；检查令牌已提升；拿单实例互斥量。
2. 建管道服务端（DACL/标签/`PIPE_REJECT_REMOTE_CLIENTS`），等待 GUI 连接，最多 30 s。
3. 完成 `Hello`/`HelloAck`；生成并发送 `instance_id`。
4. 执行 **UAC 后 preflight**：令牌、`wintun.dll`、适配器名/残留、路由权限、日志目录可写、配置/数据目录可写。
5. 失败 → 发 `fatal` 帧、best-effort 清理、退出 11；不自动重试。
6. 成功 → 建 Tokio multi-thread runtime，`Engine::start(config, WintunProvider, options)`；启动即运行，不等待 `Start` 命令。
7. 服务请求与事件；`stop`、管道断开或 GUI 进程退出 → `Engine::shutdown` → 清理 → 退出。

#### 18.3.4 日志、诊断与写入边界

- 日志固定 `<install>\logs\`：GUI 与引擎各自按启动写一个文件；文件名含时间与 PID；单文件 5 MiB、各保留最近 5 个；沿用 CLI `Redaction`。引擎日志以 GUI 调用者身份写盘（或显式 DACL 授予 GUI 用户读），保证中完整性 GUI 能读取；不授予其他本地用户。
- 引擎只写启动参数传入的**用户配置文件**（peer 表、label、`reservations.toml`）和日志；绝不写 `ProgramData`、`HKLM`、系统目录或机器级配置。安装目录若落在受保护路径，安装器必须拒绝/警告，且引擎 preflight 要求日志目录对当前用户可写。运行中 GUI 不并发写同一配置；改配置必须先停止引擎。
- GUI 只读引擎日志并提供“导出诊断包”：GUI 日志 + 引擎日志 + 脱敏配置 + 脱敏预留摘要 + 版本/OS 信息，打包为 zip 写入用户选择的位置。诊断包不含 INVITE/REPLY、`p2pjoin1:`/`p2pack1:`、nonce、密钥、公网 IP/端口。
- IPC 只承载面向用户的 `Event`/`StatusSnapshot`/`UiError`，不传大段日志。

### 18.4 可嵌入的 net-core API

#### 18.4.1 嵌入边界

- **运行时只归引擎**：Windows 上只有 `net-engine.exe` 链接 `net-core` 的运行时（`Engine`/actor/data plane/TUN）；它是唯一创建 Wintun、地址、路由的进程。
- **GUI 只链配置面**：Tauri GUI 只链接 `net-core` 的纯配置 API（`config`/`config_init`/`config_store`/`credential`/`config_stage`），用于配置向导、校验/落盘、改显示名/删除配置，以及 §18.6 的“初始 `.1` 且 peers 为空”离线 `reserve`/`reserve ack`。GUI **不创建 TUN、不持有 `Engine`/`ActorHandle`、不起引擎运行时**。
- **单写者**：引擎运行时只写 peer 表、label、`reservations.toml`；GUI 只在引擎停止时写 `config.toml` 或离线写 `reservations.toml`；两者不并发。
- Tauri command 调用同步文件 I/O 时使用 `spawn_blocking`，不把文件 I/O 或 TUN 生命周期带进异步运行时。
- GUI/Tauri command 与前端不出现 `quinn`/`p2p_sdk` 类型；只暴露 `net-core` 的领域类型与 `UiError`。
- `control`（Unix socket）在实现时改为 `feature = "control-socket"` + `cfg(unix)` 双重门控，只由 `net-cli` 启用；Windows 引擎与 GUI 不启用。当前代码是 Unix-only 且未按 feature 门控，属于 W0 的改动。

#### 18.4.2 最小表面

新增 `net_core::embedded`（模块名暂定），最小表面：

```rust
pub struct Engine;              // 所有者，不可 Clone；拥有 TUN/data plane/actor/清理顺序
pub struct EngineHandle;        // 可 Clone：send / snapshot / subscribe / request_shutdown
pub struct EngineOptions;       // config_store、hostname、平台注入
pub struct EngineSnapshot {     // status + event_seq + instance_id
    pub status: StatusSnapshot,
    pub event_seq: Seq,
    pub instance_id: String,
}
pub struct SequencedEvent { pub seq: Seq, pub event: Event }
pub struct CommandResult {      // 不含 events
    pub error: Option<UiError>,
    pub snapshot: Option<EngineSnapshot>,
    pub invite_candidates: Option<Vec<InviteCandidate>>,
    pub event_seq: Option<Seq>,
}
pub trait TunProvider: Send + 'static {
    fn preflight(&self, config: &NetworkConfig) -> Result<(), NetError>;
    fn open(&self, config: &NetworkConfig) -> Result<TunHandle, NetError>;
}
pub struct TunHandle {
    pub source: Box<dyn PacketSource>,
    pub sink: Arc<dyn PacketSink>,
}
pub trait ConfigStore: Send + Sync {
    fn load_reservations(&self) -> Result<ReservationBook, NetError>;
    fn write_reservations(&self, book: &ReservationBook) -> Result<(), NetError>;
    fn write_peers(&self, peers: &[PeerConfig]) -> Result<(), NetError>;
    fn config_path(&self) -> Option<&Path>;
}
```

- `Engine::start(config, tun, options)` 是 async，返回 `Result<Engine, NetError>`；失败时清理已创建资源，不留半启动状态。
- `Engine` 提供 `handle() -> EngineHandle`、`snapshot()`、`subscribe()`、`shutdown(self)`。
- `EngineHandle::send(Command)` 只接受启动后的业务命令（`Pair`、`CreateNewInvite`、`Reserve`、`ReserveNew`、`ReserveAck`、`ReserveCancel`、`ReserveForget`、`RenamePeer`、`Disconnect`、`DisconnectAll`、`QueryInviteCandidates`、`QueryStatus`）；`Start`/`Stop` 返回稳定错误 `engine.lifecycle_command`。管道层的 `stop` 帧由服务端拦截并调用 `request_shutdown()`。
- `shutdown(self)` 顺序：停 ingress → 停每个 peer task → drop `TunHandle`（删适配器/路由）→ actor shutdown → 发 `EngineState::Stopped` 并关闭事件流；幂等，重复调用安全。`Drop` 只做 best-effort 清理并告警，不承担正确性。
- `TunProvider::preflight` 对应 §18.3.3 的 **UAC 之后**检查；GUI 侧的 UAC 前 preflight 仍在引擎进程外。`TunProvider::open` 负责平台设备生命周期；drop `TunHandle` 时删适配器与路由。Windows provider 不暴露裸 fd。
- 错误沿用 `NetError::Tun`/`NetError::Route`，不新增平台专属错误类型。

#### 18.4.3 事件序号、快照与对账

- `Seq(u64)` 从 **1** 开始，0 保留为“尚无事件/快照基线”；递增用 `checked_add`，到顶不 wrap，发致命 `NetError::Internal("event sequence exhausted")` 并停引擎。线路上序列化为**十进制字符串**（Rust `u64`；JS 用 `BigInt`，Kotlin 用 `Long`）。
- 单序号器在 actor 循环内：actor 先更新自身状态，再分配 `seq` 并广播；`snapshot()` 在 actor 内原子生成，因此 `(StatusSnapshot, event_seq)` 一致。
- `subscribe() -> (EngineSnapshot, broadcast::Receiver<SequencedEvent>)`：actor 内先注册 receiver 再读快照，保证快照之后的事件 `seq > snapshot.event_seq`。
- `CommandResult` 不含 events；命令产生的事件只出现在 `SequencedEvent` 流里。GUI 必须先订阅再发命令。
- `Lagged` 或序号缺口：不重放、不补发；GUI 重新 `subscribe()`（或 `snapshot()`）拿新基线。`instance_id` 变化即视为新引擎，重置本地 `last_seq` 与一次性文本状态。
- `event_seq`/`instance_id` 不落盘；CLI 的裸 `Event` 通道保留，内容、顺序、错误语义不变。

#### 18.4.4 错误与文案

`net-core` 提供：

```rust
pub struct UiError {
    pub code: &'static str,        // 稳定契约，例如 "tun.permission"
    pub category: &'static str,    // config/tun/route/pairing/transport/packet/engine/ipc/uac/data_dir
    pub message_zh: String,        // 可直接显示
    pub detail: Option<String>,    // 折叠展示；已脱敏
}
```

- `NetError::ui()` 覆盖 core 错误；UAC 取消、IPC 握手/协议不匹配、preflight 失败、数据目录错误等由引擎/GUI 适配层构造同一形状。
- 稳定码示例：`config.invalid`、`config.io`、`config.persist`、`config.reservation_store`、`tun.permission`、`tun.device_busy`、`tun.wintun_load`、`tun.address_not_ready`、`tun.mtu_mismatch`、`tun.io`、`route.conflict`、`pairing.rejected`、`pairing.no_active_session`、`pairing.already_connected`、`transport.no_direct_path`、`transport.reconnect_exhausted`、`engine.not_running`、`engine.stop_required`、`engine.busy`、`engine.not_elevated`、`engine.preflight_failed`、`engine.already_running`、`engine.runtime_fatal`、`engine.cleanup_incomplete`、`engine.lifecycle_command`、`ipc.pipe`、`ipc.handshake`、`ipc.protocol_mismatch`、`ipc.line_too_long`、`ipc.busy`、`uac.cancelled`、`data_dir.invalid`、`data_dir.not_writable`。
- `engine.not_running` 只表示“引擎当前未运行”；配置写入要求先停止引擎时返回 `engine.stop_required`，启动/停止过渡中拒绝操作时返回 `engine.busy`（两者均为 GUI 侧稳定码，不经过管道，因此不触发管道协议版本升级）。
- `code` 是 API 契约，新增/改名要升管道协议版本；`message_zh` 可改文案不改 code；`detail` 必须沿用 `Redaction`，不泄露 INVITE/REPLY/凭证/nonce/密钥/公网地址。

#### 18.4.5 平台裁剪与 Linux 不变

- facade、`Command`、`Event`、`StatusSnapshot`、配置类型在所有平台可用；control socket 仅 Unix CLI。
- Unix-only helper（`geteuid`/`SUDO_UID`、`/proc`、`getpwuid_r`、`st_mode`/`chown`、`/dev/urandom`）抽平台 shim；Windows 用系统 API 等价实现。`EngineOptions.hostname` 允许嵌入方直接传入主机名，core 不再强制读 `/proc`。
- Linux `net-cli` 继续用现有 `TunDevice::open` + `spawn_data_plane` + `ActorHandle::spawn_persistent`；命令、事件、输出、退出码、配置格式、control socket、TUN/路由清理逐项不变。
- 新增 `MockTunProvider`（内存 `PacketSource`/`PacketSink`），复用 `MockLink`/`io_mock` 与 `test-util` 下的 mock pairing backend；Linux CI 跑 facade 集成测试，不需要 TUN/提权。

### 18.5 Wintun、地址、MTU 与路由

#### 18.5.1 后端选型

- 选 **Wintun**；只分发 wintun.net 的官方 **AMD64 已签名** `wintun.dll`，版本 **0.14.1**。构建/打包先校验官方 ZIP `wintun-0.14.1.zip` 的 SHA256 `07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51`，再校验解出的 AMD64 `wintun.dll` 的 SHA256 `e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce`；运行时校验安装目录中的 DLL 为后者。不自行编译驱动、不修改 DLL、不把 Wintun/WireGuard 名称用于背书。
- Rust 侧用 **`wintun-bindings` 0.7.x**（实现时锁定精确版本）管理 adapter/session/ring，用 **`windows-sys`** 的 IP Helper 调用地址/MTU/路由。**不使用 `tun` 0.7 的 Windows 后端**（它会经 `netsh` 配置地址、无路由 API、MTU 读写不可信、`open` 优先复用残留适配器）。
- 不采用 WFP/ALE 拦截（它不提供 raw IP 包接口，不能替代 Wintun）；不复制 GPL-3.0 的 Clash Verge Rev 代码。只做 Wintun L3。
- 安装包附带完整的 Prebuilt Binaries License 与第三方 notice；构建/打包时校验 DLL 的 SHA256，运行时用 `verify_binary_signature` 校验 Authenticode 签名者为 WireGuard LLC（若该 feature 不可用，则构建期校验为强制）。

#### 18.5.2 适配器生命周期

- 适配器名 = `config.tun_name`（1–15 字符，沿用 §8.3；Windows 用作 Wintun 名称与互斥量后缀）。
- tunnel type 固定 `"P2PNet"`；**确定性 GUID** 由 `tun_name` 经固定 namespace 的 UUIDv5 派生，保证同一配置每次启动 NLA 稳定；不使用 `network.name`（它只是展示名）。
- 启动先 `Adapter::open(tun_name)`，不直接 create，避免 Wintun 在重名时把别人的适配器改名为 “name 1/2…”：
  1. 不存在 → `Adapter::create(name, "P2PNet", guid)`。
  2. 存在且名称 + 确定性 GUID/tunnel type 匹配，且无活会话/无本进程互斥量持有者 → 视为上次崩溃残留：关闭句柄后必须**显式删除该设备实例**（与 `--cleanup` 相同的 `DIF_REMOVE` 路径），再重新创建。仅关闭 `Adapter::open` 的句柄不会删除设备，名称仍被占用，不能据此直接 `create`。
  3. 存在但无法确认属于本产品，或会话被占用 → `tun.device_busy`，不删除、不重命名他人适配器。
  4. create 后校验实际名称/GUID；若 Wintun 仍发生重命名，删除刚创建的适配器并失败，不留下 “name 1”。
- **绝不枚举并删除所有 Wintun 适配器**；WireGuard、Tailscale 等也在使用 Wintun。残留清理只按“名称 + 确定性 GUID + tunnel type”限定范围；无法确认时保守失败并给出人工清理指引。
- 多实例：命名互斥量 `Global\p2p-net-<tun_name>`；拿不到锁退出码 12。不依赖“同一适配器多 session”的未验证语义。

#### 18.5.3 地址、DAD、MTU 与路由

适配器创建后、启动数据面前，按以下顺序配置：

1. **地址**：`CreateUnicastIpAddressEntry`，`InterfaceLuid` = 适配器 LUID，`Address` = 本机虚拟 IP，`OnLinkPrefixLength = 24`，`DadTransmits = 0`（避免虚拟子网中约 3 秒的 DAD 空窗）。在 **5 s** 内轮询 `DadState` 到 `Preferred`；超时或失败 → `tun.address_not_ready` 并清理。
2. **MTU**：`SetIpInterfaceEntry`（IPv4 family）写 `NlMtu = config.mtu`（默认 1160，范围 576–1160）；随后 `GetIpInterfaceEntry` **读回并断言精确相等**；不等 → `tun.mtu_mismatch` 并清理。不依赖 `tun` crate 的 MTU getter。
3. **路由**：`CreateIpForwardEntry2` 只加 `10.77.0.0/24`：
   - `DestinationPrefix = 10.77.0.0/24`
   - `InterfaceLuid` = 适配器 LUID
   - `NextHop = 0.0.0.0`（on-link）
   - `Metric = 0`
   - 若返回 `ERROR_OBJECT_ALREADY_EXISTS`，核对该前缀确实指向本适配器且 NextHop 为 `0.0.0.0`；一致视为成功，否则 `route.conflict`。
4. **禁止**：创建/修改 `0.0.0.0/0`、`0.0.0.0/1`、`128.0.0.0/1`；删除/修改物理网卡默认路由；调用 `SetDNS`/`netsh ... dns`；修改全局路由策略。Windows 与 Linux 一样只承诺虚拟子网可达，默认路由和 DNS 保持原样。

#### 18.5.4 数据面与清理

- `AsyncSession`（ring capacity `0x400000`）直接适配现有 `PacketSource`/`PacketSink`：
  - `read_packet`：`session.recv(&mut buf).await` → `Bytes`；缓冲至少 `config.mtu`。
  - `write_packet`：`session.send(packet).await`；写失败按致命错误处理（与 Linux 写 TUN 失败一致）。
- 不新增应用层头、不分片、不重组；一条 DATAGRAM 仍是一个完整 IPv4 包（§5.1）。
- 清理顺序：停数据面 → `DeleteIpForwardEntry2` → 结束 Wintun session → 关闭/删除适配器（`Adapter::delete`/`WintunCloseAdapter`）→ 退出。不要对仍有未释放包的 session 强删适配器；不使用 `ForceCloseSessions=TRUE` 作为正常路径。
- 路由/地址随适配器删除而消失；删除失败只记日志，不阻止退出，但要在下次启动按 §18.5.2 重新清理。

#### 18.5.5 平台拆分与 CI

- `net-core::tun` 拆为平台无关入口 + `tun/linux.rs` + `tun/windows.rs`；`sys` 同样按 `cfg` 拆分。Linux 路径逐项不变。
- Windows CI 只做 `cargo check/clippy/build --target x86_64-pc-windows-msvc` 与不装驱动的单元测试；真实驱动安装、地址/DAD、MTU 读回、路由/DNS 不变、崩溃残留都必须在 Win10/11 真机验证（§18.11）。

### 18.6 配置与数据目录

#### 18.6.1 Schema 与默认值

- Windows 原样复用 v0.1 `config.toml`：`[network] name/virtual_ip/prefix_len/mtu`、`[tun] name`、`[[peers]] ip/label`、可选 `[log] level`；**不新增 `[windows]` 或任何平台段**，解析/校验/默认值共用同一份代码。
- 默认值一致：网络名 `p2p`、本机 `.1`、TUN `p2pnet0`、MTU 1160、前缀 /24、peer 上限 8。
- 配置文件中没有路径字段；数据目录、日志目录不写入 TOML。配置文件 UTF-8 无 BOM；带 BOM 按解析错误拒绝；CRLF 由 TOML 解析器接受。
- `label` 允许 Unicode，仍只作本机显示/寻址；hostname 由 Windows 系统 API 提供，统一走 `sanitize_display_name`（trim、拒绝空/控制字符、截断 64 字符），只作显示。

#### 18.6.2 数据目录与路径提供者

- 首次启动由 GUI 让用户选择数据目录；默认 **`<install>\data`**，可改。
- 选择结果写 `HKCU\Software\p2p-net\DataDir`（REG_SZ，当前用户、单值）；GUI 读写，引擎不读 HKCU。
- 目录校验：绝对路径、非盘符根、非 UNC、非 reparse point、可创建/可写（试写临时文件后删除）；不通过则留在选择页并提示。若指针存在但目录缺失/不可写，显示“数据目录不可用”并要求重新选择；**不静默回退**到默认目录。
- 扁平布局：`<data>\config.toml`、`<data>\reservations.toml`；v0.2 无 identity/证书/密钥文件。日志固定 `<install>\logs`，不随数据目录走。
- 引擎只接收启动参数传入的**绝对路径**；不猜默认、不读 HKCU、拒绝 UNC/reparse；路径支持空格与中文。

#### 18.6.3 写者、权限与原子性

- 同一时刻单写者：
  - 引擎运行时写 peer 表、label、`reservations.toml`；GUI 不并发写。
  - 引擎停止后 GUI 写 `config.toml`（config init、改显示名、删除配置）或离线写 `reservations.toml`。
- 离线 `reserve`/`reserve ack` 仅允许**本机为初始 `.1` 且 peers 为空**（§18.6.5）；其余节点/已有 peer 必须引擎运行。
- 原子写：同目录临时文件 → 解析/校验 → rename；拒绝跟随 reparse point/symlink；校验父目录属主。
- Windows 文件权限等价 Linux 0600：仅当前用户 + `SYSTEM` 可读写；提权引擎创建/改写后的文件必须仍可被中完整性 GUI 读写。具体用显式 DACL/完整性标签还是验证继承，属【未验证】，由 §18.11 真机覆盖。
- 引擎写用户文件时以 **GUI 调用者身份**写盘（SPEC §18.6.3，覆盖 over-the-shoulder 场景）：握手期间对已连接的管道调用 `ImpersonateNamedPipeClient`，用 `OpenThreadToken` + `DuplicateTokenEx` 复制一个 impersonation token，然后 `RevertToSelf`；此后每次运行时的 `config.toml`/`reservations.toml` 原子写都在同一线程上执行 `SetThreadToken(token)` → 写入 → `RevertToSelf`，期间不得 `.await`。获取/复制 token、`SetThreadToken` 或 `RevertToSelf` 失败时，该次写入直接失败（`config.persist`），**绝不回退到管理员身份**；Linux CLI 不启用该层。`ConfigStore`（`FileConfigStore` + `CallerIdentity` seam）是平台无关的写入边界，Linux 既有原子写与 `owner` 恢复语义不变。真实 Windows 令牌/ACL/跨用户写盘行为仍归 §18.11 真机验证。

#### 18.6.4 互操作与持久化边界

- 所有平台统一一种连接方式：配置阶段 `p2pjoin1:` / `p2pack1:`，连接阶段 `p2pnet1:` 信封内的 SDK `INVITE`/`REPLY`。文本均为 ASCII/base64url，Windows 与 Linux 直接互粘、无转换。
- Windows v0.2 与 Linux v0.1.0 必须可互相配对：前提是 `p2pnet1` 信封、控制消息线格式与数据面 v1（原始 IPv4 DATAGRAM）不变，`p2p-sdk` 保持与 Linux v0.1.0 相同的 rev（当前 `e2f5cfb`）。
- GUI 新增的 `snapshot + event_seq`、管道 IPC 只在本机，不改变对端 wire；管道 `protocol_version` 不是 peer wire 版本。
- **落盘只有**：`config.toml`（本机地址、地址簿/label、`[log]`）、`reservations.toml`（`Offered`/`Acknowledged`/`Released`、nonce、epoch、`pending_broadcast`）、日志。
- **明确不落盘**：SDK 身份/证书、会话 ID、信任关系、`event_seq`、`instance_id`、`p2pnet1:`/`p2pjoin1:`/`p2pack1:` 文本、TUN/路由状态。引擎/GUI 崩溃、机器重启后：地址簿与预留保留；会话必须重新 `invite`/`join`；不自动重连、不自动恢复、不假装已连接。
- `reservations.toml` 损坏/不可读时 fail-closed：报错并阻止新地址分配，不按空预留继续；GUI 显示可操作错误，不自动删除。

#### 18.6.5 初始 `.1` 的离线预留

- 引擎停止时，GUI 允许 `config init`（创建 `.1` / 粘 `p2pjoin1:` 加入）、改显示名、删除配置；以及**仅当本机为初始 `.1` 且 peers 为空**时离线 `reserve`/`reserve ack`（普通权限、无 UAC，写 `pending_broadcast`）。
- 其余节点或已有 peer：`reserve`/`ack`、生成连接 INVITE 一律要求引擎运行。离线预留成功后，连接 INVITE 仍需启动引擎后生成。
- 启动后补播 `pending_broadcast`，线格式与 Linux 相同；冲突按 fail-closed 处理并要求显式 `reserve cancel`。

### 18.7 UI 状态机、页面与防呆

#### 18.7.1 总则

- **一条全局状态机 + peer 行内子状态**；状态不可跳过；每个状态只暴露一个主操作，其余隐藏或禁用并给理由。选择页（如角色二选一）是显式互斥选项，不设默认。
- 不用数字菜单；所有选择显式、无默认项；破坏性操作（断开、停止、退出、删除配置、删除预留）二次确认。
- 页面拓扑：单一主控台 + 全屏接管（数据目录选择、配置向导、添加成员/配对、修改配置、引擎错误、恢复）。不设侧栏/标签栏；诊断是覆盖层，不单独占一级页面。
- 运行中的主操作是“添加成员”，不是“断开”；“断开全部”只关会话，“停止网络”才清理 TUN/路由。停止网络在任何运行子状态都可作为次操作。
- 取消/返回：向导按步返回或二次确认丢弃；配对取消回主控台并保留预留；Windows 关闭窗口按 §18.2.4。
- 一次性文本（`p2pjoin1:`、`p2pack1:`、连接 INVITE、REPLY）只在生成时显示一次；快照不包含它们。

#### 18.7.2 全局状态

| 状态 | 进入条件 | 主操作 | 次操作 | 禁用/隐藏理由与落点 |
| --- | --- | --- | --- | --- |
| 首次启动 · 选择数据目录 | HKCU 指针缺失/无效 | 使用此目录（显式确认） | 浏览…；退出 | 配置/启动：先确认数据目录；取消则退出应用 |
| 未配置 | 无 `config.toml` | 开始配置 | 诊断（只读） | 启动网络：尚未配置；添加成员：尚未配置 |
| 配置向导 · 选择角色 | 进入向导 | 创建网络 / 加入网络（两个显式选项，无默认） | 取消 | 这是唯一角色选择点；“预留”不是第三种配置角色 |
| 配置向导 · 字段/确认/回执 | 已选角色 | 继续 / 完成配置 | 返回；取消 | 未完成前不能启动；回执只显示一次 |
| 已配置 · 未启动 | config 存在，引擎停止 | 启动网络 | 修改配置；删除配置（二次确认）；初始 `.1` 且无 peer 时可“添加成员（离线预留）” | 其它“添加成员”：需先启动引擎；运行中不允许改配置 |
| 启动中 · 等待 UAC | UAC 系统弹窗 | 在系统弹窗选择“允许”（应用不能代点） | 在系统弹窗选择“取消” | 其它操作：等待系统授权 |
| 需要管理员授权 | UAC 取消/提权失败 | 重新请求授权 | 查看原因；返回主控台 | 配置不变；不写管理员配置 |
| 启动中 | 引擎 preflight/创建 TUN | — | — | 所有操作：启动中；失败进入“引擎错误”，不回退到“已配置”假装没发生 |
| 运行中 · 无成员 | 引擎/TUN 就绪，无 peer 会话 | 添加成员 | 停止网络（二次确认）；诊断 | 断开全部：没有会话 |
| 运行中 · 已连接 N | ≥1 条已认证链路 | 添加成员 | 断开全部（二次确认）；停止网络（二次确认）；诊断 | — |
| 运行中 · 部分重连 | 有 Connected，也有 Reconnecting/Failed | 添加成员 | 断开全部；停止网络；诊断 | 单个 peer 失败不把全局判死 |
| 重连中（全部） | 所有会话 Reconnecting | — | 停止网络；断开此成员；诊断 | 添加成员：当前无已连接会话，先等待或停止；重连窗口到期后转 Failed |
| 成员失败/离线 | 至少一个 Failed/Closed，且无 Connected/Reconnecting | 重新配对首个失败成员 | 停止网络；断开全部；诊断 | 添加成员：先处理失败成员或使用行内重新配对；正常离开不伪造失败 |
| 引擎错误 | 引擎崩溃/失联/preflight 失败 | 查看详情 | 重启引擎（再次 UAC）；退出 | 添加成员/停止：引擎不可用；不自动重拉 |
| 停止中 | 清理 TUN/路由/会话 | — | — | 所有操作：停止中 |
| 已退出 | 窗口关闭且引擎退出 | （重新打开应用） | — | 不提供托盘/后台入口 |

#### 18.7.3 peer 行内子状态

| 子状态 | 显示 | 行内操作 | 说明 |
| --- | --- | --- | --- |
| `Idle` | 未连接 | 重新配对 | 已配置但无活动会话 |
| `Pairing` | 配对中 | 取消配对 | 取消保留预留；不是裸 `disconnect` 候选 |
| `Connecting` | 连接中 | 取消配对 | 不伪造“已连接” |
| `Connected` | 已连接 + RTT/收发/丢弃统计 | 断开此成员（二次确认） | 不影响其他 peer |
| `Reconnecting` | 重连中 | 断开此成员（二次确认） | 约 30 s 检出；60 s 窗口到期转 Failed |
| `Failed` | 失败 + `last_failure` | 重新配对 | 需要手动重新配对；地址/预留不变 |
| `Closed` | 对端已离开/已关闭 | 重新配对 | `GoingAway` 显示“对端已离开”，不伪造失败 |

- 单个 peer 的 Reconnecting/Failed 只影响该行；全局只在没有 Connected/Reconnecting 时进入“重连中/成员失败”。
- 选择显式：即使只有一个 peer/预留，也必须点选，不设默认。

#### 18.7.4 配置向导

- 角色二选一：**创建网络**（成为 `.1`）或**加入网络**（粘贴 `p2pjoin1:`）；无默认。
- 创建字段：网络名（必填，默认 `p2p`、可改）、本机显示名（可选）；本机地址只读 `10.77.0.1`；MTU/TUN/路径在“高级”折叠只读（沿用默认 1160/`p2pnet0`）。
- 加入字段：`p2pjoin1:` 凭证；校验前缀/长度/网络/子网/nonce/roster，本机地址由凭证决定，不自行推导；成功后显示 `p2pack1:` 回执，提示“发回邀请方”，回执只显示一次。
- 完成配置按现有 core `config init` 语义写配置（以及 core 要求一并写出的预留文件）；**不自动启动、不建立连接、不信任**。

#### 18.7.5 添加成员与配对

入口：主控台“添加成员” → 选择方式（**邀请新成员** / **粘贴连接邀请**，二选一，无默认；“高级：手动配对”是逃生口，不替代主流程）。

邀请方：

1. 选择一条活跃本地预留，或新建预留；即使只有一条也必须显式点选。
2. 新建预留：引擎运行时走 `Reserve`/`ReserveNew`；初始 `.1` 且无 peer 时可在引擎停止时走纯配置面 `reserve_offline`（普通权限、无 UAC）。
3. 显示 `p2pjoin1:` 凭证（一次性）；等待对方回传 `p2pack1:`。
4. 粘贴回执 → `ReserveAck`；回执地址必须属于所选预留，否则拒绝，不静默覆盖。
5. 显示连接 INVITE（一次性）；等待 REPLY；可对同一预留“重新生成邀请”，不重新分配地址。
6. 粘贴 REPLY → `Pair`/`SubmitReply` → 连接中 → 成功进入 Connected；失败进入该 peer 的 Failed 行。

加入方：

1. 粘贴连接 INVITE；本机地址已在配置阶段固定，不匹配时提示邀请方用同一预留地址重新生成，不改本机地址。
2. 生成 REPLY（一次性）并发送；等待对方确认；无应用层超时，用户可取消。

- 取消配对**保留预留**；重新配对可复用同一地址。
- 比较码跟随现有 core/CLI 行为自动确认，不要求人工比对，不显示 6 位码；比较码只在诊断可见。
- 插件/WebView 重建后，一次性文本无法从快照恢复；按类型提供“重新生成连接邀请 / 重新粘贴连接邀请 / 取消预留并重新邀请 / 重新粘贴凭证”，或返回主控台。未提交的输入框内容如实标为丢失。

#### 18.7.6 修改/删除配置与诊断

- `已配置 · 未启动` 提供“修改配置”：v1 只改本机显示名（不是身份），其他字段只读；保存写 `config.toml`。运行中不允许改配置，需先停止网络。成员 `label` 在 v1 UI 中只读；嵌入/引擎 API 仍保留 `RenamePeer`（协议命令），但**不得**作为 v1 配置编辑入口暴露。
- “删除配置”二次确认后删除 `config.toml`，回到未配置；`reservations.toml` **不自动删除**，对话框明确说明，清理入口放在诊断覆盖层（二次确认）。删除不触碰日志。
- 诊断覆盖层：引擎状态、peer 状态/统计/丢弃计数、有效 MTU、`event_seq`、`instance_id`、版本、数据/日志路径、导出诊断包、清理遗留预留文件。错误详情与敏感文本沿用 CLI 脱敏；不显示 INVITE/REPLY/凭证/nonce。

#### 18.7.7 关闭、托盘与通知（017 决策）

- **无托盘常驻**：v0.2 不提供托盘图标、托盘菜单、最小化到托盘或后台运行。
- **关闭 = 二次确认后停止并退出引擎**：运行中/重连中/成员失败时，关闭窗口弹出“停止网络并退出？将断开所有成员、删除虚拟网卡与路由。”；确认后发 `stop`、等待引擎退出、再退出 GUI；取消则保持运行。已停止/未配置时直接退出；向导有未提交输入时二次确认丢弃。
- **v0.2 不做开机自启/自动连接**：不写 Run 键、启动文件夹或计划任务；不做自动重连网络。
- v0.2 不使用系统 toast/托盘气泡作为状态通道；连接、断开、失败都在应用内呈现。系统 toast 至多作为后续独立增强，不作为状态机或验收的一部分。
- 单实例：第二个 GUI 只聚焦已有窗口；窗口恢复不重新拉起引擎。

#### 18.7.8 重建、恢复与引擎生命周期

- Tauri WebView 重载而 GUI 进程仍在：引擎仍在；重新 `subscribe()` 拿快照+事件流，按 `event_seq` 对账；缺口则重新订阅。若 GUI 进程崩溃：引擎按管道断开/GUI 进程退出路径清理并退出；重新打开应用后应为“已配置 · 未启动”，下次启动重新 UAC 并清理残留适配器。
- 恢复先进入“恢复中”，对账完成前禁用操作；`instance_id` 变化视为新引擎，重置基线。
- 快照恢复引擎/成员/预留状态，但**不恢复一次性文本**；恢复完成后回到主控台或提供 §18.7.5 的再生成动作。
- v1 不支持 GUI 重新附着到仍存活的引擎；若引擎尚在退出，按 §18.2.3 提示稍候。

### 18.8 打包、安装与卸载

#### 18.8.1 安装器形态

- 只产出 **NSIS 单 `setup.exe`**（Tauri 2 bundler）；不出 MSI、不出 ARM64、不出便携 zip。目标 x86_64、Windows 10/11。
- `installMode: "currentUser"`：安装不需要管理员；Wintun 仍在运行时由 UAC 引擎创建，安装器不碰 TUN。
- **全新安装不预填默认路径**：目录页必须由用户显式选择/输入；离开时校验非空、非盘符根、非 UNC、可写（试写临时文件），不通过则留在页面并提示；取消安装不改动系统。
- 升级/覆盖安装预填用户上次选择的路径（Tauri 注册表记录），允许修改；已有安装走 Tauri 的“重装/卸载”页面，不静默覆盖。
- 实现基于上游 NSIS 模板小改：空默认路径 + 目录页 leave 校验 + 引擎运行检查 hook；记录上游版本，Tauri 升级时复核。NSIS 空目录页的具体表现标【未验证】。
- 路径支持空格/中文（NSIS Unicode）；不做机器级安装；不写 `ProgramData`、`HKLM` 或机器级配置；受保护的安装路径由安装器拒绝/警告。

#### 18.8.2 WebView2

- `webviewInstallMode: downloadBootstrapper`（默认）：缺失时联网下载并由微软安装 Evergreen Runtime；Win11 自带，部分 Win10 需补。
- 这是明确接受的系统级例外；不采用 `fixedRuntime`（约 +180 MB、自行承担补丁）、`offlineInstaller`（约 +127 MB）或 `skip`。
- 干净 Win10 缺 WebView2 时联网安装；离线失败必须给出明确错误与手动安装指引，不能静默失败。
- 安装器语言 `SimpChinese` + `English`，按系统语言自动选择；显示 GPL-2.0 许可证页与 Wintun Prebuilt Binaries License。

#### 18.8.3 引擎、Wintun 与文件布局

- Tauri sidecar 安装时去掉 target triple，`net-engine.exe` 与 `p2p-net.exe` 同目录（用户选择的安装目录）。
- `wintun.dll`、`wintun-LICENSE.txt` 与 notice 放同一安装目录，由安装器/卸载器管理；引擎用完整路径 `LoadLibraryExW` 加载，`SetDefaultDllDirectories` 仅作兜底；不写 `System32`、不放临时目录、不依赖 `PATH`/CWD。
- 首次创建适配器时 Wintun 把已签名内核驱动装进 Windows DriverStore（安装过程短暂使用临时目录解包）；这是 Windows TUN 的必需系统落点，不是应用文件乱放。
- 许可证：项目 GPL-2.0-only；随包附带 Wintun Prebuilt Binaries License 全文与第三方 notice；Tailscale 的 BSD-3 参考如复制代码需保留版权/许可 notice；不复制 GPL-3.0 代码。
- 不安装常驻服务、不建计划任务；驱动/适配器生命周期跟随引擎。

#### 18.8.4 安装/升级/卸载时的引擎运行

- 在 `NSIS_HOOK_PREINSTALL` / `NSIS_HOOK_PREUNINSTALL` 追加 `CheckIfAppIsRunning "$INSTDIR\net-engine.exe"`。
- 引擎运行时**不强杀**（提权进程，per-user 安装器无权限）；提示“请先在 p2p-net 中停止网络，等待引擎退出后重试”，然后中止安装/卸载。
- GUI 在运行时允许 Restart Manager 关闭（同用户、可关闭），或提示用户关闭。
- 升级手动下载新 setup、同目录覆盖；不做自动更新/静默更新。

#### 18.8.5 卸载与彻底清理

- 默认保留用户配置/数据目录；应用目录与 `logs` 删除。
- 卸载提供**默认勾选的“彻底清理（需要管理员）”**，触发一次 UAC。清理由安装器调用 `net-engine.exe --cleanup` 执行（`--cleanup` 不建管道、不启动数据面，只做适配器/驱动清理）：
  1. 确定 TUN 名：按优先级接收且只接受 **`--config <绝对 config.toml>`**、`--data-dir <绝对目录>`（读 `<dir>\config.toml`）或 `--tun-name <name>` 之一；前两者从用户真实配置的 `[tun] name` 派生。安装器在 HKCU 无配置时才退回默认 `p2pnet0`；有配置时不得猜测默认名。
  2. 确认引擎未运行；运行中则中止并提示。
  3. 只删除 p2p-net 自己的适配器（按 `tun_name` + 确定性 GUID/tunnel type 限定）。
  4. 若系统没有其他 Wintun 适配器，调用 Wintun 驱动卸载 API（如 `WintunDeleteDriver`）移除驱动包。
  5. 有其他 Wintun 用户（WireGuard/Tailscale 等）或删除失败 → 只删自己的适配器、保留共享驱动并明确提示；绝不 force 删除别人的驱动。
  6. 删除应用目录与日志；配置/数据目录保留。
- 结果回报：`ExecShellWait` 不返回提权子进程的退出码，因此 `--cleanup` 必须支持 **`--result-file <绝对路径>`**，在退出前（包括退出码 12/16）写入首行 `ok` 或 `failed` 及详情。安装器先删除旧结果文件，再运行清理，读取该文件：只有首行 `ok` 才显示成功；文件缺失、不可读或首行为 `failed` 一律显示“清理未完成”并给出手动清理指引，绝不把 UAC 取消或退出码 12/16 当作成功。
- 用户取消 UAC：仍删除应用文件，驱动/适配器保留，卸载器说明如何手动清理（设备管理器 / `pnputil`）；不假装已清干净。
- 残留适配器：正常停止时引擎已删除；崩溃残留按 §18.5.2 在下次引擎启动时限定清理；彻底清理覆盖卸载场景。
- 不删除 `HKCU\Software\p2p-net\DataDir` 与数据目录；若数据目录位于安装目录内（默认 `<install>\data`），卸载器必须跳过该子目录，不随应用目录删除。彻底删除数据需用户手动删目录（卸载器说明路径）。

#### 18.8.6 代码签名与发布物

- v0.2 **不签名**：发布页明确 SmartScreen“未知发布者”警告，提供 `SHA256SUMS` 与校验命令；不自签名冒充可信。
- 构建配置保留 `signCommand`/证书入口；将来拿到证书时，Tauri 会同时签主程序与 sidecar（覆盖 `net-engine.exe`）；UAC 发布者名称依赖引擎签名。
- Release 资产：`p2p-net-v0.2.0-windows-x64-setup.exe`（CI 从 Tauri 默认名重命名）+ `SHA256SUMS` + 简短发布说明；版本号以 §18.9 为准。
- 不做自动更新/内置升级器。

### 18.9 版本路线与文档（019 决策）

- **版本**：Windows GUI = **v0.2.0**；Android = **v0.3.0**；桌面 TUI 后置，不排入 v0.2/v0.3 的交付承诺；Linux CLI 保持 v0.1.x。
- 版本号是**产品/发布**版本，不要求所有 crate 同步；Linux CLI 的 `--version` 不得因 Windows v0.2 构建而宣称 Linux v0.2。实现时明确各 crate 版本与发布资产的对应关系。
- **文档收口已完成**：`v0.2.0` 发布后，平台表、README、ARCHITECTURE、STATUS 与 ARTIFACTS 已从“规格已定、未实现”改为“已发布”；下表保留规格阶段（2026-12-03）的文档契约，作为历史记录。
- 文档改动清单：

| 文档 | 必须怎么改 | 禁止 |
| --- | --- | --- |
| `docs/SPEC.md` | 标题/状态改为“v0.1 已发布 + v0.2 规格”；新增本节；§4.1 布局、§12.1 边界、§14 路线、§16 风险、§17 交付约定同步 | 把 §18 写成已实现；删改 v0.1 行为 |
| `README.md` | 状态横幅、项目简介的界面路线、平台与路线表改为 v0.2 Windows 规划、v0.3 Android、TUI 后置 | 提供 Windows 下载/安装命令；宣称可用 |
| `docs/ARCHITECTURE.md` | 平台路线、结构（net-engine/gui）、不变量（普通权限 GUI + 提权引擎、无服务/托盘、不接管默认路由） | 宣称 Windows 已验证 |
| `docs/STATUS.md` | 新增“Windows v0.2 GUI 规格（仅规格，未实现）”条目；列出未验证项与验收归属 | 写“Windows 可用/已发布” |
| `AGENTS.md` | v0.2 Windows GUI 的入口与不变量；保留 v0.1 CLI 不变量 | 把 GUI 写成已交付 |
| `docs/ARTIFACTS.md` | 平台矩阵加“v0.2 Windows（规划，未构建）”说明与预期资产名 | 生成/命名未构建的资产为已发布 |

- Tag/Release 在实现完成且 §18.11 真机验收通过后创建 `v0.2.0`；资产名按 §18.8.6。`v0.2.0` 已于 2026-12-07 发布，Windows 安装包与 Linux v0.1.0 资产在同一 Release 提供。

### 18.10 实现布局与里程碑

实现票在规格锁定后进入 `p2p-net/issues/`，按以下顺序拆分；每张票必须保持 Linux 现有测试全绿。

| 里程碑 | 内容 | 退出条件 |
| --- | --- | --- |
| W0 | `net-core` 平台拆分、`embedded` facade、`MockTunProvider`、序号/快照/订阅、`UiError`；`control-socket` 门控；Linux CLI 不回归 | Linux `fmt/clippy/test --workspace` 全绿；facade 单测与 mock 集成测试通过 |
| W1 | `WintunProvider`：DLL 加载、适配器 open-first/清理、地址/DAD/MTU/路由、`TunHandle` 清理；Windows 目标编译 | Windows CI 编译/clippy；纯数据结构单测；真机驱动/地址/路由归 W5 |
| W2 | `net-engine`：启动参数、互斥量、命名管道/DACL/标签、Hello/帧、preflight、生命周期、日志 | Windows CI 管道/互斥量/帧测试（无需提权）；Linux 不构建或 target-gated |
| W3 | Tauri GUI：数据目录、配置 API、状态机/页面、UAC 拉起、诊断、关闭流程；mock 引擎测试 | 前端/状态机测试；Windows 构建；UAC/真机归 W5 |
| W4 | NSIS 打包：setup.exe、路径页、WebView2、sidecar/wintun 布局、安装/卸载 hook、SHA256 | Windows CI bundle + 安装/卸载 smoke；未签名产物校验 |
| W5 | Win10/11 x64 ↔ Linux v0.1.0 真机验收；记录 `docs/STATUS.md` | §18.11 全部必测项通过；未执行项明确“未验证” |

- W1/W2 可在 W0 后并行；W3 依赖 W0 与 mock 引擎；W4 依赖 W2/W3；W5 最后。
- 不得用 Linux CI/netns/loopback/mock 代替 W5；W5 的每一步只在真实 Win10/11 主机执行。

### 18.11 验收门槛

#### 18.11.1 自动化门禁（开发门禁，不是验收）

- Linux：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；v0.1 既有用例不得回归。
- Windows CI（`windows-latest`，无需提权）：`cargo check/clippy/test`；`cargo build --target x86_64-pc-windows-msvc`；管道帧/握手/超长行/断开用 `tokio::io::duplex`；命名管道创建/连接/ACL/断连、命名互斥量、参数解析、引擎 + mock 数据面的进程级集成；Tauri bundle、NSIS 安装/卸载 smoke、sidecar 与 `wintun.dll` 布局、未签名产物校验、SHA256 生成。
- 自动化门禁不安装真实 Wintun 驱动、不触发 UAC、不验证默认路由/DNS；这些只能在真机验收。
- **CI、netns、loopback、虚拟机、WSL、模拟器与 mock 一律不能冒充下面的真机验收。**

#### 18.11.2 真机验收矩阵（Windows 子集）

环境：**真实 Windows 10（22H2/19045）x64 与真实 Windows 11 x64 各一台，配真实 Linux x86_64 主机与已发布的 v0.1.0 二进制**；不使用虚拟机/WSL。至少一条 LAN 路径、一条家庭 NAT 路径；两个方向的角色互换都要测。

每个 Windows 版本都必须通过下列核心项：

1. **安装与首次启动**：全新安装强制手选路径；空格/中文路径可用；不可写路径被拒；升级预填上次路径；首次启动选择数据目录并写入 HKCU；未选择前不能配置/启动。
2. **配置互操作**：Windows 创建 / Linux 加入，以及 Linux 创建 / Windows 加入；`p2pjoin1:`→`p2pack1:`→`INVITE`→`REPLY` 全链路；ping、TCP、UDP 双向通。
3. **跨平台预留**：Windows `reserve` → Linux `config init` 加入 → 回执 → Windows `reserve ack` → 连接；反向同样。
4. **文件互通**：Windows 写出的 `config.toml` 被 Linux `p2p-net config check` 读取，反向同样；`reservations.toml` 通过实际预留/引擎读取流程验证可解析（CLI 若无直接检查命令，不伪造检查入口）；默认值一致；只按“可解析、不承诺迁移”记录。
5. **编码与路径**：数据目录含空格/中文；`label` 含中文；Windows hostname 在 Linux `peers` 中按同一规则显示；带 BOM 的配置被拒绝，GUI 写出无 BOM，CRLF 可解析。
6. **文件权限**：提权引擎写过的文件停止后中完整性 GUI 仍可读写；其他本地用户不可读写（ACL 等价 0600）。
7. **初始 `.1` 离线预留**：无 peer 时引擎停止也能 `reserve`/`ack`；启动后补播成功。
8. **UAC 与 preflight**：取消 UAC 回到“需要管理员授权”且配置不变；引擎 preflight 失败给出明确原因；UAC 后失败不自动重试。
9. **停止/退出清理**：正常停止、关闭窗口确认后，Wintun 适配器与 `10.77.0.0/24` 路由消失；默认路由与 DNS 前后不变；物理网络不受影响。
10. **崩溃与残留**：引擎 `taskkill /F` 后 GUI 显示“引擎错误”；GUI 崩溃后引擎应随管道断开清理，重新打开应用显示“已配置 · 未启动”；下次启动按限定范围清理残留适配器；地址簿与预留保留，会话必须重新配对。
11. **MTU 与包路径**：`GetIpInterfaceEntry` 读回 MTU 1160；大于有效 MTU 的包被丢弃/按 ICMP 处理，不崩溃、不黑洞；TCP/UDP 实际可用。
12. **重连边界**：拔网/对端崩溃约 30 s 进入 `Reconnecting`；60 s 窗口到期进入 `Failed`；手动重新配对后恢复；优雅退出秒级自动离线。
13. **单实例**：第二个 GUI 只聚焦已有窗口；引擎退出期间再次启动提示“正在退出”，不连接/不强杀。
14. **无直连路径**：防火墙阻断时明确 `NoDirectPath`，无中继/TURN/代理回退。
15. **关闭行为**：运行中关闭 → 二次确认；取消保持运行；确认停止引擎并退出；已停止关闭直接退出；无托盘、无开机自启、无后台常驻。
16. **诊断脱敏**：导出诊断包可打开；不含 INVITE/REPLY/凭证/nonce/密钥/公网地址；日志与 UI 文案一致脱敏。

安装/卸载项（两个 Windows 版本都要做）：

17. 引擎运行时安装/卸载被拒并提示；GUI 运行时可被关闭或提示。
18. 彻底清理：只有 p2p-net 适配器时删驱动；有其他 Wintun 适配器时保留共享驱动；删除失败明确提示；取消 UAC 后应用文件删除、驱动/适配器保留并说明手动清理。
19. 干净 Win10 缺 WebView2 时联网安装；离线失败提示与文档一致。
20. 未签名 SmartScreen 提示与发布页/文档一致；`SHA256SUMS` 校验通过。
21. **Windows 防火墙**：首次启动引擎时记录防火墙提示/规则行为；允许后 LAN 直连可用，阻止时明确失败/降级，不静默。

- 每个 Windows 版本都要覆盖 1–18、20–21；第 19 项在干净 Win10 上必做（Win11 预装 WebView2，记录即可）。NAT 至少每个版本一次；LAN 与 NAT 的角色方向都要覆盖。
- 记录：日期、Windows build、硬件/网络类型、命令、脱敏日志、结果；写入 `docs/STATUS.md`。未执行项不得勾选；部分通过写“部分通过”。
- 通过 = 上述必测项全部有真机证据；未通过项明确列出，不得用“自动化已覆盖”替代。

#### 18.11.3 不属于验收

- Android v0.3、macOS、Windows CLI/TUI、Wi-Fi↔蜂窝切换、Always-on VPN、自动更新、ARM64、MSI、便携包。
- 性能/吞吐基准（只记录观察值，不作为 v0.2 门槛）。

### 18.12 未验证项

以下全部【未验证】，由 §18.11 真机验收覆盖；在写入 `docs/STATUS.md` 前不得对用户宣称可用。

| 项 | 风险/说明 | 验证点 |
| --- | --- | --- |
| `p2p-sdk` 的 Windows 构建与 UDP/QUIC 行为 | SDK 主要在 Linux 验证；Windows socket/网络行为未确认 | Windows CI 编译 + 真机配对/数据面 |
| Wintun 首次加载与驱动安装 | 驱动安装需要管理员/SYSTEM；已装驱动后是否仍需提升未确认 | Win10/11 干净机，非提升 vs 提升各跑一次，记录错误码 |
| 适配器 open-first/残留清理 | 崩溃后适配器残留；GUID/tunnel type 能否可靠识别“自己的”适配器 | `taskkill /F` 后重启；检查 `Get-NetAdapter`/Wintun 设备；确认不删他人适配器 |
| 确定性 GUID 与 NLA | 是否避免重复“网络位置”/防火墙配置文件漂移 | 重复启动观察 NLA；不同 `tun_name` 是否不同 GUID |
| 地址与 DAD | `DadTransmits=0`/optimistic DAD 的实际可用时间 | 创建地址后轮询 `DadState`；记录到 Preferred 的耗时 |
| MTU 1160 实际生效 | `tun` crate 注释与 `SetIpInterfaceEntry` 实现冲突 | `GetIpInterfaceEntry` 读回；`netsh interface ipv4 show subinterfaces`；TCP MSS |
| 只加 /24 路由 | 默认路由/DNS/物理网卡不受影响；NLA/防火墙是否变化 | `route print`/`Get-NetRoute`、`Get-DnsClientServerAddress` 前后对比 |
| 多实例与 Wintun 重命名 | 互斥量、open-first、create 冲突时的行为 | 同时启动两个引擎；检查退出码、适配器名、`DeviceBusy` |
| Windows 防火墙/NLA | 引擎 UDP 监听是否触发防火墙提示/规则；新增适配器是否触发“网络位置”变化 | 首次启动记录提示/规则；允许/阻止两种路径；观察 NLA |
| UAC 拉起 | `ShellExecuteExW` 的进程句柄等待权限、`ERROR_CANCELLED` 实际错误码 | 取消/允许各跑一次；记录 `GetLastError` 与退出码 |
| over-the-shoulder 提升 | 标准用户 + 管理员凭据时 DACL/SID/会话/写盘 impersonation | 标准用户账户实测；确认 GUI 能读写、其他用户不能 |
| 命名管道安全 | 强制标签 Medium、tokio 命名管道对安全属性/`PIPE_REJECT_REMOTE_CLIENTS` 的支持 | 中完整性 GUI 连接高完整性引擎；非授权进程连接被拒 |
| WebView2 | 干净 Win10 缺失时的 downloadBootstrapper；离线失败 | 卸载 WebView2 后跑安装器；断网安装 |
| NSIS 空目录页 | 空默认路径 + leave 校验 + 引擎运行 hook 的实际表现 | 全新安装/升级/卸载各跑一次；空格/中文/不可写路径 |
| 卸载彻底清理 | 只删自己的适配器；共享驱动保留；取消 UAC 的行为 | 有/无其他 Wintun 适配器两种环境；取消 UAC |
| 文件 ACL/完整性 | 提权引擎写过的文件能否被中完整性 GUI 读写 | 停止后 GUI 修改显示名/删除配置；另一本地用户读取被拒 |
| GUI/引擎崩溃检测 | 管道断开/GUI 进程句柄能否可靠触发清理 | GUI 崩溃、引擎崩溃、`taskkill /F` 各一次 |
| WebView 重载恢复 | `snapshot + event_seq` 对账、一次性文本丢失提示 | 重载 WebView；检查恢复动作与 seq 缺口 |
| Tauri sidecar/单实例 | sidecar 路径解析、单实例插件、Windows 构建 | Windows CI + 真机启动第二个 GUI |
| `wintun.dll` 签名校验 | Authenticode 签名者 WireGuard LLC；SHA256 与打包一致 | 构建期校验 + 真机加载 |
| 性能/资源 | WebView2 + 引擎 + Wintun 的 CPU/内存/吞吐 | 记录观察值；不作为 v0.2 门槛 |
| Windows 10 vs 11 体验差异 | NLA/网络位置、计量连接、通知等 | 两个版本分别走查 UI 与安装流程 |

## 19. Android v0.3 App 规格（规格已定，未实现）

> 状态：**规格已定，尚未实现，未在真机验收。** 本节是 v0.3 的实现规格；§1–§17 的 v0.1 行为、数据面、配对、配置与错误语义继续有效，Android 平台差异以本节为准；本节不改变 §18 的 Windows v0.2 行为。
>
> 版本：**v0.3.0**。目标设备：Android 17（API 37）arm64-v8a 真机；`minSdk 26`；不做模拟器，Android 14–16 不宣称通过。真机证据与限制记录在 `docs/STATUS.md`。在本节验收通过前，不得提供 Android 下载、打 `v0.3.0` tag 或宣称可用。

### 19.1 范围、目标平台与非目标

- **目标平台**：Android 17（API 37）arm64-v8a 手机；`compileSdk = 37`、`targetSdk = 37`、`minSdk = 26`；只发 `arm64-v8a`，不做 `x86_64`、不做模拟器。Android 14–16 只保证“不宣称”：未在真机验证，不作为发布依据。
- **交付形态**：Tauri 2.13 移动端 App，复用 `gui/src` 的同一套 Web 前端与交互状态机；Kotlin `VpnService`（`specialUse` 前台服务）提供 TUN fd；Rust `net-core` 进程内引擎经 JNI 运行；无 root、无 Termux TUN。
- **交互基准**：与 Linux v0.1.0 CLI、Windows v0.2.0 GUI 对等；不新增简化流程，不改变配置 schema、wire 版本、配对/地址语义与错误模型。
- **数据面**：只做 L3；只加 `10.77.0.0/24` split route；不接管默认路由与 DNS；不允许中继/TURN/HTTP 代理/信令。
- **非目标**：Always-on VPN、开机自启、进程被杀后的自动恢复承诺、per-app VPN、Play Store/企业分发/自动更新、默认路由/全隧道、root/Termux、IPv6、L2/TAP、广播/组播、LAN 自动发现、超过 8 peer、持久身份、macOS、桌面 TUI、二维码/文件导入。
- **SDK 边界**：不修改 `p2p-sdk` 的默认 features、网关映射或 rustls 配置；PCP/NAT-PMP/UPnP 保持启用。Android 只通过平台层（VpnService、权限、工程/打包）适配。

### 19.2 架构与进程边界

```text
Activity / Tauri WebView（gui/src，同一套状态机与页面）
        │ Tauri commands / events
        ▼
gui/core 平台中立命令层 + runtime trait
        │
        ▼
Rust net-core embedded::Engine（进程单例）
        │  JNI：start/stop/command/snapshot/events
        ▼
Kotlin VpnService（specialUse 前台服务）
        │  Builder → establish() → detachFd()
        ▼
TUN fd → Rust OwnedFd → AsyncFd（预期）/ 阻塞线程 + mpsc（后备）
```

- **引擎归属**：引擎是进程单例，Rust 持有；`VpnService` 持有 VPN 生命周期；UI 只附着查询，不拥有引擎或 fd。
- **fd 所有权**：`detachFd()` 后 fd 完全归 Rust `OwnedFd`，Java 不得再 `close()`；Rust Drop fd 即关闭接口、系统恢复网络。
- **事件模型**：UI 重载/WebView 重建后重新订阅，并用 `snapshot + event_seq` 对账；不得假设事件不丢、不得依赖旧 WebView 的 JS 状态。
- **无 Windows sidecar**：Android 不启动 `net-engine.exe`、不使用命名管道、不涉及 UAC；`gui/core` 的 Windows runtime 与 Android runtime 是同一 trait 的两个实现。
- **单实例**：同一 App 只允许一个引擎；重复点启动、快速停止/启动必须串行化，不产生两个 `VpnService`/两个引擎。

### 19.3 VpnService、fd 与数据面

`VpnService.Builder` 只做以下配置：

- `addAddress(10.77.0.<本机地址>/24)`；地址来自 `config.toml`，与 Linux/Windows 相同。
- `addRoute("10.77.0.0", 24)`，**只加这一条**；不调用 `addRoute("0.0.0.0", 0)`，不设置 `addDnsServer`。
- `setMtu(1160)`；读缓冲不小于 MTU。
- `allowFamily(AF_INET6)`：让 IPv6 走底层网络，而不是被 VPN 黑洞。
- `addDisallowedApplication(<自身包名>)`：App 自身的 QUIC/STUN/PCP/NAT-PMP/UPnP socket 全部绕过 VPN。
- `setBlocking(false)`；`establish()` 返回 `ParcelFileDescriptor` 后 `detachFd()`。

fd 读写：

- 预期 Tokio `AsyncFd` 可直接注册该 fd；若真机不可用，后备为 `setBlocking(true)` + 专用阻塞线程 + `mpsc`，用 `poll(timeout)` 而不是无限阻塞 read，便于取消。
- 读写按包语义处理；部分写（short write）按错误处理，不按字节流循环补齐。
- 停止顺序：先停数据面 → Drop fd → `stopForeground`/`stopSelf`；`onRevoke` 走同一停止路径；fd 已关闭时忽略 `EBADF`。

防环与网关映射：

- v1 用 **split route + `addDisallowedApplication(self)`** 防环，不做逐 socket `protect()`。
- **PCP/NAT-PMP/UPnP 网关映射保持启用**；不设置 Android 专用禁用开关，不修改 `p2p-sdk`。这些是共享 SDK 能力，Windows/Linux 与其他组件继续使用。
- Android 上网关识别必须解析**物理默认网关**，不能把 VPN 网关当成映射目标；若 `netdev` 在 VPN 存在时判断不到，按 SDK 现有失败路径回退（映射不可用），而不是全局禁用。
- `SocketProtector` 只作为后备：真机出现回环，或未来接管默认路由/全隧道时才在 `p2p-sdk` 开票实施。

### 19.4 生命周期与前台服务

- **Service 声明**：独立 `VpnService`，`android:permission="android.permission.BIND_VPN_SERVICE"`、`android:exported="false"`、`android:foregroundServiceType="specialUse"`，带 `android.net.VpnService` intent filter 与 `PROPERTY_SPECIAL_USE_FGS_SUBTYPE` property。
- **权限**：`INTERNET`、`FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_SPECIAL_USE`、`POST_NOTIFICATIONS`、`BIND_VPN_SERVICE`；target 37 另声明 `ACCESS_LOCAL_NETWORK`。
- **启动顺序**：Activity 可见 → 用户点“启动” → `VpnService.prepare()` 授权 → 权限检查（`ACCESS_LOCAL_NETWORK`、通知）→ `startForegroundService` → Service `startForeground`（API 34+ 带 `FOREGROUND_SERVICE_TYPE_SPECIAL_USE`，以下用两参数）→ `establish()` → `detachFd()` → JNI 启动引擎。
- **通知**：低重要性渠道、`setOngoing(true)`、`setOnlyAlertOnce(true)`、`CATEGORY_SERVICE`；content intent 打开 MainActivity；“断开”操作调用引擎停止。`POST_NOTIFICATIONS` 拒绝不阻断 FGS，UI 说明通知不可见但系统任务管理器仍显示。
- **任务划掉**：前台服务保活，VPN 继续；系统重建 Activity 时用 `RunEvent::ActivityRequested` 重附着，前端重新订阅并 `snapshot + event_seq` 对账。若启用 FGS 保活，处理 `RunEvent::ExitRequested` 并 `api.prevent_exit()`。
- **系统杀进程**：VPN 结束，不自动恢复；下次打开显示“未运行”，用户手动启动并按配置重新配对。`START_STICKY` 只作 best-effort：服务重启但无 fd/配置时明确进入未运行状态，不假装仍在运行。
- **授权撤销/被其他 VPN 取代**：`onRevoke` 停止隧道、清理状态、显示未运行；系统已有其他 VPN 时不强行接管。

### 19.5 权限与网络切换

- **VPN 授权**：`VpnService.prepare()` 返回 Intent 时启动授权页；拒绝 → 不启动；撤销 → 停止并显示未运行。授权是 appop `ACTIVATE_VPN`，进程死亡但未撤销时，新 Service 可在无 Activity 时重新 `establish()`。
- **`ACCESS_LOCAL_NETWORK`**：启动前在 Android 17 上请求；拒绝 → **允许启动**，但主界面持续显示“同 LAN 直连不可用”的降级态，并映射稳定 `UiError.code`；公网路径仍可尝试。授权/撤销后重新评估，不静默失败。
- **`POST_NOTIFICATIONS`**：不是启动 FGS 的前置条件；拒绝 → 一次性提示，不阻断。
- **网络切换**：用 `ConnectivityManager.NetworkCallback` 监听默认网络变化；切换时重建 socket/会话，peer 行显示重连中。`setUnderlyingNetworks` 只在显式 `Network.bindSocket` 时使用；不把它当作路由修复。v0.3 支持基本 Wi-Fi↔蜂窝切换，不承诺无缝不中断。
- **其他网络边界**：多网卡、快速切换、IPv4 子网冲突只做基本处理；不支持的场景明确报错/降级，不静默。

### 19.6 配置、凭证与诊断

- **数据目录**：App 私有 `filesDir`（无用户选择）；`config.toml`/`reservations.toml` schema 与 Linux/Windows 完全一致，无 Android 专属字段。
- **配置先行**：首次启动在 App 内完成创建/加入、地址、peer 命名；先配置、后启动；有配置可直接启动。
- **邀请凭证**：首发只做**粘贴 + 剪贴板建议**；不做二维码、不做文件导入。`p2pjoin1:`/`p2pnet1:` 解析与 CLI 完全一致。
- **诊断导出**：ZIP 写到 App 私有缓存，用 `FileProvider` + `ACTION_SEND` 分享；脱敏复用 `net-core::redact`；日志轮转与大小上限在实现票中定。
- **卸载/清除数据**：删除 App 私有配置、日志与凭证；不做跨卸载保留，不写外部共享存储。

### 19.7 UI 与交互

- **复用**：同一套状态机与页面（`gui/src`），不新增产品流程；移动端只做响应式与平台适配。
- **布局**：手机竖屏单列，底部主操作区；不锁方向；平板/横屏只保证不崩，不承诺专门布局。
- **返回键**：首页 → `moveTaskToBack`（VPN 继续）；配置/配对/诊断等子页 → 返回上一状态。
- **权限状态**：局域网权限拒绝 → 主界面持续降级提示；通知拒绝 → 一次性提示；VPN 授权拒绝/撤销 → 明确的未运行状态。
- **删除 Windows 专属 UI**：数据目录选择、UAC 提示、WebView2、卸载彻底清理；不显示为禁用项。
- **输入**：`adjustResize`、`visualViewport`/safe-area inset、中文 IME 组合输入；配对码/地址输入不被键盘遮挡。

### 19.8 工程结构与构建

- **同一工程**：保留 `gui/` Tauri workspace，`gui/src-tauri` 同时构建 Windows 与 Android；`gui/core` 提供平台中立 runtime trait 与命令处理。
- **平台门控**：`tauri-plugin-single-instance` 仅桌面启用；`tauri-plugin-dialog` 的目录选择/保存按平台实现；`ActivityRequested` 用 callback 形式的 `run()`；动态窗口 label 进 capability wildcard。
- **Android runtime**：JNI 调 `net_core::embedded::Engine` + `TunProvider` + Android `GuiSettings`；不启 sidecar，不复用命名管道。
- **`gen/android`**：提交需要手改的 `app/build.gradle.kts`、`AndroidManifest.xml`、`gradle.properties`、`res/**`；忽略 `build/`、`.gradle/`、生成的 `assets/tauri.conf.json`、`jniLibs/**/*.so`。`minSdk` 必须在首次 `tauri android init` 前设为 26。
- **MSRV**：`gui/` 的 `rust-version` 随 Tauri 2.13 升到 1.92；Linux 根 workspace 不受影响。
- **回归**：Windows CI 继续构建/测试，作为 v0.2 不回归的门禁；Android CI 独立。

### 19.9 打包、签名与分发

- **产物**：只发 `arm64-v8a` APK（不发 AAB、不发 `x86_64`、不做模拟器）；自签名侧载。
- **CI 工具链**：JDK 17、Android SDK `platforms;android-37.0`、Build-Tools `37.0.0`、NDK `29.0.13846066`、runner `ubuntu-24.04`；只构建 `aarch64-linux-android`。
- **签名**：release keystore 生成一次；私钥 base64 存 GitHub Actions secret `ANDROID_KEYSTORE_BASE64`，解码到 `$RUNNER_TEMP`；仓库只提交公开证书/指纹。本地开发用 debug 签名；PR 构建 debug（无需 secret），tag 时由 CI 用 release key 签名。
- **版本**：`versionCode = 1`、`versionName = 0.3.0`、`applicationId = com.p2pnet.android`。
- **校验**：`zipalign -c -P 16 -v 4` 在 `apksigner` 之前；`apksigner verify --verbose --print-certs` 并比对指纹；解包后对每个 `.so` 跑 `llvm-readelf -Wl`，要求 `align >= 2**14`。
- **资产**：`p2p-net-v0.3.0-android-arm64.apk` + `SHA256SUMS`；Release notes 明确“自签名、侧载、Android 17 真机验证、Android 14–16 未真机验证”。
- **密钥丢失**：无法以同一包名覆盖更新；只能卸载旧版（丢数据）或换包名。文档必须写明。

### 19.10 实现票图

规格锁定后，实现票进入 `p2p-net/issues/`，按以下依赖推进：

| 票 | 内容 | 依赖 |
| --- | --- | --- |
| 065 | 平台中立 GUI runtime 接缝（预因子） | 无 |
| 066 | Android 空壳与配置向导 | 065 |
| 067 | Android CI 构建与签名基线 | 066 |
| 068 | 启动 VPN 与 TUN fd | 066 |
| 069 | Android 进程内引擎接入 | 068 |
| 070 | Android 配置与配对控制面 | 069 |
| 071 | Android 首连与 ping | 070 |
| 072 | Android 多成员、TCP/UDP 与 MTU | 071 |
| 073 | Android 后台生命周期 | 071 |
| 074 | Android 权限与网络切换 | 071 |
| 075 | Android 诊断导出 | 071 |
| 076 | Android 17 真机验收 | 067、072、073、074、075 |
| 077 | Android `v0.3.0` 发布与文档收口 | 076 |

依赖图：

```text
065 → 066 → {067, 068}
068 → 069 → 070 → 071
071 → {072, 073, 074, 075}
{067, 072, 073, 074, 075} → 076 → 077
```

- 065–075 可部分并行；076 必须等 067 与 072–075 全部关闭；077 必须等 076 真机通过。
- CI 只证明构建/单测/打包；真机证据只认 §19.11 的 Android 17 真机清单。

### 19.11 验收矩阵

#### 19.11.1 环境

- 一台真实 Android 17（API 37）arm64-v8a 手机；不做模拟器。
- 对端至少覆盖真实 Linux x86_64（v0.1.0）与真实 Windows 10/11 x64（v0.2.0）各一次；LAN 与至少一种 NAT 场景。
- 记录：日期、设备型号、Android build、网络类型、命令、脱敏日志、结果；未执行不勾选，部分通过写“部分通过”。

#### 19.11.2 必测项

1. 安装、同 key 覆盖升级、卸载；卸载后配置/日志/凭证清理。
2. 创建网络；加入网络；两个方向都能配对。
3. 与 Linux CLI 双向 ping/TCP/UDP。
4. 与 Windows GUI 双向 ping/TCP/UDP。
5. MTU 1160 生效；1100 字节 DF ping 通过，1400 字节被拒绝。
6. 只加 `10.77.0.0/24` 路由；默认路由与 DNS 前后不变。
7. VPN 授权拒绝：不启动；授权撤销：停止并显示未运行。
8. `ACCESS_LOCAL_NETWORK` 拒绝：允许启动 + 持续降级提示；授权后同 LAN 直连可用；撤销后降级。
9. `POST_NOTIFICATIONS` 拒绝：FGS 仍运行，通知不可见但任务管理器可见。
10. 任务划掉后 VPN 继续；重新打开 App 重附着并正确显示状态。
11. 系统杀进程后 VPN 结束；重新打开显示未运行，可手动重启并重新配对。
12. Wi-Fi↔蜂窝基本切换：peer 行重连/恢复，不崩溃、不静默丢状态。
13. 前台服务通知出现；“断开”操作停止 VPN 并清理。
14. 诊断 ZIP 导出/分享成功；脱敏检查通过。
15. APK 16 KiB 校验通过；`.so` 对齐；安装启动正常。
16. 无 root 依赖；不请求 root/Termux。

#### 19.11.3 不属于验收

- Android 14–16 的真机通过声明；模拟器结果；性能/吞吐基准（只记录观察值）。
- Always-on VPN、开机自启、进程被杀自动恢复、per-app VPN、Play Store、默认路由/全隧道。

### 19.12 未验证项

以下全部【未验证】，由实现票 066–072 与 §19.11 真机验收覆盖；在写入 `docs/STATUS.md` 前不得对用户宣称可用。

| 项 | 风险/说明 | 验证点 |
| --- | --- | --- |
| `AsyncFd` 注册 VpnService fd | 理论可 poll，真机未测 | fd 注册、唤醒、取消、关闭 |
| `detachFd` 读写/短写 | 包语义与 Java/PFD 生命周期 | 双向数据面、short write、EBADF |
| `specialUse` FGS | Android 14–17 的启动/类型/subtype 行为 | 启动、通知、停止、任务管理器 |
| `ACCESS_LOCAL_NETWORK` | 拒绝/授权/撤销对同 LAN 的影响 | `pm grant/revoke`、EPERM、公网路径 |
| 网关映射与网关识别 | 启用 PCP/NAT-PMP/UPnP 后，Android 是否识别物理网关、是否回环 | 严格 NAT、同 LAN、切换、映射创建/撤销 |
| `addDisallowedApplication(self)` | App 自身 socket 是否完全绕过 VPN | QUIC/STUN/网关映射 socket 路径 |
| 网络切换 | 重建 socket/会话的时序与恢复 | Wi-Fi↔蜂窝、切换中断开/恢复 |
| `ActivityRequested` | WebView 重建后的重附着与对账 | 任务划掉后重开、事件缺口 |
| `START_STICKY` | 无 fd/配置时的重启行为 | 服务重启、状态显示 |
| 16 KiB 页 | `.so` 对齐与 16K 设备启动 | `llvm-readelf`、`zipalign -P 16`、真机启动 |
| `aws-lc-sys`/`ring` 构建 | 编译时间、NDK 兼容、`.so` 体积 | CI 构建日志与产物 |
| `platforms;android-37.0` | AGP `compileSdk 37` 的解析 | 真实 Gradle 构建 |
| dialog content URI / SAF | 诊断导出与文件选择 | 分享、content URI、写入 |
| `netdev` Android 权限 | 网卡/网关枚举是否可用 | 真机网络诊断 |
| Windows v0.2 回归 | 双目标重构是否破坏 Windows | Windows CI + 真机 smoke |

### 19.13 版本、文档与发布门禁

- **版本**：Android App = `v0.3.0`；Windows 保持 `v0.2.0`；Linux CLI 保持 `v0.1.x`；`p2p-sdk` rev 不变。
- **文档口径**：在 §19.11 真机验收通过前，README/ARCHITECTURE/ARTIFACTS/AGENTS/STATUS 只能写“v0.3 规格已定、实现中/未发布”，不得提供 Android 下载或宣称可用。
- **发布门禁**：§19.11 必测项在 Android 17 真机全部通过；CI 构建 APK 且 16 KiB/签名校验通过；`docs/STATUS.md` 记录证据；之后才打 `v0.3.0` tag 并创建 Release。
- **发布说明**：明确自签名、侧载、Android 17 真机验证、Android 14–16 未真机验证；密钥丢失需卸载重装。

