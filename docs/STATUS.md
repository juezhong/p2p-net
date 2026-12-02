# p2p-net 状态交接

> 本文件是 v0.1 状态的权威记录。更新时间：**2026-12-02**。

## 2026-12-02：v0.1.0-rc.1 发布准备（SDK 已发布，CI/Release 接入）

- `p2p-sdk` 依赖从本地 `file://` URL 切换为 `https://github.com/juezhong/p2p-sdk` + `rev = e2f5cfb…`，`Cargo.lock` 已同步；干净 checkout 不再需要本地 SDK 检出。SDK 的 ADR-0004 已合入其 `main`，GitHub CI 全绿。
- 新增 `.github/workflows/build-binaries.yml`（Linux x86_64 gnu + musl）和 `.github/workflows/release.yml`（`v*` tag 发布、生成 SHA256SUMS）；`ci.yml` 继续跑 fmt/clippy/test。产物命名见 `docs/ARTIFACTS.md`。
- 发布 tag：`v0.1.0-rc.1`，GitHub Release 标记为 prerelease。
- 发布资产已下载复验：SHA256 全部匹配；`linux-x86_64-musl` 在旧 glibc 主机上可直接运行 `--version`。`linux-x86_64-gnu` 在 Ubuntu 24.04 构建，要求 `glibc ≥ 2.38`，旧主机请用 musl。
- 本地复验（2026-12-02，Linux x86_64，从 GitHub rev 构建）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（**150 passed / 0 failed / 0 ignored**）、`cargo build --locked --release --workspace` 全部通过。`netns_e2e` 真实执行；超大包子断言仍按原记录 SKIP。
- **仍未验证**：真实两台 Linux（LAN/NAT/CGNAT/对称 NAT）、真实防火墙下的 `NoDirectPath`、拔网/切网重连、systemd 实际部署。Release 产物只证明可构建、可启动，不证明真实网络可用。

## 1. 基线与结论

| 项 | 值 |
| --- | --- |
| 分支 | `main`（`feat/v0.1-implementation` 已合并；发布 tag `v0.1.0-rc.1`） |
| 验收基线 tip | tag `v0.1.0-rc.1`（发布提交的 `main` HEAD） |
| 阶段 | **v0.1 代码完成，自动化测试通过，预编译产物已发布；真实双机手工 Gate 未执行。** |
| 验证环境 | Linux 5.4.0-150-generic x86_64；rustc 1.100.0；cargo 1.100.0；GitHub Actions `ubuntu-latest`（CI/Release） |
| SDK | `p2p-sdk` **0.2.0** @ `e2f5cfb`，GitHub（`https://github.com/juezhong/p2p-sdk`） |

`Cargo.toml` 现使用 `https://github.com/juezhong/p2p-sdk` + 固定 `rev`（`e2f5cfb30d79e61e9d18c188b45fa699529bf6da`），`Cargo.lock` 锁定同一 rev，干净 checkout 可直接构建。之所以不用 `path` 依赖：`cargo fmt --all` 会格式化本地 path 依赖并改写 SDK 检出，而 git 源与发布形态一致（该问题在验收时发现并修复，见 `3dbae44`；URL 切换见 2026-12-02 记录）。

**结论边界**：自动化测试只在单机 namespace/loopback 内证明数据面与生命周期；它不证明真实双机、真实 NAT、跨平台或生产权限模型。本文件未把任何 skip 或 namespace 结果写成真实双机成功。

## 2. 已实现能力

