---
id: 045
title: 优雅退出通知的可靠投递与对端主动关闭的快速离线判定
status: closed
blocked_by: []
blocks: [047]
assignee: Claude Code
---

# 优雅退出通知的可靠投递与对端主动关闭的快速离线判定

## 背景

rc.9 真实双机验收（2026-12-03）中，B 在第二次会话正常 `quit` 后：

```text
# B（10.77.0.2）
05:49:29 peer connected
05:49:44 engine stopping; ... sent graceful leave notice ... going_away_sent

# A（10.77.0.1）
05:49:29 peer connected
05:51:44 peer link lost its path; SDK is reconnecting   ← 正好 120 秒后
```

B 已成功写出通知（票 044 解释了 A 为何没接收），但 A 也没有在 B 退出时感知到 QUIC 关闭，而是等满了 SDK 默认的 120 秒 idle timeout（`DEFAULT_MAX_IDLE_TIMEOUT = 120s`、keepalive 10s，见 p2p-sdk `tls_identity.rs:26`）。在这 2 分 15 秒里：

- A 一直显示 `已连接`（rtt 4ms、mtu 1160），`发送` 计数继续增长到 67，`接收` 冻结在 7；
- 之后进入 `Reconnecting`，才有 `重连中=74/77` 的大量缓冲丢弃；
- 用户看到的是“链路质量突然很差/退出不通知”，但实际是“对端已消失、存活状态未及时更新”。

代码缺口：

- `announce_going_away`（`actor.rs:3793`）只等待 `send_control` 返回；`PeerControl::send_control`（`sdk_link.rs:143`）只做 `write_all` + `finish()`，不等待对端确认。
- `shutdown_engine`（`actor.rs:4027`）随后立即关闭控制通道和数据面；`QuicDatagramLink::shutdown` → `ManagedAuthenticatedLink::shutdown` → SDK 的 `AuthenticatedQuicLink::shutdown`（`transport_session.rs:96`）只调用 `connection.close(0, ...)`，没有 `endpoint.wait_idle()`。
- 唯一带 `endpoint.wait_idle()` 的 `ConnectedTransportPeer::shutdown`（`transport_session.rs:488`）在 p2p-net 中从未被调用；进程退出时 quinn endpoint/驱动被一并回收，CONNECTION_CLOSE 不保证发出。
- 发送端 `going_away_sent` 只代表“写入了 QUIC stream”，不代表对端已收到；关闭紧接其后，stream 数据和关闭帧都可能丢失。

这不改变票 040 的既有语义：`GoingAway` 仍是 best-effort；本票要让“正常退出自动离线”在通知丢失时也尽可能成立，同时保持崩溃/断网仍为 `Reconnecting`。

## 目标

1. **发送端有界 flush**：
   - 所有 `GoingAway` 写完后，在现有退出预算内（单条 500 ms、整体约 2 s）保留一个很短的 flush 窗口，再拆除 link/endpoint，给 quinn 发出 `GoingAway` 和 CONNECTION_CLOSE 的机会。
   - 只使用 p2p-sdk 的公开 API；不修改、不复制 `p2p-sdk`。如果公开 API 无法显式 flush，选择最小可行的替代（例如让 actor/runtime 在有界窗口内保持存活，或在 endpoint 真正关闭前等待）。
   - 不把它做成应用层连接超时；停止总时长不得明显增加。
   - 覆盖 `Stop`/SIGINT/SIGTERM、`disconnect`、`disconnect --all`。
2. **接收端兜底：对端主动关闭即离线**：
   - managed link 离开 `Connected` 时检查上一代 `Connection::close_reason()`。
   - 若是对端主动的应用层关闭（SDK 的 `AuthenticatedQuicLink::shutdown` 使用 code 0）→ 视为对端优雅离开：关闭会话、设置 `remote_left`（必要时补一个新的原因枚举），不进入重连。
   - 其他情况（超时、无关闭、传输错误）→ 保持 `Reconnecting`，崩溃/拔网语义不变。
   - 需要核对 SDK 中所有 `connection.close(0, ...)` 的调用点，确认 code 0 不会在“路径失败后的自动链路替换”中被误用；若存在歧义，使用不会与正常重连混淆的判定条件。
