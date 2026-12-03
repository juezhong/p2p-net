---
id: 040
title: 优雅退出向对端通告离线并自动关闭会话
status: closed
blocked_by: []
blocks: [042, 043]
assignee: Claude Code
---

# 优雅退出向对端通告离线并自动关闭会话

## 背景

rc.8 真机测试（B 正常 `quit` 后观察 A）：

```text
peer 10.77.0.2 (fedora-vm): 已配置、当前未连接（重连中）
p2p-net> invite
复用 .2（已配置成员）
错误: 引擎返回 pairing error: peer 已有活动会话；请先执行 disconnect，再重新配对
```

- B 是正常退出，但 A 永远停在 `Reconnecting`；`net-core` 没有应用层超时，SDK managed link 也不会自己结束，只能由用户手动 `disconnect`。
- 根本原因：控制面没有“我要离开/我断开了这个会话”的显式消息。对端正常关闭 QUIC 连接与网络中断在 SDK 层都表现为路径丢失，A 无从区分，于是进入无限重连。
- 全 mesh 下每个已连接 peer 都有独立的已认证控制流，不需要中继；“广播所有人”等价于向每个已连接 peer 各发一条通告。

## 目标

1. **新增控制消息** `ControlBody::GoingAway { reason }`：
   - `GoingAwayReason` 是序列化为 `snake_case` 的枚举，至少包含 `Shutdown`（引擎正常退出）与 `Disconnect`（用户主动断开该 peer）。
   - 新字段/新变体用 serde 默认值保持新代码可读旧消息；旧代码收到新变体只会按已有 malformed 路径丢弃并计数，不得崩溃。控制协议版本保持 1，不新增重连/超时语义。
   - 该消息只走已认证控制流；`is_forwardable()` 必须为 `false`，`session_id()` 为 `None`，不能经介绍人转发，也不能承载业务数据。
2. **发送时机（best-effort，全部通知）**：
   - 引擎正常停止（`Command::Stop`，以及 SIGINT/SIGTERM 走到的同一停止路径）在关闭 peer 链路前，向**每一个已连接 peer**逐一发送 `GoingAway { reason: Shutdown }`。full mesh 下每个已连接 peer 都有直连已认证控制流，因此等价于广播所有人；不依赖介绍人转发，也不遗漏任何活动会话。
   - 显式 `disconnect <peer>` 在 `close_peer` 前向该 peer 发送 `GoingAway { reason: Disconnect }`。
   - `disconnect --all` 向所有活动 peer 各发一条 `GoingAway { reason: Disconnect }`，再关闭。
   - 每个对端收到后都必须**自动结束该会话 / 停止重连**，而不是继续显示 `Reconnecting` 等用户手动处理。
   - 发送是尽力而为：单条/整体等待必须有很小的固定上限（例如每条 500 ms、整体不超过约 2 s），失败只记日志，绝不阻止退出，也不改变“配对/连接无应用层超时”的既有约定。此上限仅用于退出清理，不是连接或配对超时。
3. **接收语义**：
   - 仅在 `channel_from == message.from`、`message.to == self`、且发送方是已配置 peer/已知会话时接受；不符合的直接忽略并计入既有 rejected 统计，不改变任何状态。
   - 接受后立即结束该 peer 的重连循环：关闭数据面 link、移除控制通道与队列、清理 introduction 状态，状态置为 `Closed`，不得再因后续 SDK 的 `Reconnecting` 事件恢复。
   - 清空该 peer 的配对/job 资源，不写 `config.toml`/`reservations.toml`，不改变地址簿、预留、信任或成员关系。
   - 接收后裸 `invite`/`invite <IP>` 可以直接重新配对，不再要求先手动 `disconnect`。
4. **状态与 UI**：
   - `PeerStatus` 增加可选字段（serde default，旧快照仍可解码）记录最近一次对端通告，例如 `remote_left: Option<GoingAwayReason>`。
   - `peers`/`status` 对 `Shutdown` 显示“已配置、当前未连接（对端已离线，可 invite 重新配对）”；对 `Disconnect` 显示“已配置、当前未连接（对端已断开本连接，可 invite 重新配对）”。仍保留 `peer <IP> (<显示名>)`。
   - 新增一个可被 CLI 渲染的事件（例如 `Event::PeerLeft { peer, reason }`），让对端在事件流上立即看到“对端已离线/已断开，会话已自动关闭”，而不是只看到笼统的 `已关闭`。前台 `run` 的事件流立即渲染；交互菜单不订阅事件流，会在下一次 `status`/`peers`/空行刷新时反映自动关闭后的离线状态。
   - 本地 `disconnect`、新配对开始或重新连接成功时清除该标记。