- **TUN 生命周期**（`crates/net-core/src/tun.rs`）：Linux `tun` 0.7，创建/地址/MTU/子网路由校验，`into_split` 读写半边；Drop 与进程退出清理，路由冲突显式报错；`preflight` 与 `CAP_NET_ADMIN` 检测。
- **QUIC DATAGRAM 链路**（`crates/net-core/src/sdk_link.rs`）：基于 `p2p-sdk` 0.2.0 的已认证连接，`max_datagram_size()` 契约检查，`TransportTuning` 仅覆盖 DATAGRAM 缓冲；SDK 状态映射到 `LinkState`。
- **手工配对**（`crates/net-core/src/pairing.rs`）：INVITE/REPLY 信封编解码、比较码、虚拟 IP 与 peer 匹配校验、稳定错误分类；v0.1 不持久化身份/信任。
- **数据面**（`crates/net-core/src/engine.rs`、`packet.rs`）：每 peer 任务、IPv4 解析与目的路由、每 peer 256 包队列（第 257 包丢最旧）、链式 MTU = min(配置 MTU, DATAGRAM 上限) 且不低于 576、DF 包超 MTU 时回送 ICMPv4 frag-needed、未知目的/坏包/超限统计。
- **失败语义与重连缓冲**：50 ms 重连窗口、截止后丢弃并计入 `drop_reconnecting`、generation 变化重置统计；`MtuTooSmall`/`DatagramUnsupported` 将 peer 置 `Failed`；TUN 读写致命错误退出 `run`。
- **CLI 与控制 socket**（`crates/net-cli/src/`、`crates/net-core/src/control.rs`）：`run/pair/peers/status/disconnect/doctor/config`；前台 `run` 提供 `$XDG_RUNTIME_DIR/p2p-net/control.sock`（0600），JSON Lines 协议、64 KiB 上限、坏 JSON 不致命、陈旧 socket 替换。
- **doctor、日志与部署**：`doctor` 检查 TUN、`CapEff`、同名接口、配置、控制 socket 与 DATAGRAM；tracing 结构化日志默认脱敏 IPv4/端口/配对文本；`packaging/p2p-net.service` 以 `User=p2pnet` + ambient `CAP_NET_ADMIN` 运行。

## 3. 自动化证据（本次真实执行）

所有命令均在本仓库工作树、上述基线 tip 上执行。

### 3.1 静态检查与构建

| 命令 | 退出码 | 输出要点 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 0 | 无输出 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | `Finished dev profile ... in 20.41s`；无 rustc/clippy 警告。仅有 `p2p-sdk` 清单的 cargo lint `missing [lints] to inherit [workspace.lints]`（依赖包 manifest 警告，非本 workspace 代码警告） |
| `cargo test --workspace` | 0 | 共 **150 passed / 0 failed / 0 ignored**（逐二进制见下表） |
| `cargo build --release` | 0 | `Finished release profile [optimized] ... in 41.60s`；产物 `target/release/p2p-net`（14 MB） |

### 3.2 测试逐二进制计数

| 测试二进制 | passed | 说明 |
| --- | --- | --- |
| `net-cli` 单元（`src/main.rs`） | 25 | CLI 解析、doctor、脱敏、状态 JSON 稳定性 |
| `tests/cleanup.rs` | 1 | userns 内启动真实二进制；SIGINT 与 SIGKILL 清理 |
| `tests/config_check.rs` | 4 | 缺文件/坏配置/合法配置/XDG 默认路径 |
| `tests/run_dry_run.rs` | 1 | userns 内 `run --dry-run` |
| `net-core` 单元（`src/lib.rs`） | 116 | 配置、状态机、队列、MTU/ICMP、重连、控制 socket、配对、脱敏 |
| `tests/netns_e2e.rs` | 1 | 双 netns + veth + 双 TUN + 真实 SDK |
| `tests/quic_loopback.rs` | 1 | 真实 SDK loopback 配对 + 双向 DATAGRAM |
| `tests/tun_kernel.rs` | 1 | userns 内真实 TUN 生命周期 |
| doc-tests `net-core` | 0 | 无文档测试 |
| **合计** | **150** | **0 failed / 0 ignored** |

说明：`cleanup`、`run_dry_run`、`netns_e2e`、`tun_kernel` 会通过 `unshare -Urn --map-root-user` 重入自身，因此日志中同一用例的 `test result` 行会出现“外层 + 内层”两次；这是同一测试的重入，不是额外测试，上表按唯一用例计数。

### 3.3 集成测试证明了什么

