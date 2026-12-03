---
id: 059
title: Tauri GUI：添加成员、配对与 peer 行
status: in-progress
blocked_by: [058]
blocks: [060, 063]
assignee: Claude Code
---

# Tauri GUI：添加成员、配对与 peer 行

## 目标

在已运行的 Windows GUI 里完成“添加成员”全流程：邀请方创建/复用预留、展示 `p2pjoin1:`、粘贴 `p2pack1:`、生成连接 INVITE、粘贴 REPLY；加入方粘贴 INVITE、生成 REPLY；成功后在 peer 行显示连接状态，并能断开/重新配对。与 Linux v0.1.0 真机互通。

## 交付

- 添加成员入口：邀请新成员 / 粘贴连接邀请（二选一，无默认）；“高级：手动配对”逃生口。
- 邀请方：选择活跃预留（单条也显式点选）或新建；`Reserve`/`ReserveNew`；一次性 `p2pjoin1:`；`ReserveAck` 校验地址归属；一次性连接 INVITE；可对同一预留重新生成；粘贴 REPLY → `Pair`/`SubmitReply`。
- 加入方：粘贴连接 INVITE；本机地址不匹配时提示邀请方用同一预留地址重新生成；一次性 REPLY；等待对方确认。
- 取消配对保留预留；无应用层超时；比较码自动确认、不显示 6 位码；配对成功后才进入 Connected。
- peer 行：Idle/Pairing/Connecting/Connected/Reconnecting/Failed/Closed；显示 IP/显示名/RTT/收发/丢弃/`last_failure`；行内断开（二次确认）、重新配对；单个 peer 失败不把全局判死。
- 一次性文本不进入快照；WebView 重建后的再生成动作由 060 完整补齐，本票至少如实提示“文本已丢失”。
- 状态机/组件测试；mock pairing backend；真机走真实 Wintun/SDK。

## 验收

- [ ] 真实 Win10/11 x64 ↔ Linux v0.1.0 双向：Windows 邀请/Linux 加入，Linux 邀请/Windows 加入；`p2pjoin1:`→`p2pack1:`→`INVITE`→`REPLY` 全链路。
- [ ] TUN 上 ping/TCP/UDP 双向通；peer 行显示 Connected 与统计。
- [ ] 断开此成员、断开全部、重新配对、取消配对保留预留均正确；单个 peer 失败不判死全局。
- [ ] 显式选择：只有一条预留/peer 也必须点选；无数字菜单。
- [ ] 一次性文本不落盘、不进快照；重建后提示如实。
- [ ] 状态机/组件测试通过；Linux 测试不回归。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --target x86_64-pc-windows-msvc
cargo tauri build
# 真机
ping 10.77.0.2
nc -vz 10.77.0.2 12345
# Linux 端使用 v0.1.0 CLI 配对
```

## 真机/CI 边界

- CI 可覆盖状态机、mock 配对、一次性文本与显式选择；**真实 SDK 打洞、Wintun 数据面、与 Linux 的 INVITE/REPLY 必须真机**。
- 不使用 netns/loopback/虚拟机冒充 Windows 真机。
- 边界/恢复/诊断/离线 `.1` 预留归 060；最终 21 项验收归 063。

## 备注

- 本票是 Windows GUI 的核心用户路径；不新增 wire 格式或 SDK rev。

## 结果（2026-12-03，仅有源码；真机未验证）

- 已实现：添加成员入口二选一（无默认）+ 高级手动配对逃生口；邀请方显式预留选择（单条也点选）/`Reserve`/`ReserveNew`、一次性 `p2pjoin1:`、`p2pack1:` 地址归属校验后 `ReserveAck`、一次性连接 INVITE、同预留重新生成、粘贴 REPLY 后 `SubmitReply` + 自动 `Confirm`；加入方粘贴 INVITE 时校验本机地址、`JoinInvite` + 自动 `Confirm`、一次性 REPLY、无应用层超时、可取消。
- peer 行：7 个子状态、IP/显示名/RTT/收发/丢弃/`last_failure`/`remote_left`/未持久化、行内重新配对/取消配对/断开（二次确认）、断开全部；单个 peer 失败不改变全局 `running`，不进入引擎错误。
- 一次性文本只走 `engine-event`，不进入快照或磁盘；缺口/实例变化清空并如实提示丢失，仅连接阶段提供重新生成邀请；凭证恢复留 060。
- 测试：`p2p-net-gui-core` 81 项（含 19 项 mock 配对后端/peer 行）、前端 vitest 46 项（含 19 项配对模型）；Linux fmt/clippy、Windows-GNU clippy 通过。
- 未验证：真实 Windows↔Linux v0.1.0 双向 `p2pjoin1:`→`p2pack1:`→`INVITE`→`REPLY`、真实 SDK 打洞、Wintun/TUN 数据面、真实断线/重连/重新配对、UAC 后 GUI 操作；归 063 与 015。
