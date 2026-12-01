---
id: 004
title: 两 netns + veth + 两 TUN 端到端测试
status: open
blocked_by: [002, 003, 005]
blocks: [009]
assignee:
---

# 两 netns + veth + 两 TUN 端到端测试（M2）

依据：[docs/SPEC.md](../docs/SPEC.md) §12.1、§13 M2。

## 目标

用真实 SDK、真实内核 TUN、真实路由在两个隔离网络命名空间中验证数据面；这是 v0.1 自动化证据的上限，**不能**替代真实双机验收。

## 交付

`crates/net-core/tests/netns_e2e.rs`（可加 `tests/support/` 工具模块）：

1. 测试入口在 `P2PNET_TEST_IN_NETNS` 未设置时，用 `unshare -Urn --map-root-user <current_exe> --exact <test> --nocapture` 重入；缺少 `unshare`/`ip`/`nsenter` 或 userns 被禁用时显式 skip 并打印原因。
2. 在 userns 内：
   - 创建 veth pair；用子进程 `unshare -n <exe> --node A|B <...>` 启动两个节点进程，再用 `ip link set <veth> netns <pid>` 把两端分别移入；节点自行配置 veth（`10.0.0.1/24`、`10.0.0.2/24`）、lo、TUN（`10.77.0.1/24`、`10.77.0.2/24`）与子网路由。
   - 两节点通过临时文件/Unix socket 交换 `Pairing` 信封（INVITE → REPLY → 确认），建立 `QuicDatagramLink` 与 `spawn_data_plane`。
   - 节点 A 在 `10.77.0.1` 启动 TCP listener 与 UDP socket；节点 B 连接/发包；节点 A 回包；结果写回父进程并断言。
   - 用 `nsenter -t <pid> -n ping`（`iputils-ping` 不可用时 skip 该子断言并注明）验证双向 ICMP。
   - 发送超过有效 MTU 的包，断言被丢弃且进程不崩溃。
   - 结束后断言两个 netns 内的 TUN 接口与/子网路由消失。
3. 超时与清理：整个用例 120 s 超时；无论成败都 kill 子进程、删除 veth；失败时输出脱敏日志（不含公网地址）。

## 验收

- 在本机（Linux 5.4，允许 userns）真实执行并通过；若某个子断言因工具缺失被 skip，必须在测试输出与 Resolution 中写明。
- 不得用 loopback 或 mock 代替 SDK/内核路径；不得把 skip 写成通过。
- `cargo test --workspace`、clippy、fmt 通过。

## 备注

- 已知可用配方（本环境已实测）：`unshare -Urn` + `unshare -n sleep` + `ip link set <veth> netns <pid>` + `nsenter -t <pid> -n ...`。
- 若 SDK 在 veth 私有地址上无法建立直连，这是真实缺陷：记录候选/诊断与失败原因，不得绕过；必要时拆出后续票。
- 不使用 `ip netns add`（需要初始 userns 的 mount 权限）。