- `netns_e2e`（真实执行，未 skip）：两个 PID 保活的 netns 经 veth 连接；节点 A/B 创建真实 TUN，交换 `p2pnet1` 配对信封，**真实 SDK 握手/认证**后经 DATAGRAM 传输。日志证据：`real SDK pairing over veth ok; comparison codes match (678572); TCP echo ok; UDP reply ok`，`ICMP ping 10.77.0.2 across the tunnel: ok`。节点退出后父进程断言两个 netns 内 TUN 与 `10.77.0.0/24` 路由均消失。
- `quic_loopback`（真实执行）：真实 `p2p-sdk` 在 `127.0.0.1:0` + 空 STUN 完成 INVITE/REPLY、比较码一致、确认、双端并发建链；两个 `QuicDatagramLink` 双向收发 DATAGRAM，并断言 `max_packet_size() >= 576`。
- `tun_kernel`（真实执行）：userns 内创建真实 TUN，断言名称/MTU/地址/直连路由与 UDP↔TUN 双向收发，Drop 后接口与路由消失。
- `cleanup`（真实执行）：userns 内启动真实 `p2p-net run`；`SIGINT` 走 RAII 清理（路由/socket/接口），`SIGKILL` 后内核回收接口与路由。两者均断言无残留。
- `run_dry_run`、`config_check`：真实执行；`run --dry-run` 只做配置与 preflight，不创建 TUN/socket。

## 4. 显式 SKIP（不得当作通过）

本次测试运行中 **没有测试被 ignore**；唯一 skip 是 `netns_e2e` 的一个子断言：

```text
netns e2e: oversize sub-assertion SKIPPED: skipped:not reproducible through the kernel; covered by the 003 component test
netns e2e: oversize observation A[... server_received=2000B] B[... client_sent=2000B]
```

原因：内核会在数据面之前分片或拒绝超大包，netns 路径无法稳定观测本项目的超大包处理；该行为由 003 的组件测试（DF/非 DF、超有效 MTU、ICMP frag-needed、无黑洞）覆盖。该子断言**不是 pass**。

环境驱动的 skip（`unshare`/`ip`/`nsenter`/`/dev/net/tun` 缺失或禁止非特权 user namespace）在测试中会打印 `SKIP ...` 并说明原因；本次环境全部满足，未触发。若在 CI 或受限宿主机运行，请以 `--nocapture` 检查这些 SKIP。

## 5. 未验证项

以下项目**没有**被本次自动化或任何单机测试证明：

- 真实两台独立 Linux x86_64 机器经真实网络配对（LAN）。
- 至少一种真实 NAT（家用路由）场景；CGNAT、对称 NAT 的可达性。
- 防火墙阻断直连时 `NoDirectPath` 的真实触发形态（API 行为有测试覆盖，真实网络未实测）。
- 跨平台 CI；GitHub Actions 上的 userns/netns 可用性。
- 路径 MTU 与 `max_datagram_size()` 的真实分布（MTU 1160 对 DATAGRAM 上限余量很小）。
- SDK `UdpOwner` 单收包循环的吞吐/CPU/pps；大流量 TCP 表现。
- 3–8 节点 full mesh 的配对成本、并发稳定性与体验。
- 真实 systemd 部署（ambient capability、`/dev/net/tun`、journald、重启行为）。
- Android/macOS/Windows 平台；真实宿主 `rp_filter`、默认路由/DNS 不受影响的行为。
- 真实双机拔网/切网后的重连与失败分类（单机状态机与缓冲有测试，真实网络未实测）。

## 6. 发布阻塞

1. ~~SDK 未发布~~：已推送并合入 `p2p-sdk` `main`（`e2f5cfb`），其 GitHub CI 全绿。
2. ~~CI 无法运行~~：依赖已改为 GitHub URL + 固定 `rev`，干净 checkout 可构建。
3. ~~代码分支未推送~~：`feat/v0.1-implementation` 已合并到 `main`，tag `v0.1.0-rc.1` 通过 GitHub Actions 发布。
4. **v0.1 Gate 未闭环**：SPEC §1.2/§12.2 的真实双机手工项尚未执行（见下节）。

