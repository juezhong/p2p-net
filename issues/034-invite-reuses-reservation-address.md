---
id: 034
title: 连接阶段 invite 不再分配或推荐地址
status: closed
blocked_by: []
blocks: [015, 037]
assignee: Claude Code
---

# 连接阶段 invite 不再分配或推荐地址

## 背景

rc.6 真实双机测试：

1. A `reserve` 分配 `.2`，C `config init` 写成 `.2`；
2. A 误再执行 `reserve`，多出 `.3`；
3. A `reserve ack` 确认 `.2`；
4. A 执行**裸 `invite`**，输出 `已分配地址: 10.77.0.4`、`给你的地址: .4`；
5. C `join` 失败：`INVITE 分配给 .4，但本机配置为 .2`。

用户明确：**连接阶段的 `invite` 不能再带推荐配置 IP**。地址在 config 阶段已经确定，连接阶段只负责建立连接，不应再分配或推荐地址。

## 发现

- 裸 `invite` 走 `Actor::resolve_invite_address(None)`（`crates/net-core/src/actor.rs:1436` 附近），总是从持久 peer + 活跃预留中取“下一个空闲地址”，因此跳过 `.2` 分配 `.4`。
- `invite <IP>` 已经支持本地活跃预留（`self.reservations.find_local(peer)`，同文件 `1455-1460`），但 `reserve ack` 没有提示，裸 `invite` 也不会自动选已确认预留。
- `invite` 输出 `已分配地址/给你的地址`；INVITE 信封（`p2pnet1:` JSON）仍带 `assigned_ip`，`join` 用它要求本机配置等于该值。这就是连接阶段仍在“推荐配置地址”。
- 连接成功后 `commit`/roster 合并逻辑已经存在（票 032/033），可以复用；不需要连接阶段重新分配地址。

## 目标

1. **`invite` 不再分配地址**
   - `invite <IP>`：`IP` 必须是已配置 peer，或本机活跃预留（`Offered`/`Acknowledged`）；直接复用该地址，不调用 `next_address_with_reserved`。
   - 裸 `invite`：
     - 若恰有一个本地 `Acknowledged` 预留：用它；
     - 若有多个活跃预留：列出地址，要求 `invite <IP>`，不静默选择；
     - 若没有活跃预留：返回可操作错误，提示先在 config 阶段 `reserve`/`reserve ack`（或对已配置 peer 用 `invite <IP>`），**不再自动分配新地址**。
   - 删除/废弃 `Command::CreateNewInvite` 的“分配新地址”语义；地址分配只由 `reserve` 路径使用。
   - 这必须发生在 actor 串行命令循环内，不能只改 CLI。

2. **INVITE 信封不再携带推荐配置地址**
   - 新编码的 `p2pnet1:` 信封不再包含 `assigned_ip`（或保留字段但明确非权威、不打印；优先直接移除）。
   - `join` 使用本机配置的 `virtual_ip` 作为自身地址；校验：
     - 信封中的邀请方 `ip` 与本机已知 peer/roster 一致；
     - `roster` 同一 /24、去重、包含邀请方与本机地址；
     - SDK 配对文本有效。
   - 旧信封（含 `assigned_ip`）仍可解码兼容；若旧值与本机配置不一致，返回可操作错误，说明“连接阶段不分配地址，请让邀请方使用同一预留地址重新 `invite`”，不得建议加入方 `config set-address` 改号。
   - SPEC §9.1/§9.7 与信封字段说明同步。

3. **连接阶段输出只保留复制粘贴**
   - `invite` 不打印 `已分配地址`、`给你的地址`、`已用` 等配置性信息；只输出连接 INVITE 文本和一句“让对方 `join` 粘贴”。
   - 不打印 config 阶段提示（短凭证、config init 等）；这些只属于 config 阶段（票 036）。
   - `join` 只提示粘贴连接 INVITE；不提示 config 凭证/回执。

4. **`reserve ack` 的下一步**
   - 成功后提示 `invite`（票 037 会进一步自动生成 INVITE），并说明会复用同一个地址，不会重新分配。
   - 多个预留时提示 `invite <IP>` 与 `reserve list`。

5. **测试**
   - `reserve` .2 → `reserve ack` .2 → 裸 `invite`：INVITE 不含 `assigned_ip`、不打印 `.2/.4` 配置推荐；`join` 用本机 `.2` 成功（模拟/loopback）。
   - `invite <IP>` 对活跃预留复用；对未配置/未预留地址返回 `PeerNotConfigured`；裸 `invite` 无预留时返回“请先 reserve”，不再分配。
   - 多个 `Acknowledged`：裸 `invite` 拒绝并要求显式选择；选择正确。
   - 旧信封含 `assigned_ip`：匹配时兼容，不匹配时给出“邀请方重新 invite”而不是改本机地址。
   - 连接成功后 peer/roster 持久化、预留清理仍按 032/033。

## 验收

- 连接阶段不再出现任何新的配置地址；A 的 INVITE 不会把 C 的 `.2` 改成 `.4`。
- 按日志顺序重放：A `reserve`(.2) → C `config init`(.2) → A `reserve ack` → A 裸 `invite` → C `join`，连接成功。
- `invite` 输出只有连接阶段需要复制粘贴的内容。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖票 033 的预留持久化；与 035（config 模式 reserve）、036（语法/文案）、037（流程简化）配套。
- 不改预留生命周期（无自动过期）；真实双机验收归票 015。

## Resolution

- 分支：`feat/034-invite-no-allocate`；合并提交 `e798a9f`（`--no-ff`）合入 `feat/v0.1-rc6`；最终审查修复 tip `8739420`。
- 提交：`1f66679`（actor/分配：`invite` 只复用已配置 peer 或活跃本地预留，裸 `invite` 仅用唯一 `Acknowledged`，多预留/无预留拒绝）、`844a076`（连接阶段输出去除配置性地址）、`0b4b612`（SPEC 同步）。
- 结果：`invite` 不再调用分配器；新 INVITE 信封为 `{sdk, ip, roster}`，不含 `assigned_ip`；`join` 使用本机 `virtual_ip` 并校验 roster 含邀请方与本机；旧 `assigned_ip` 信封仅解码兼容，不一致时提示邀请方用同一预留地址重新 `invite`。连接阶段只输出可复制粘贴文本与一句 `join` 提示。
- 审查修复：`force_new` 改为 `ReserveMode`；空 peer 表时要求 legacy 派生地址匹配，否则要求先 `config init` 粘贴短凭证；相关文案去重。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 460，0 failed（Linux x86_64，`source env.sh`）。
- 残余：真实双机/三机验收归票 015。
