---
id: 034
title: 连接阶段 invite 必须复用配置阶段预留地址
status: open
blocked_by: []
blocks: [015, 037]
assignee: Claude Code
---

# 连接阶段 invite 必须复用配置阶段预留地址

## 背景

rc.6 真实双机测试暴露了配置阶段与连接阶段脱节：

1. 邀请方 A 执行 `reserve`，生成 `p2pjoin1:` 凭证并分配 `.2`；
2. 加入方 C 在 `config init` 粘贴凭证，本机配置为 `.2`；
3. A 误再执行一次 `reserve`，又分配了 `.3`；
4. A 用 `reserve ack` 确认 `.2` 的回执；
5. A 执行**裸 `invite`**，得到分配给 `.4` 的连接阶段 INVITE；
6. C 用 `join` 粘贴该 INVITE，失败：
   `INVITE 分配给 .4，但本机配置为 .2；请退出正在运行的引擎，运行 config set-address 10.77.0.4...`

C 的配置没有错；错在连接阶段没有复用配置阶段已经确认的 `.2`。

## 发现

- `Actor::resolve_invite_address(None)`（`crates/net-core/src/actor.rs:1436` 附近）在裸 invite 时总是从“已持久化 peer + 活跃预留”中取**下一个空闲地址**（`roster::next_address_with_reserved`），不会选择已有的本地 `Acknowledged`/`Offered` 预留。于是 `.2` 被跳过，分配 `.4`。
- `invite <IP>` 分支已经支持本地活跃预留：`self.reservations.find_local(peer).is_some()`（同文件 `1455-1460`）会返回该地址并进入连接。也就是说 `invite 10.77.0.2` 本来就能工作，但：
  - `reserve ack` 成功后只打印“地址 10.77.0.2: 半确认”，没有给出下一步命令；
  - 裸 `invite` 是用户最自然的下一步，却走了“重新分配”分支；
  - 菜单/帮助没有说明“已确认预留要用 `invite <IP>` 复用”。
- `join` 的地址不匹配错误让加入方去 `config set-address .4`，这是错误的修复方向；应让邀请方用正确地址生成 INVITE。
- `invite` 输出“已用: .1, .4”没有把 `.2/.3` 的预留单独展示，用户无法判断 `.2` 为什么没被用。

## 目标

1. **裸 `invite` 优先复用已确认预留**
   - 若恰有一个本地 `Acknowledged` 预留：直接用它生成连接 INVITE，不再分配新地址。
   - 若没有 `Acknowledged`、但有本地 `Offered`：列出这些半预留，要求 `invite <IP>` 明确选择，避免把“还没回执的预留”误当成目标。
   - 若有多个 `Acknowledged`：列出地址，要求 `invite <IP>` 选择。
   - 只有在没有任何本地活跃预留时，才按现有规则分配下一个地址（新成员）。
   - 这必须发生在 actor 内（串行命令循环），不能只改 CLI 默认值，避免并发/绕过控制面。

2. **`reserve ack` 给出明确下一步**
   - 成功后打印：连接阶段用 `invite 10.77.0.2`（或裸 `invite` 自动选中）生成 INVITE，并说明不会重新分配地址。
   - 若同时存在多个半预留/半确认，提示 `reserve list`（见票 036）与 `invite <IP>`。

3. **`invite <IP>` 语义明确**
   - 接受本机 `Offered`/`Acknowledged` 预留，复用其 nonce/地址；
   - 拒绝把未预留的任意同子网地址当成新预留（保持现有 `PeerNotConfigured`）；
   - 连接成功后按票 033/032 的既有顺序提交 peer/roster，并清理该地址的预留。

4. **`join` 错误文案**
   - 地址不匹配时，除说明本机配置外，明确建议：请邀请方在**同一预留地址**上执行 `invite <你的地址>`，而不是让加入方改配置。
   - 若本机地址来自配置阶段凭证，提示不要用 `config set-address` 改号，除非确认邀请方已取消原预留。

5. **测试**
   - `reserve` → `config init`（模拟加入方）→ `reserve ack` → 裸 `invite`：INVITE 的 `assigned_ip` 等于配置阶段地址，不是下一个空闲地址。
   - 两个本地 `Acknowledged`：裸 `invite` 拒绝并要求 `invite <IP>`；显式命令命中正确地址。
   - 只有 `Offered` 没有 `Acknowledged`：裸 `invite` 不静默复用，列出并要求显式选择。
   - `invite <IP>` 对活跃预留可复用；对未预留地址仍 `PeerNotConfigured`。
   - 连接成功后预留被提交/清理，重复 `invite` 不会再次分配同一地址。

## 验收

- 按 rc.6 日志的真实顺序：A `reserve`（.2）→ C `config init`（.2）→ A `reserve ack` → A 裸 `invite`，得到的 INVITE 分配 `.2`；C `join` 不再出现 `.4` 地址冲突。
- 用户不需要记住 IP，也不需要手动改加入方配置。
- 存在多个预留时不会静默选错；错误提示明确给出 `invite <IP>`。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖票 033 的预留持久化与三态；不改预留生命周期（仍无自动过期）。
- 流程进一步简化见票 037；CLI 语法/帮助见票 036。
- 真实双机验收仍归票 015。