3. 不新增心跳/应用层超时，不改变“配对/连接无应用层超时”的约定。
4. **测试**：
   - 单元：close code 0 → `Closed`/`PeerLeft`；timeout/其他关闭 → `Reconnecting`；本地 `disconnect` 仍先发 `GoingAway`。
   - netns 集成：配对 → `quit`，survivor 在秒级内自动离线且不进入 `Reconnecting`；拔网/黑洞仍进入 `Reconnecting`；重连后再退出（依赖票 044）同样成立。
   - 断言正常退出不再出现 2 分钟的假 `Connected` 和随之而来的 `drop_reconnecting` 尖峰。
5. **文档**：SPEC §9.4/§9.6、STATUS/README；说明 `GoingAway` 仍可能丢失，关闭码兜底与有界 flush 的关系。

## 交付

- 发送端有界 flush、接收端关闭码判定、测试与文档。

## 验收

- 对端正常 `quit`（包括重连后的第二次退出）后，本端在秒级内自动关闭会话并显示“对端已离线”，不进入重连，不需要手动 `disconnect`。
- 对端崩溃/拔网仍为 `Reconnecting`；没有新增应用层超时。
- `disconnect`/`disconnect --all`/SIGINT/SIGTERM 行为一致。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 票 044 修复确定性的重放误杀；本票让单条控制帧丢失时也能快速、自动离线。
- 附带观察（不在本票范围）：B 日志中首次连接出现 `rejected an address reservation ... reservation assigns this node's own address`，是 A 在 promote 前发出的预留快照被 B 拒绝，属噪声而非功能故障，可另开清理票。

## Resolution

- 分支：`feat/045-graceful-flush`；提交 `37bb9f3`（主实现）、`3f2d49a`（忽略重置会话后的过期 PeerLeft）、`b74fe1c`（quinn 依赖注释）；合并 `feat/v0.1-rc10` 为 `342f9d9`。
- 发送端：`announce_going_away` 在所有通知写完后保留最多 150 ms 有界 flush；`QuicDatagramLink::shutdown` 在关闭后用最多 100 ms 让 quinn 发出控制帧/CONNECTION_CLOSE。总停止时间仍受既有单条 500 ms / 整体约 2 s 预算约束，不是应用层超时。
- 接收端：监听 bootstrap QUIC 的 `closed()`（managed link 的 close reason 被 SDK 在发布 `Reconnecting` 前覆盖为 `LocallyClosed`，不可用）。`ApplicationClosed(code 0)` → `LinkState::RemoteLeft`，engine 发 `PeerLeft`/`PeerState::Closed`，actor 记录 `remote_left`，不进入重连；超时、传输错误、重置仍为 `Reconnecting`。评审后新增仅本地产生的 `GoingAwayReason::RemoteClosed`（序列化 `remote_closed`，从不写入控制线），CLI 显示“对端已关闭本连接（未收到原因）”，避免把 disconnect 误报成 shutdown。
- 测试：close code 0 / 非 0 / TimedOut / LocallyClosed / None 分类；engine `RemoteLeft → PeerLeft(RemoteClosed) + Closed` 且不重连；actor 两种事件顺序与重置会话后忽略过期 `PeerLeft`；`quic_loopback` 真实 SDK 链路 shutdown 后对端 5 s 内判定 `RemoteLeft`。
- 验证：两轴评审修复合并 `59080d1`，随后加入 actor/CLI 级 netns 用例（`f2f69c2`）与短临时目录修复（`1c3daa3`）；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿，唯一用例 **568**，0 failed / 0 ignored。
- netns 集成：新增 `crates/net-cli/tests/netns_actor.rs`（`unshare -Urn --map-root-user` + 两个 netns/veth + 真实 `p2p-net run` + 控制 socket，约 10s）。实测：A/B 真实配对后 B SIGTERM，A 约 2.0–2.1s 内 `Closed`/`remote_left=shutdown` 且不 Reconnecting；B 重启后再配对、第二次 SIGTERM 仍约 2.1s 离线（覆盖票 044）；SIGKILL 后 3s 观察窗口内不误判为 PeerLeft/Closed。SIGKILL→Reconnecting 的 120s 转换由 engine 路径失败单测覆盖，真实双机归票 015。测试优先使用 `/tmp/p2pnet-netns-actor-*` 短目录并校验 `sun_path` 上限，长 `TMPDIR`（env.sh）下也可运行。
- 残余：quinn 在最后一个 `ConnectionRef` 释放时用 code 0 + 空 reason 隐式关闭，因此干净 drop/panic unwind 也可能被判为离线；SIGKILL/拔网无关闭帧仍为 `Reconnecting`。该取舍已在 SPEC/代码注释记录；真实长时双机验收归票 015。
