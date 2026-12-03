---
id: 044
title: 控制消息 ID 跨引擎实例唯一化，修复重启后 GoingAway 被当作重放丢弃
status: closed
blocked_by: []
blocks: [047]
assignee: Claude Code
---

# 控制消息 ID 跨引擎实例唯一化，修复重启后 GoingAway 被当作重放丢弃

## 背景

rc.9 真实双机验收（2026-12-03）确认了一个可稳定复现的缺陷：加入方 B 重启后在第二次会话中正常 `quit`，B 日志明确记录了 `going_away_sent`，但邀请方 A 完全没有 `peer_left`，会话没有自动关闭；A 直到 120 秒后才进入 `Reconnecting`。

```text
# B（10.77.0.2）
05:49:29 peer connected ... session_generation=1
05:49:44 sent graceful leave notice ... event="going_away_sent" reason="shutdown"

# A（10.77.0.1）
05:49:29 peer connected
05:51:44 peer link lost its path; SDK is reconnecting
```

第一次会话（05:48:53）B 的 `going_away_sent` 被 A 正常接收并打印 `peer_left`；第二次走相同代码路径却丢失。根因不是发送失败，而是消息 ID 复用触发了 A 的重放过滤：

- `actor.rs:3766` 的消息 ID 是 `format!("{}-{}", virtual_ip, message_counter)`。
- `message_counter` 只存在内存里，每次启动从 1 开始（`actor.rs:471`），不持久化。
- B 每次启动后发出的控制消息序列相同：先 `Roster`（`10.77.0.2-1`），再 `GoingAway`（`10.77.0.2-2`）。
- A 的 `ControlDedup`（`introduction.rs:272`，容量 512，默认见 `introduction.rs:40`/`318`）按 `(from, msg_id)` 跨会话保留；`close_peer`（`actor.rs:2595`）不会清理它。
- `handle_control`（`actor.rs:2993`）在业务分发前先判重放；B 第二次的 `Roster` 与 `GoingAway` 都命中旧记录，被直接丢弃并计入 `replays`。
- B 第二次会话没有出现 `reservation_rejected` 也印证了这点：A 丢弃 B 的 `Roster` 后没有回发预留快照。

影响不止 `GoingAway`：任何重启过的节点，其新的 `Roster`、名称、预留快照都会被仍记得旧 ID 的对端当作重放丢掉；三节点场景还会影响介绍/地址同步。

## 目标

1. 让控制消息 ID 在“发送方实例”内唯一，而不是仅在单次进程内唯一：
   - 每个 actor 启动时生成一个随机实例标识（例如 64/128 bit），`msg_id` 采用 `"{virtual_ip}/{instance}-{counter}"` 或等价形式。
   - `msg_id` 仍是字符串，不改变协议版本 1；旧对端只把它当作不透明 ID。
   - 不允许使用可预测且易跨重启重复的值（如仅 pid 或仅时间戳）。
2. 防御性处理：在建立新的已认证控制通道（新的会话/配对）时，清理该 peer 的旧去重记录；这是对随机实例 ID 的补充，不替代它。
3. 可观测性：重放拒绝增加 DEBUG/INFO 日志（含 peer、msg_id、累计数），并让 `status`/`doctor` 能看到 `introduction.replays`，避免同类问题再次静默。
4. 测试：
   - 单元：同一 counter、不同实例的消息必须接受；同一实例、同一 ID 必须拒绝；去重容量仍生效。
   - actor：连接 → `GoingAway` → 关闭 → 重新连接 → 对端计数器重置后再发 `GoingAway`，必须产生 `PeerLeft`；重启后的 `Roster` 必须被合并。
   - 集成（netns 或现有 actor 模拟）：B 重启后重连再退出，A 必须自动离线。
5. 文档：SPEC 控制消息表/§9.6 明确 `msg_id` 只需在发送方实例内唯一；说明去重按会话/实例生效。

## 交付

- actor 实例 ID、`msg_id` 生成、去重清理、重放可观测性、测试与文档。

## 验收

- 复现本票背景：B 重启 → 重连 → 第二次 `quit`，A 在收到 `GoingAway` 后立即自动关闭会话并显示“对端已离线”，不再进入无限 `Reconnecting`。
- 重启后的 `Roster`/名称/预留同步生效，不再被重放过滤器吞掉。
- 同一实例内的重复消息仍被拒绝；无新增应用层超时。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 本票只解决“合法消息被误杀”；发送端 flush 与接收端快速离线判定见票 045。

## Resolution

- 分支：`feat/044-msg-id-dedup`；实现提交 `d0d55d5`；合并 `feat/v0.1-rc10` 为 `ca84b3a`。
- `Actor` 启动时生成 128-bit 随机 `instance_id`（`util::fill_os_random`，失败时混合时间/pid 回退），`msg_id` 改为 `{virtual_ip}/{instance}-{counter}`，协议版本仍为 1；`ControlDedup` 新增 `clear_peer`，`attach_control` 在建立新的已认证控制通道时清理该 peer 的旧记录。
- 重放拒绝新增 DEBUG 日志；`status` 在 `introduction.replays > 0` 时显示，`doctor` 增加“控制重放”检查。
- 测试：同一 counter、不同实例接受；同一实例重复拒绝；只清理指定 peer；actor 级“重连后 Roster 合并、第二次 GoingAway 产生 PeerLeft”。
- 验证：两轴评审修复后集成分支 `feat/v0.1-rc10` @ `59080d1`，另含 actor/CLI netns 用例 `f2f69c2` 与短临时目录修复 `1c3daa3`；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿，唯一用例 **568**，0 failed / 0 ignored。
- 残余：新通道清理后，同一实例的旧 ID 会在新通道被接受（同一通道内仍拒绝）；被转发消息的第三方作者记录不按通道属主清理。真实双机重复退出归票 015。
