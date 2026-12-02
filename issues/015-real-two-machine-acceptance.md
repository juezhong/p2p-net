---
id: 015
title: 真实多机手工验收（rc.5）
status: open
blocked_by: [028]
blocks: []
assignee: 用户
---

# 真实多机手工验收（rc.5）

依据：[docs/SPEC.md](../docs/SPEC.md) §12.2、[docs/STATUS.md](../docs/STATUS.md) §7、票 [028](028-verify-local-no-release.md) 的本地验证记录。

## 交付

由用户在独立 Linux x86_64 机器上执行。优先使用本地构建的 `target/release/p2p-net`（或后续 rc.5 产物）；当前不发布、不下载 Release 资产。

1. 免 root 配置：普通用户运行 `p2p-net config init`（唯一角色选择点）。邀请方只写本机 `.1` 与空 peer 表；加入方只输入邀请方分配的地址（`.2`–`.254`），不粘贴 INVITE。确认 `config.toml` 为 0600、新建目录为 0700，且目录中**只有 `config.toml`**，没有 `pending-*`。`config path` / `config show` / `config check` 正常，不出现“待办”。
2. 启动只进菜单：运行 `sudo p2p-net`（或 `sudo p2p-net --config PATH`），确认打印配置路径与来源后**直接进入命令菜单**；不自动生成 INVITE、不分配地址。无调用者配置时只打印“先用普通用户运行 `p2p-net config init`”，不写 `/etc` 或 root 配置。
3. LAN 直连：邀请方在菜单执行 `invite`，得到 INVITE 与分配给对方的地址；加入方在菜单执行 `join` 并**只粘贴一次 INVITE**，得到 REPLY；邀请方粘贴 REPLY；双方核对 6 位比较码并确认。成功后加入方提示“地址簿已从 INVITE 导入”，双方地址簿一致。随后 `ping`、`iperf3` TCP/UDP，记录 `p2p-net status --json`。
4. 至少一种真实 NAT（家用路由）下重复第 3 项。
5. 顺序地址：同一邀请方连续 `invite`，确认分配 `.2/.3/.4` 并只在配对成功后持久化；取消一次邀请后再次 `invite` 仍分配同一地址；离线节点地址保留，重启沿用原地址；新节点取当前最大末位 `+1`；确认地址耗尽提示（`.1` 固定创建方，`.2`–`.254` 共 253 个可加入地址）。
6. 三节点介绍：B、C 分别与 A 手工配对后，确认 B-C 自动建链（无需人工交换 B/C 的 INVITE/REPLY），B-C 直接 `ping`；断开 A 后 B-C 仍直连；确认 A 未转发数据。B 完成 roster 同步后邀请 C（或第四个节点）应得到连续正确地址。
7. 地址不匹配：加入方配置地址与 INVITE 的 `assigned_ip` 不一致时，确认错误提示包含 `config set-address <ADDR>`；在尚未加入（peer 表为空）时能纠正，已有 peer 后拒绝修改。
8. 防火墙丢弃两端 UDP，确认 `NoDirectPath`（退出码 4），无中继回退。
9. 拔网/切网：进入 `Reconnecting`，恢复后 `Connected` 且 `session_generation` 递增；无法恢复时明确 `Failed`。
10. 超大包：`ping -s 1400 -M do`，不崩溃、不黑洞，检查计数。
11. 路由/DNS 未变；SIGINT/SIGTERM 后 TUN、路由、控制 socket 无残留。

## 验收

- 把日期、内核、网络类型、命令、脱敏日志、结果写回 `docs/STATUS.md` §7；未执行项不得勾选。
- 任何失败单独开票，附最小复现与日志；**不得用 CI、netns 或 loopback 结果替代真实多机证据**。
