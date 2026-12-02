---
id: 006
title: CLI run/pair/status 与控制 socket
status: closed
blocked_by: [002, 003, 005]
blocks: [007, 008]
assignee: Claude Code
---

# CLI run/pair/status 与控制 socket（M2）

依据：[docs/SPEC.md](../docs/SPEC.md) §6.2、§9、§10.1、§11。

## 交付

1. `crates/net-core/src/actor.rs`：引擎 actor。
   - 单任务串行消费 `Command`，广播 `Event`；持有 `NetworkConfig`、`DataPlaneHandle`、每个 peer 的 `Pairing`/`Arc<ConnectedTransportPeer>`/链路关闭句柄。
   - `Pair`：同一 peer 同时只允许一个配对；新配对先取消旧的；120 s 超时回到 `Idle` 并广播错误。
   - 配对成功且 `max_datagram_size` 可用 → `add_peer(QuicDatagramLink)`；事件按 SPEC §6.4 迁移。
   - `Disconnect`/`DisconnectAll`：shutdown 链路、移除 peer、状态 `Closed`；`DisconnectAll` 保留 TUN 与进程。
   - `QueryStatus`：返回 `StatusSnapshot`（引擎状态、每 peer 状态/generation/RTT（可得则填）/收发/丢弃/有效 MTU）。
2. `crates/net-core/src/control.rs`：本机 Unix socket 协议（JSON Lines，单行请求/单行响应，上限 64 KiB）：
   ```rust
   pub struct ControlRequest { pub command: Command }
   pub struct ControlResponse { pub ok: bool, pub events: Vec<Event>, pub error: Option<NetError>, pub status: Option<StatusSnapshot> }
   ```
   服务端 `serve(listener, handler)` 可注入假 handler 做单元测试；socket 权限 0600；启动前删除残留 socket（仅当确认为 socket）；退出时删除。
3. `crates/net-cli`：
   - `run [--config] [--tun-name] [--mtu] [--virtual-ip] [--dry-run]`：`--dry-run` 只做配置 + `preflight`，不建 TUN/socket，成功退出 0；正常模式创建 TUN、actor、控制 socket，等待 `SIGINT`/`SIGTERM`，走统一清理后退出。
   - `pair <PEER_IP> --create|--join <INVITE>|--reply <REPLY>|--confirm|--reject`：通过 socket 发送命令；INVITE/REPLY 与比较码只打印一次；`--join -` 从 stdin 读取；`--reject` 发送 `Confirm { accept: false }`。
   - `status`：人类可读输出（`--json` 留给 008）。
   - 参数覆盖规则按 SPEC §8.2；socket 不存在时报“先运行 p2p-net run”并退出 3。
4. 测试：
   - control 协议 roundtrip、超大行拒绝、坏 JSON 不 panic；CLI 参数解析。
   - actor 状态机：用假 Pairing/假 link 不可行时，至少覆盖命令前置校验（未知 peer、重复配对、disconnect 未连接 peer）。
   - `run --dry-run` 在 `unshare -Urn` 中（复用 002 的重入工具）用合法配置退出 0、非法配置退出 2。

## 验收

- `cargo test --workspace`、clippy、fmt 通过；`run --dry-run` 行为符合 SPEC。
- 不实现 `peers/disconnect/doctor/status --json`（008）与故障语义（007）。

## 备注

- CLI 不直接依赖 `p2p-sdk`/`quinn`；所有 SDK 调用留在 `net-core`。
- 控制 socket 不是网络服务：只允许本机同用户，不监听 TCP。

## Resolution

- 实现提交 `c023711`（分支 `worktree-agent-aee08e1168c4d1187`），以 `--no-ff` 合并入 `feat/v0.1-implementation`，合并提交 `96bca49c852238c536f59aae9bf93ac04b66b33f`（`96bca49`）。
- 测试：`cargo test --workspace` 全部通过，共 97 项：net-cli 单测 8、config_check 4、`run --dry-run` userns 1、net-core 单测 81、netns_e2e 1、quic_loopback 1、tun_kernel 1；`cargo fmt --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。`run_dry_run_in_userns`、`netns_e2e`、`tun_lifecycle_in_userns` 均真实执行并通过。
- 与设计文本的偏差：
  - 每 peer 链路通过 `DataPlaneHandle::remove_peer` 关闭；actor 为 RTT 持有 `Arc<ConnectedTransportPeer>`，经 `bootstrap.rtt()` 读取。
  - 未知 peer、未连接时 disconnect、重复的活动配对均使用 `NetError::Internal`（未新增错误变体）；对 Connecting/Connected 的 peer 重新配对需先 disconnect。
  - connect 成功结果回显在控制响应中，供 `pair --confirm` 展示；`run` 不打印提示与周期统计。
  - 控制 socket 的路径/权限/残留清理/64 KiB 上限与坏 JSON 韧性均有测试覆盖。