5. **边界**：
   - 只影响发送方自己的会话；恶意/异常已认证 peer 谎报离开最多关闭自己，不涉及信任升级。
   - 不引入保活、心跳、应用层超时或 `Failed` 自动降级；对端崩溃/断网仍按既有 `Reconnecting` 语义处理。
   - 混合版本：rc.8 对端会忽略该消息，自动关闭只在双方均为本票之后版本时生效；文档注明，不伪装成跨版本保证。
6. **测试**：
   - actor/控制面模拟：收到合法 `GoingAway(Shutdown/Disconnect)` 后状态为 `Closed`、带 `remote_left`、link/control 被移除，之后裸 `invite` 可用；不产生新的重连。
   - 发送侧：`Stop`、`disconnect`、`disconnect --all` 分别向所有活动 peer 发出正确 reason；发送失败不阻止关闭。
   - 拒绝：`channel_from != from`、非本机 `to`、未知发送方、转发路径不得改变状态。
   - 序列化：新消息/新字段 roundtrip；旧 `PeerStatus` JSON（无 `remote_left`）仍可反序列化。
   - CLI：两种原因的状态行与事件文案。
7. **文档**：SPEC §2 术语、§6.4 状态机、§9.4/§9.5、§9.6.2 消息表、§11.4 菜单/状态文案；README 的重连与退出说明。

## 交付

- 控制消息、发送/接收路径、actor 状态与事件、CLI 展示、测试与文档。

## 验收

- 复现 rc.8 场景：B 正常 `quit` 后，所有与之连接的 peer 都在已认证控制流上收到通知并自动关闭该会话（不依赖 UI）；前台 `run` 的事件流立即打印 `PeerLeft` 文案，交互菜单在下一次 `status`/`peers`/空行刷新时显示“对端已离线（可 invite 重新配对）”，无需手动 `disconnect`。
- 对端主动 `disconnect` 时另一端同样自动关闭并显示相应原因；`disconnect --all` 对每个活动 peer 都生效。
- 对端崩溃/断网仍然是 `Reconnecting`，没有被误判成离线；没有新增应用层超时。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 与票 041/042 配套：041 提供名称，042 处理重新邀请活动会话的交互；本票只负责“优雅离开的自动关闭”。
- 不改变“无自动重连/无私钥持久身份”的 v0.1 边界；真实双机验证仍归票 015。

## Resolution

- 分支：`feat/040-going-away`；提交 `b73edee`（`GoingAway` 控制消息、发送/接收、状态与 CLI 文案）；合并 `5eaeb5d` 合入 `feat/v0.1-rc9`。评审修复 `0c9b47b`/`f75d75f` 随 `9c0b053` 合入。
- 结果：新增 `ControlBody::GoingAway { reason }`（`shutdown`/`disconnect`，serde 缺省 `shutdown`；不可转发、无 session_id、协议版本仍为 1）。`Stop`/SIGINT/SIGTERM 在关闭链路前向每个已认证控制流各发一条 `shutdown`；`disconnect <peer>` 发 `disconnect`；`disconnect --all` 对每个活动 peer 各发一条。接收端校验直连与目标后立即关闭 link/控制通道/介绍状态，置 `Closed` 并记录 `remote_left`，后续 SDK `Reconnecting` 不会复活；之后可直接裸 `invite`。`PeerStatus.remote_left`（serde default）与 `Event::PeerLeft` 已接入 `peers`/`status`/前台事件流。best-effort 发送单条 500 ms、整体约 2 s，失败只记日志。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；最终唯一用例 540，0 failed / 0 ignored（含收发、拒绝、序列化兼容、两节点 mock 自动关闭）。
- 残余：真实双机/三机未验证，归票 015；rc.8 及更早对端会按 malformed 丢弃 `GoingAway`，自动关闭不跨版本保证；交互菜单不订阅事件流，`PeerLeft` 与离线状态在下一次 `status`/`peers`/空行刷新时显示（核心会话关闭不依赖 UI）。
