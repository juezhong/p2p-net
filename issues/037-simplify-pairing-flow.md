---
id: 037
title: 简化配对流程（严格分阶段）
status: closed
blocked_by: [034, 035, 036]
blocks: [015]
assignee: Claude Code
---

# 简化配对流程（严格分阶段）

## 背景

rc.6 实测的完整流程需要：

1. A：`reserve` 生成短凭证；
2. C：`config init` 粘贴凭证、拿回执；
3. A：`reserve ack` 粘贴回执；
4. A：`invite` 生成连接 INVITE；
5. C：`join` 粘贴 INVITE。

用户确认：

- 接受 `reserve ack` 成功后**直接生成并打印连接 INVITE**，A 不再单独执行 `invite`；
- 需要“邀请新成员”菜单向导；
- **严格分阶段**：config 阶段只做 config，不能出现连接阶段内容；连接阶段同理。

## 目标

1. **config 阶段（只做 config）**
   - A：`reserve` 只生成 `p2pjoin1:` 短凭证与加入方 config init 步骤；不出现 `join`、连接 INVITE、SDK 文本。
   - C：`config init` 只粘贴短凭证、写本机地址/roster、打印 `p2pack1:` 回执；不出现连接阶段内容；不需要 root/引擎。
   - A：`reserve ack` 只校验回执、写 `Acknowledged`；**然后**生成连接 INVITE 属于连接阶段输出，必须明确分隔，不能把 config 步骤混进去。
   - `reserve ack` 成功后直接打印该地址的连接 INVITE（连接阶段内容），并说明“让对方启动引擎后 `join` 粘贴”；不再要求 A 单独 `invite`。
   - 若 A 想稍后生成，保留 `invite <IP>`（票 034：不分配地址，只复用预留）。

2. **连接阶段（只做连接）**
   - A：`reserve ack` 输出连接 INVITE；只输出可复制粘贴的文本和一句“让对方 `join` 粘贴”。不打印配置地址、不打印 config 凭证/回执。
   - C：启动引擎后 `join` 只粘贴连接 INVITE；不出现 config 凭证/回执/`config init` 提示。
   - `invite`/`join` 不重新分配地址（票 034）。
   - 不把连接 INVITE 写入配置/日志；配置阶段不保存 SDK 信任。

3. **“邀请新成员”菜单向导**
   - 交互菜单提供向导，内部复用 `reserve` → `reserve ack` → 生成 INVITE；每一步都落盘、可取消、失败关闭。
   - 向导只负责串联与提示，不隐藏地址冲突/多预留选择；多个预留时必须让用户显式选。
   - 不新增后台自动连接/自动信任；连接仍由用户显式 `join` 触发。

4. **加入方不再多一步**
   - C 的最短路径：`config init`（粘短凭证，拿回执）→ 启动引擎 → `join`（粘连接 INVITE）。
   - 不在 `config init` 里要求连接 INVITE，也不把连接 INVITE 存进配置；两阶段严格分离。
   - 若未来要实现“少粘贴一次”，必须单独设计并证明不破坏“配置/连接分离、不持久化信任”。

5. **推荐流程（4 次用户动作）**
   1. A `reserve`（拿短凭证）
   2. C `config init`（粘短凭证，拿回执）
   3. A `reserve ack`（粘回执，直接拿连接 INVITE）
   4. C `join`（粘连接 INVITE）
   相比原来少一次 A 的 `invite`，且地址始终一致。

6. **测试/验收**
   - 推荐流程端到端（actor/loopback）：A `reserve`(.2) → C 配置(.2) → A `reserve ack` → 输出连接 INVITE → C `join` 成功；无 `.4` 重分配。
   - `reserve ack` 输出中 config 阶段内容与连接阶段内容明确分隔；`invite`/`join` 不含 config 关键词，`reserve`/`config init` 不含连接关键词。
   - 多个预留/多个加入方：向导与裸命令都要求显式选择，不静默选错。
   - 配置阶段仍不需要 root；连接阶段仍需引擎/TUN。
   - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖票 034/035/036；不改“无自动过期/无租约”。
- 真实双机/三机验收仍归票 015。

## Resolution

- 分支：`feat/037-simplify-flow`；合并提交 `a2d8b50`（`--no-ff`）合入 `feat/v0.1-rc6`；最终审查修复 tip `8739420`。
- 提交：`0522ae6`（actor：`reserve ack` 成功复用同一地址生成连接 INVITE）、`4ed2bc0`（严格分阶段输出与“邀请新成员”向导）、`d82f5c9`（4 步流程文档）。
- 结果：推荐流程为 A `reserve` → C `config init` → A `reserve ack`（粘回执，打印连接 INVITE）→ C `join`；不再单独 `invite`，地址始终一致；`reserve ack` 输出显式分隔配置阶段与连接阶段，并说明复用同一地址不重分配；INVITE 生成失败不回滚 `Acknowledged`；离线 ack 只输出配置阶段并提示启动引擎后 `invite <IP>`；向导每步落盘、可取消，多预留必须显式选择，不自动连接/信任。
- 审查修复：引擎 ack 增加“复用同一地址，不重新分配”；SPEC §11.4 加入 wizard 并澄清离线下一步文案。
- 测试：同票 034 命令全绿；唯一用例 460，0 failed；新增 ack 生成 INVITE、端到端 join、无 `.4` 重分配、阶段文案隔离、多预留向导选择、回执错配拒绝等覆盖。
- 残余：交互式 `reserve ack` 会等待 REPLY（与旧 `invite` 一致），脚本/子命令立即返回；真实双机/三机归票 015。
