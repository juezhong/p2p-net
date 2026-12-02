---
id: 015
title: 真实多机手工验收（rc.3）
status: open
blocked_by: [022]
blocks: []
assignee: 用户
---

# 真实多机手工验收（rc.3）

依据：[docs/SPEC.md](../docs/SPEC.md) §12.2、[docs/STATUS.md](../docs/STATUS.md) §7。

## 交付

由用户在独立 Linux x86_64 机器上执行，使用 rc.3 的 `musl` 产物：

1. 免 root 配置：普通用户 `p2p-net config init` / `config path` / `config show`，确认写在 `~/.config/p2p-net/`、属主正确；`sudo p2p-net` 读取同一路径；无配置的 `sudo p2p-net` 只提示先运行 `config init`。
2. 单层交互：`config init` 选择创建/加入后，`sudo p2p-net` 首次启动直接进入 INVITE 或 REPLY/比较码流程，不再询问角色；命令式菜单可用。
3. LAN 直连：交互式配对 → `ping` → `iperf3` TCP/UDP → `status --json`。
4. 至少一种真实 NAT（家用路由）下重复第 3 项。
5. 顺序地址：同一节点连续邀请，确认 `.2/.3/.4`；离线节点地址保留，新节点取下一个；重启节点沿用原地址；确认地址耗尽提示（`.1` 固定创建方，`.2`–`.254` 共 253 个可加入地址，地址簿含自身最多 254 个；目标 2–5 台）。
6. 三节点介绍：B、C 分别与 A 手工配对后，确认 B-C 自动建链（无需人工交换 B/C 的 INVITE/REPLY），B-C 直接 `ping`；断开 A 后 B-C 仍直连；确认 A 未转发数据。
7. 防火墙丢弃两端 UDP，确认 `NoDirectPath`（退出码 4），无中继回退。
8. 拔网/切网：进入 `Reconnecting`，恢复后 `Connected` 且 generation 递增。
9. 超大包：`ping -s 1400 -M do`，不崩溃、不黑洞，检查计数。
10. 路由/DNS 未变；SIGINT/SIGTERM 后 TUN、路由、控制 socket 无残留。

## 验收

- 把日期、内核、网络类型、命令、脱敏日志、结果写回 `docs/STATUS.md` §7。
- 任何失败单独开票，附最小复现与日志；不得用 CI/netns 结果替代。
