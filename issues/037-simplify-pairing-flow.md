---
id: 037
title: 简化配对流程，减少 invite/join 手工命令
status: open
blocked_by: [034, 035, 036]
blocks: [015]
assignee: Claude Code
---

# 简化配对流程，减少 invite/join 手工命令

## 背景

rc.6 实测的完整流程需要：

1. A：`reserve` 生成短凭证；
2. C：`config init` 粘贴凭证、拿回执；
3. A：`reserve ack` 粘贴回执；
4. A：`invite` 生成连接 INVITE；
5. C：`join` 粘贴 INVITE。

用户反馈 `invite`/`join` 太繁琐，希望减少命令和输入。票 034 修地址复用，票 035 让 config 阶段可生成凭证，票 036 修语法/帮助；本票只做流程合并与默认动作。

## 目标

在**不改变安全边界**（配置阶段不建立信任；连接阶段仍由 SDK 认证）的前提下，减少一次邀请方的命令和一次粘贴：

1. **`reserve ack` 直接给出连接阶段 INVITE（推荐）**
   - 校验回执、写 `Acknowledged` 后，若该地址满足生成条件，直接生成并打印该地址的连接阶段 INVITE；提示 C 启动引擎后用 `join` 粘贴。
   - A 不再需要单独执行 `invite`。若 A 想稍后生成，可保留 `invite <IP>`。
   - 实现可复用票 034 的“复用预留地址”路径；INVITE 有效期是 SDK 侧的，不引入应用层超时。

2. **裸 `invite` 自动选唯一 `Acknowledged` 预留**
   - 作为 `reserve ack` 不自动生成时的兜底；多个预留时列出并要求 `invite <IP>`（票 034）。

3. **加入方减少一次粘贴（可选，需评估）**
   - `config init` 已经输出回执；启动引擎后 `join` 仍需要粘贴 INVITE。
   - 评估是否能在 `config init` 时把“待连接”状态写入本机（只写地址/预留，不存 SDK 信任），启动后由用户只粘一次 INVITE；不把长 INVITE 写入配置或日志。
   - 若无法在不破坏“配置与连接分离/不持久化信任”的前提下减少，保持现状并说明原因。

4. **一键/菜单式流程（可选）**
   - 在交互菜单提供“邀请新成员”向导：生成凭证 → 等回执 → 生成 INVITE，内部复用 `reserve`/`reserve ack`/`invite`，但每条仍然落盘、可取消、不隐藏地址冲突。
   - 不新增后台自动连接/自动信任；所有连接仍由用户显式触发。

5. **验收流程**
   - 推荐路径：A `reserve` → C `config init` → A `reserve ack`（打印 INVITE）→ C `join`；A 不再单独 `invite`。
   - 地址与配置阶段一致；不出现 `.4` 与 `.2` 冲突。
   - 多个预留/多个加入方时不会静默选错；仍需显式选择。
   - 配置阶段仍不需要 root；连接阶段仍需引擎/TUN。
   - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 需要用户确认的点

- 是否接受“`reserve ack` 成功后自动生成连接 INVITE”（推荐），还是希望保持显式 `invite` 但自动复用地址？
- 是否需要在交互菜单加“邀请新成员”向导，还是保持命令式？
- 加入方是否愿意在 `config init` 后仍粘贴一次连接 INVITE（当前安全边界），还是希望进一步自动化（需要额外设计，不能把 SDK INVITE 写入配置/日志）。

## 备注

- 依赖票 034/035/036；不改变“无自动过期/无租约”。
- 真实双机/三机验收仍归票 015。
