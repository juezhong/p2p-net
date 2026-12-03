---
id: 038
title: 裸 invite 优先活跃预留并列出候选
status: closed
blocked_by: []
blocks: [015]
assignee: Claude Code
---

# 裸 invite 优先活跃预留并列出候选

## 背景

rc.7 真机测试：A（`10.77.0.1`）与 B（`10.77.0.2`）首次配对成功；B 退出后 A 执行裸 `invite`：

```text
错误: ... 本机没有可复用的地址预留；连接阶段不分配地址。请先在 config 阶段执行 reserve ... 再用 invite <IP> 复用该地址；对已配置 peer 可直接 invite <IP>
```

A 已有持久成员 `.2`，但必须手输 `invite 10.77.0.2` 才能重新配对。票 034 的“连接阶段不分配地址”是正确的，但裸 `invite` 只查活跃 `Acknowledged` 预留，从不考虑已配置 peer，导致最常见的“重新邀请已知成员”没有零参数路径。

## 现状

- `create_invite(None)` → `reuse_invite_address(None)` 只接受唯一活跃本地 `Acknowledged` 预留，否则报错。
- 配对成功后预留删除、peer 持久化；`invite <IP>` 可复用已配置 peer。
- 错误文案只提示 `reserve`，没有利用已有成员信息。
- `peers`/`status` 对已配置但未连接的 peer 显示“未连接/未信任（空闲）”。

## 目标

1. **候选解析优先级**（在 actor 串行路径内完成，actor 是唯一权威）：
   - **第一优先：活跃本地 `Acknowledged` 预留。** 只要存在，裸 `invite` 只在预留中选择，不与已配置成员混列。
     - 恰好一个：直接复用，并打印“复用 `.2`（半确认预留）”。
     - 多个：列出地址、类型、显示名（票 039 实现后）与状态，要求显式选择；空行取消。
     - 仅存在 `Offered`（尚未回执）：不作为候选，提示先 `reserve ack`。
   - **第二优先：仅在没有任何活跃 `Acknowledged` 预留时，使用 `config.peers`。**
     - 恰好一个：直接复用，并打印“复用 `.2`（已配置成员）”。
     - 多个：列出并显式选择。
   - **0 个候选**：返回可操作错误，分别说明“新成员先在 config 阶段 `reserve`/`reserve ack`”和“当前没有已配置成员可重新邀请”。
   - 永远不分配新地址；选择阶段不修改 `reservations.toml`/`config.toml`，也不启动配对会话。
2. **已连接的 peer**：仍列入候选但标注“已连接”；选中后要求二次确认，避免误断当前会话。取消时不创建任何会话。
3. `invite <IP>` 保持不变：显式选择已配置 peer 或活跃本地预留；未配置/未预留仍返回 `PeerNotConfigured`（退出码 2）。
4. 选择与创建分离：CLI 只负责展示与收集选择，最终 `Pair { peer, CreateInvite }` 由 actor 重新校验；不得基于 CLI 的过期快照直接建会话。
5. **文案与帮助**：
   - `invite` 帮助说明“优先复用活跃预留；没有预留时列出已配置成员；不分配新地址”。
   - 错误文案根据实际候选动态生成，不再只提示 `reserve`。
   - `peers`/`status` 对已配置但未连接的成员改为“已配置、当前未连接（可 `invite` 重新配对）”。
   - README 中的邀请/重连示例同步。
6. **测试**：
   - 活跃预留 + 已配置 peer 并存：裸 `invite` 选预留，不列 peer。
   - 单个/多个预留：自动复用/显式选择；空行取消且不建会话、不改文件。
   - 无预留 + 单个 peer：自动复用；多个 peer：列表选择。
   - 无候选：错误同时给出“新成员 reserve”和“没有已配置成员”两条路径。
   - `invite <IP>` 行为不变；未配置地址仍拒绝。
   - 选择已连接 peer：二次确认；取消不建会话。
   - 全过程不新增预留、不改变任何地址；不出现 `.3`/`.4` 之类的新分配。
7. **文档**：SPEC §8.1/§9.1/§11/§11.1、README 命令说明与流程示例。

## 交付

- actor 候选查询/解析、CLI 列表与选择、动态文案与帮助。
- 上述测试与文档。

## 验收

- 复现 rc.7 场景：B 断开/重启后，A 裸 `invite` 直接选中 `.2`（或从列表选择），无需手输 IP，地址不变。
- 有活跃预留时始终优先预留，不与 peer 混选。
- 无新地址分配、无静默选择。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 与票 039 配套：039 提供显示名；038 在名称为空时只显示 IP。
- 不改“无自动过期/无租约”；真实双机回归仍归票 015。

## Resolution

- 分支：`feat/038-invite-candidates`；提交 `d4b130d`（actor 两级候选解析与 CLI 选择）、`c93e074`（零候选查询返回 actor 可操作错误）；合并 `b7fe2a6` 合入 `feat/v0.1-rc6`。
- 结果：裸 `invite` 先取本机 owner 的活跃 `Acknowledged` 预留（存在时不混入已配置成员），无此类预留才取 `config.peers`；单候选自动复用，多候选编号列出地址/显示名/类型/状态并要求显式选择，空行取消，已连接 peer 需二次确认；新增只读 `Command::QueryInviteCandidates`，选择阶段不写 `reservations.toml`/`config.toml`、不建会话、不分配地址，最终 `Pair { peer, CreateInvite }` 由 actor 复核；`invite <IP>` 与未配置地址拒绝行为不变。
- 审查修复：`371d75f`（合并 `3ef80ab`）统一候选显示名净化、去除重复状态行/零候选文案与冗余字段、补齐旧引擎提示与取消/拒绝决策测试。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 492，0 failed / 0 ignored。
- 残余：新 CLI 裸 `invite` 依赖 `QueryInviteCandidates`，旧引擎需先停止（SPEC/README 已注明）；候选快照与最终 `Pair` 之间若候选消失，由 actor 复核报错；真实双机 rc.7 场景（B 断开后裸 `invite` 重连）仍归票 015。
