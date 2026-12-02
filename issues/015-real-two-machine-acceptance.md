---
id: 015
title: 真实双机手工验收（rc.2）
status: open
blocked_by: [014]
blocks: []
assignee: 用户
---

# 真实双机手工验收（rc.2）

依据：[docs/SPEC.md](../docs/SPEC.md) §12.2、[docs/STATUS.md](../docs/STATUS.md) §7。

## 交付

由用户在两台独立 Linux x86_64 机器上执行，使用 rc.2 的 `musl` 产物：

1. LAN 直连：交互式初始化/配对 → `ping` → `iperf3` TCP/UDP → `status --json`。
2. 至少一种真实 NAT（家用路由）下重复第 1 项。
3. 防火墙丢弃两端 UDP，确认 `NoDirectPath`（退出码 4），无中继回退。
4. 拔网/切网：进入 `Reconnecting`，恢复后 `Connected` 且 generation 递增。
5. 超大包：`ping -s 1400 -M do`，不崩溃、不黑洞，检查计数。
6. 路由/DNS 未变；SIGINT/SIGTERM 后 TUN、路由、控制 socket 无残留。
7. 可选：3 节点 full mesh。

## 验收

- 把日期、内核、网络类型、命令、脱敏日志、结果写回 `docs/STATUS.md` §7。
- 任何失败单独开票，附最小复现与日志；不得用 CI/netns 结果替代。
