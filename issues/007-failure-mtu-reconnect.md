---
id: 007
title: 失败语义、MTU、重连与清理
status: closed
blocked_by: [003, 005, 006]
blocks: [008, 009]
assignee: Claude Code
---

# 失败语义、MTU、重连与清理（M3）

依据：[docs/SPEC.md](../docs/SPEC.md) §5.4、§5.5、§6.4、§6.5、§7.4、§9.4、§10。

## 交付

1. 超大包与 ICMPv4（SPEC §5.2）：
   - 目的 peer 已知且包长 > 有效 MTU：`drop_too_large`；若内层 IPv4 的 DF=1 且源地址属于本地虚拟子网，按 RFC 792 构造 ICMPv4 Type 3 Code 4（含原 IP 头 + 前 8 字节、正确校验和）写回 TUN；不得分片。
   - 单元测试：校验和、截断长度、DF=0 不生成、非本地源不生成。
2. 重连语义（SPEC §6.4、§9.4）：
   - `Reconnecting` 期间最多缓冲 50 ms，之后丢弃并计数（`drop_reconnecting`，新增到 `LinkStats` 与 status）。
   - generation 变化：重置本窗口统计、重算有效 MTU、广播 `PeerState`；发送队列按 50 ms 缓冲规则处理（超时丢弃并计入 `drop_reconnecting`，未超时的包在重连成功后继续发送），不无条件清空。同步更新 003 中“generation 清空队列”的测试。
   - 只有 `ManagedLinkPhase::AuthenticationFailed`/`Stopped` 映射为 `Failed`；SDK 无限退避期间保持 `Reconnecting`，不自行重拨。
3. MTU 守卫：
   - 有效 MTU < 576 → 该 peer 进入 `Failed`，错误 `TransportError::MtuTooSmall`；不静默降级。
   - `max_datagram_size() == None` → `DatagramUnsupported`（005 已建链时拦截，本票补运行时失效路径）。
4. 路由/权限/清理：
   - 路由已存在且不指向本接口 → `RouteError::Conflict`；指向本接口视为可复用并记录。
   - `SIGINT`/`SIGTERM`、正常退出、panic 捕获都走同一清理路径；清理失败打印人工命令，不静默。
   - 崩溃（SIGKILL）后重启不接管同名接口（002 已实现 DeviceBusy，本票验证）。
5. 错误映射补全：`NetError` 类别 → 退出码（SPEC §10.1）；`run` 模式下单 peer 失败不改变进程退出码，TUN 致命错误才退出。
6. 测试：
   - ICMP 构造与 DF/源地址分支。
   - 用 `tokio::time::pause` 覆盖 50 ms 缓冲边界与丢弃计数。
   - MockLink 断链/重连：generation 递增、队列清空、统计重置、状态事件顺序。
   - 在内核测试（userns）中验证：同名接口 DeviceBusy、路由冲突、退出后无残留（复用 002 工具）。

## 验收

- `cargo test --workspace`、clippy、fmt 通过。
- 新增测试真实覆盖上述分支；不得只测 happy path。
- SPEC 若发现与 SDK 行为不符（例如重试耗尽不存在），先改 SPEC 再改代码。

## 备注

- 不实现日志脱敏、doctor、systemd（008）。
- 真实 NAT 断网/切网只能手工记录；自动化证据仅证明状态机与缓冲逻辑。

## Resolution

- 分支：`worktree-agent-a1c8aa0a899779eec`（tip `9fc1f5d`），以 `--no-ff` 合并进 `feat/v0.1-implementation`。
- 合并提交：`0942cd4179a44fc99e9bc140f48e860925f05b95`（`merge: ticket 007 failure mtu reconnect cleanup`）。
- 验证：`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo test --workspace` 全绿，共 112 个测试：net-core 单元 95（含 ICMP 构造、MTU 守卫、50 ms 重连缓冲/丢弃/统计重置用例）、netns_e2e 1、quic_loopback 1、tun_kernel 1、net-cli 单元 8、cleanup 1（真实二进制 userns 内 SIGINT + SIGKILL）、config_check 4、run_dry_run 1；doc-tests 0。
- 偏差说明：
  - 50 ms 重连缓冲在截止前保留队列；到达/超过截止时丢弃并计入 `drop_reconnecting`，重连成功的新 `Connected` generation 会冲刷存活包；generation 变化重置窗口统计，因此成功重连后 `drop_reconnecting` 归零。
  - 每 peer 的 `MtuTooSmall`/`DatagramUnsupported` 将该 peer 置为 `Failed` 并停止该 peer，不改变 `run` 进程退出码（仅致命 TUN 错误退出 3）。
  - actor 现在接受 engine 上报的 `Failed`，并清空其 transport/deadline。
  - ICMPv4 frag-needed 仅对 DF=1 且源地址属于本地子网的内层包构造，并异步写回；sink 写失败视为致命。
  - `tests/cleanup.rs` 在 userns 中启动真实二进制，验证 SIGINT 清理接口/路由/socket 与 SIGKILL 后内核清理；仅当 `/dev/net/tun` 不可用时打印原因并跳过。
