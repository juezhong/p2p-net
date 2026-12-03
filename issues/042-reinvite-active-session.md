---
id: 042
title: 修复裸 disconnect 旧配置与重新邀请活动会话
status: open
blocked_by: [040, 041]
blocks: [043]
assignee: Claude Code
---

# 修复裸 disconnect 旧配置与重新邀请活动会话

## 背景

rc.8 真机测试暴露出三个相互关联的交互缺陷：

```text
p2p-net> invite
复用 .2（已配置成员）
错误: 引擎返回错误：pairing error: peer 已有活动会话；请先执行 disconnect，再重新配对

p2p-net> disconnect
错误: 配置里没有 peer；请先用 `p2p-net config init` 生成配置，再用 `invite` 配对
```

1. **裸 `disconnect` 使用启动时的旧配置**：交互进程在配对前加载 `config.toml`（peer 表为空），配对成功后引擎已持久化 `.2`，但 `select_peer` 仍用旧 `NetworkConfig`，于是报“配置里没有 peer”。`peers` 查询引擎所以能看到 `.2`，两者不一致。
2. **活动会话无法重新邀请**：peer 处于 `Reconnecting`（或 `Connected`/`Connecting`）时，`Pair { CreateInvite }` 被 actor 以 `AlreadyConnected` 拒绝；票 038 虽对 `Connected` 候选要求二次确认，但确认后仍直接发 `Pair`，并没有先断开，实际必然失败。`Reconnecting` 候选根本不确认就自动选中并报错。
3. **错误提示不可执行**：错误让用户执行裸 `disconnect`，而裸 `disconnect` 又因第 1 点失败；也不提示用名称。

本票依赖票 040（对端自动离线）与票 041（名称与实时解析）；不重复实现它们。

## 目标

1. **裸 `disconnect` 改用实时状态**：
   - `pairing::disconnect` 不再读取 CLI 启动时的 `NetworkConfig`，改为查询引擎 `QueryStatus` 的 `peers` 列表（已配置 peer）。
   - 零个 peer：报“引擎中没有已配置 peer；请先用 invite/join 建立连接”（不得再提示 `config init`）。
   - 一个 peer：直接断开；多个：列出 `10.77.0.2 (老王)` 并要求显式选择；`0`/越界/非数字仍然拒绝。
2. **重新邀请活动会话**：
   - 裸 `invite` 的候选会话状态为 `Connecting`、`Connected` 或 `Reconnecting` 时，必须二次确认（说明“重新邀请会先断开现有会话”）；`Connected` 与 `Reconnecting` 一视同仁，不再自动跳过。
   - 确认后先发送 `Disconnect { peer }`（票 040 会顺带通知对端），成功后再发送 `Pair { peer, CreateInvite }`；断开失败则停止并显示错误，不继续创建会话。
   - 拒绝或空行取消时不得发送任何 `Disconnect`/`Pair`，不得改变会话、配置或预留。
   - 交互式显式 `invite <目标>` 对活动会话也走同一确认流程；非交互 `p2p-net pair --create` 保持非交互语义，不弹问，但错误需可操作。
   - `Pairing` 状态不要求断开（actor 允许重新生成 INVITE）；若 actor 仍拒绝，按错误提示处理。
3. **可操作错误与显示**：
   - 裸 `invite` 单候选的“复用 …”行改用完整显示（`10.77.0.2 (老王)`），不再只打印 `.2`。
   - actor 的 `AlreadyConnected` 错误文案包含 peer 地址；CLI 在交互模式下补上具体建议：`请先执行 disconnect 10.77.0.2`（有名称时同时给出 `disconnect 老王`）。
   - 裸 `disconnect` 的选择列表与确认提示统一显示名称和 IP。
4. **并发/复核**：
   - `Disconnect` 与 `Pair` 之间 actor 仍是唯一权威；若期间会话状态变化导致 `Pair` 失败，按实际错误返回，不回滚已经完成的断开（这是用户确认过的操作）。
   - 不新增应用层超时，不改变配对取消语义。
5. **测试**：
   - 决策测试：候选为 Idle/Closed 不需要确认；Connecting/Connected/Reconnecting 需要确认；拒绝/取消不产生动作；确认产生“Disconnect → Pair”顺序。
   - CLI 快照测试：启动配置为空、引擎快照有一个 peer 时，裸 `disconnect` 能选中该 peer（回归旧配置缺陷）。
   - actor 集成：已连接或重连中的 peer 先 `Disconnect` 再 `Pair CreateInvite` 成功；仅 `Pair` 仍被拒绝。
   - 单候选与多候选列表包含名称；名称歧义/未知名称沿用票 041 的错误。
6. **文档**：SPEC §9.5/§11.4、README 的重新配对示例；说明活动会话重新邀请会先断开并由对端自动关闭。

## 交付

- 实时快照选择、活动会话确认/断开/重新邀请、错误与显示修复、测试与文档。

## 验收

- rc.8 场景：B 退出后 A 裸 `invite` 不再报 `已有活动会话`；若 B 是崩溃/断网导致 `Reconnecting`，A 确认后自动先断再邀请，一次操作完成。
- 引擎有 peer、CLI 启动配置为空时，裸 `disconnect` 正常列出并可断开 `.2`。
- 拒绝确认不会断开任何会话；取消不会创建会话。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖 040 的 `Disconnect`/`GoingAway` 与 041 的名称解析；真实双机回归归票 015。
