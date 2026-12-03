---
id: 015
title: 真实多机手工验收（rc.10）
status: open
blocked_by: []
blocks: []
assignee: 用户
---

# 真实多机手工验收（rc.10）

依据：[docs/SPEC.md](../docs/SPEC.md) §12.2、[docs/STATUS.md](../docs/STATUS.md) §7，以及票 [040](040-graceful-offline-notice.md)/[041](041-peer-local-names.md)/[042](042-reinvite-active-session.md)/[044](044-control-message-id-dedup.md)/[045](045-graceful-leave-reliable-delivery.md)/[046](046-drop-counter-semantics.md)/[047](047-release-rc10.md) 的新行为。

## 交付

由用户在独立 Linux x86_64 机器上执行。优先使用 `binarys/net/rc.10/` 的 musl 产物（静态，跨发行版），或本地构建的 `target/release/p2p-net`；不要把 CI、netns 或 loopback 结果当作真实多机证据。

1. **免 root 配置**：普通用户运行 `p2p-net config init`（唯一角色选择点）。邀请方选 1，只写本机 `.1` 与空 peer 表；加入方选 2，粘贴邀请方给的 `p2pjoin1:` 短凭证（不需要知道或输入 IP），得到本机地址与 `p2pack1:` 回执。确认 `config.toml` 为 0600、新建目录为 0700；目录中不应有 `pending-*`；`config path/show/check` 正常。
2. **启动只进菜单**：`sudo p2p-net`（或 `--config PATH`）打印配置路径与来源后直接进入命令菜单，不自动生成 INVITE、不分配地址；无调用者配置时只打印引导，不写 `/etc` 或 root 配置。
3. **LAN 直连**：邀请方在菜单 `reserve`，把 `p2pjoin1:` 凭证发给加入方；加入方 `config init` 选 2 粘贴凭证并回传 `p2pack1:` 回执；邀请方 `reserve ack` 粘贴回执（或 `wizard` 串联），得到连接阶段 INVITE；加入方启动引擎后 `join`，**只粘贴一次 INVITE**；双方自动确认（不再有 6 位比较码人工核对）。成功后加入方提示“地址簿已从 INVITE 导入”，双方 `peers` 地址簿一致。随后 `ping`、`iperf3` TCP/UDP，记录 `p2p-net status --json`。
4. **真实 NAT**：至少一种家用路由/NAT 下重复第 3 项。
5. **地址预留**：同一邀请方连续为新成员 `reserve`，确认 `.2/.3/.4` 顺序分配；`invite` 只复用地址、不分配新地址；配对取消/失败不释放预留，也没有自动过期/租约；离线 `reserve` 仅限初始 `.1` 且尚无 peer；已有 peer 的节点必须启动引擎并完成 roster/预留同步后才能分配。
6. **三节点介绍**：B、C 分别与 A 手工配对后，确认 B-C 自动建链（无需人工交换 B/C 的 INVITE/REPLY），B-C 直接 `ping`；断开 A 后 B-C 仍直连；确认 A 未转发业务数据。
7. **地址不匹配**：加入方始终使用 `config init` 写入的本机地址；INVITE 的地址簿不包含本机地址时，确认错误提示让邀请方使用同一预留地址重新生成 INVITE，且不会自动修改本机配置。仅在尚未加入（peer 表为空）时可用 `config set-address <ADDR>` 纠正。
8. **优雅退出自动离线**：B 正常 `quit` 停止引擎后，所有已连接 peer 都应自动关闭该会话并停止重连；A 在下一次 `status`/`peers`/空行刷新时看到“对端已离线（可 invite 重新配对）”，**不需要先手动 `disconnect`**，裸 `invite` 的候选列表中出现 `.2`。**必须重复一次**：重新 `invite`/`join` 建立第二次会话后，B 再次正常 `quit`，A 仍须在秒级内自动离线，不得停在 `Reconnecting`（rc.9 的实际缺陷）。A 主动 `disconnect 10.77.0.2` 时，B 也应自动关闭并显示“对端已断开本连接”。对端崩溃/拔网不得误判为“对端已离线”，应在可接受时限内进入 `Reconnecting`；当前检测时限与终止出口分别见票 049/050。
9. **本机名称**：`peers rename 10.77.0.2 老王`（或 `peers rename <旧名> 老王`）后，`peers`/`status`/候选列表显示 `10.77.0.2 (老王)`；`invite 老王`、`disconnect 老王` 与使用 IP 等价；重启引擎后名称仍在；对方看到的名字不受影响。构造两个同名 peer，确认命令解析报歧义并列出 IP，不静默选择；`peers rename ... --clear` 后回退为无名称（对端下次 roster 可能重新填入 hostname）。
10. **显式候选选择**：配置 5 个成员时，裸 `invite` 必须列出 5 个带 IP + 名称 + 类型的编号项，不选就不连接，不存在默认项；空行取消。裸 `disconnect` 只列当前活动会话（Connected/Reconnecting/Connecting/失败/已连接但未持久化），即使只有一个也要求选择；空行取消且不断开。活动会话不出现在 `invite` 候选；显式 `invite <活动 peer>` 返回 `AlreadyConnected`，只提示精确的 `disconnect <IP|名称>`，不会自动断开。
11. **NoDirectPath**：防火墙丢弃两端 UDP，确认 `NoDirectPath`（退出码 4），无中继回退。
12. **拔网/切网**：进入 `Reconnecting`，恢复后 `Connected` 且 `session_generation` 递增；无法恢复时明确 `Failed`。对端引擎重启后的恢复语义按票 050 的结论验收。
13. **超大包**：`ping -s 1400 -M do`，不崩溃、不黑洞，检查计数。
14. **清理**：路由/DNS 未变；SIGINT/SIGTERM 后 TUN、路由、控制 socket 无残留。

## 验收

- 2026-12-03 rc.10 真机进展（Ubuntu ↔ Fedora，LAN）：用户完成两次 `quit` 后对端秒级自动离线、A 主动 `disconnect` 后 B 自动关闭、重建会话与名称/候选选择（通过）；`SIGKILL` 对照暴露票 049，`Reconnecting` 的实际恢复边界待票 050。其余步骤尚未执行，不得勾选。
- 2026-12-03：用户决定不再等待崩溃检测/重连终止窗口的真机测试，发布 v0.1.0（仅 Linux x86_64）。该正式发布不代表本票全部通过；崩溃/重连时延、重启不重配、真实 NAT、三机等仍须按本票执行。
- 把日期、内核、网络类型、命令、脱敏日志、结果写回 `docs/STATUS.md` §7；未执行项不得勾选。
- 任何失败单独开票，附最小复现与日志；**不得用 CI、netns 或 loopback 结果替代真实多机证据**。
- rc.9 真实双机验收发现了票 044–046 三类缺陷；修复并入 rc.10 后，本票按 rc.10 重新执行。rc.9 已合并到 `main`（merge `bc6336f`），但不再作为本票的验收基线。