## 7. 手工验收清单（SPEC §12.2，均未勾选）

两台独立 Linux x86_64，各自配置互为对端（见 README 的 `config.toml` 示例）。以下命令在 `p2p-net` 已安装、`run` 正在运行的前提下执行；systemd 部署需加 `sudo -u p2pnet XDG_RUNTIME_DIR=/run`。

- [ ] **1. LAN 直连**：在 A/B 上 `p2p-net doctor`；完成 `pair --create/--join/--reply/--confirm`；`ping -c 4 10.77.0.2`；`iperf3 -s` / `iperf3 -c 10.77.0.2`；UDP：`iperf3 -s -u` / `iperf3 -c 10.77.0.2 -u -b 50M`；记录 `p2p-net status --json`。
- [ ] **2. NAT**：两台机器分别位于家用路由 NAT 后，重复第 1 步；记录脱敏日志与 `doctor` 输出。
- [ ] **3. 无直连路径**：在路由/主机防火墙临时丢弃两端之间全部 UDP（例如 `nft add rule inet filter output udp drop`）；重新配对/连接，确认 `p2p-net status --json` 或 `peers` 显示失败类别 `NoDirectPath`（退出码 4），且无任何中继回退；测试后删除规则。
- [ ] **4. 拔网/切网重连**：连接成功后 `sudo ip link set <physical> down`，确认进入 `Reconnecting`；恢复后确认回到 `Connected` 且 `session_generation` 递增；无法恢复时确认 `Failed` 而非静默黑洞。
- [ ] **5. 超大包**：`ping -c 1 -s 1400 -M do 10.77.0.2`（有效 MTU 1160），确认不崩溃、不黑洞；本机子网内 DF 包应得到 ICMP frag-needed，并核对 `status` 的丢包/错误计数。
- [ ] **6. 路由/DNS 与残留**：验收前后对比 `ip route`、`ip -6 route`、`cat /etc/resolv.conf`；确认默认路由与 DNS 未变；正常退出、`SIGINT`、`SIGKILL` 三种方式结束后，`ip link show p2pnet0` 与 `ip route show 10.77.0.0/24` 均无残留，控制 socket 已删除。
- [ ] **7. 3 节点 full mesh（建议）**：三台机器两两配对成功后互相 `ping` 与 TCP/UDP 测试；记录配对成本与稳定性。

记录格式：日期、内核版本、网络类型、命令、脱敏日志、结果；完成后写回本节并勾选。

## 8. 实现票

| 票 | 里程碑 | 范围 | 状态 |
| --- | --- | --- | --- |
| [001](../issues/001-workspace-skeleton.md) | M0 | workspace、配置/错误模型、SDK path 依赖 | closed |
| [002](../issues/002-linux-tun.md) | M1 | Linux TUN 生命周期 | closed |
| [003](../issues/003-packet-link-engine.md) | M1 | MockLink、IPv4、数据面引擎 | closed |
| [004](../issues/004-netns-e2e.md) | M2 | 双 netns + veth + 双 TUN 端到端 | closed |
| [005](../issues/005-quic-link-pairing.md) | M2 | QUIC DATAGRAM 链路与手工配对 | closed |
| [006](../issues/006-cli-run-pair-status.md) | M2 | `run/pair/status` 与控制 socket | closed |
| [007](../issues/007-failure-mtu-reconnect.md) | M3 | 失败语义、MTU/ICMP、重连缓冲、清理 | closed |
| [008](../issues/008-cli-complete-packaging.md) | M4 | CLI 补全、doctor/日志脱敏、systemd | closed |
| [009](../issues/009-acceptance-status.md) | Gate | 验收、状态与交接 | closed |

提交 SHA 见各票的 `## Resolution` 与 wayfinder tracker；本文件不编造 PR 链接。

## 9. 历史状态

- 2026-12-01 之前：规范完成、实现未开始；仓库只有文档与 LICENSE。该状态已被本文件取代。
- 2026-12-01：001–008 实现完成并合并；本文件记录 009 的验收结果。真实双机 Gate 仍待人工执行。
