---
id: 048
title: 清理首次连接预留自地址告警与正常拆除的 UDP demux ERROR 噪声
status: closed
blocked_by: []
blocks: [047]
assignee: Claude Code
---

# 清理首次连接预留自地址告警与正常拆除的 UDP demux ERROR 噪声

## 背景

rc.9 真机日志中有两处噪声，不影响数据转发，但会误导排障：

1. 首次连接时加入方出现：
   ```text
   WARN rejected an address reservation peer=<redacted> channel_from=<redacted> \
        event="reservation_rejected" category="config" \
        error=invalid control message: reservation assigns this node's own address
   ```
   `Feedback::Connected`（`actor.rs:2741` 附近）先调用 `send_reservation_snapshot(peer)`，再执行 `merge_peers_and_persist`/`retain_unpersisted`；此时本地 owner 预留（`assigned == 对端地址`）还没被“已持久化 peer”清理，于是把“给对端自己地址的预留”发给了对端。对端在 `handle_address_reservation` 中按“assigns this node's own address”拒绝并打 WARN。第一次会话可见；第二次会话因为该预留已在 promote 时移除，所以不再出现。
2. 多个会话在正常连接/停止时输出：
   ```text
   ERROR I/O error: UDP demultiplexer shut down
   ```
   该消息来自 p2p-sdk 的 UDP demux 拆除路径。p2p-net 不能修改 `p2p-sdk`，但目前把它以 ERROR 级别透传到用户日志，正常的传输拆除看起来像故障。

## 目标

1. **预留快照过滤**：
   - 发送预留快照给 `peer` 时，跳过 `assigned == peer` 的条目（该地址即将/已经成为持久化 peer，对端必然拒绝）。
   - 或等价地在快照发送前完成 promote/清理，确保不会把“对端自己的地址”的预留发出去。
   - 保留远程预留的现有语义；不改变预留状态机，不引入释放/过期/租约。
   - 测试：首次连接不再出现 `reservation_rejected`；发给其他 peer 的快照仍完整；预留状态与文件不变。
2. **UDP demux 日志降级**：
   - 在 p2p-net 的日志层识别并过滤/降级 SDK 的 `I/O error: UDP demultiplexer shut down`，正常连接/停止不再输出 ERROR。
   - 只处理这一条已知的正常拆除消息，不得吞掉真正的 TUN/传输错误；加针对性测试。
   - 不修改、不复制 `p2p-sdk`。
3. **文档**：STATUS/SPEC 日志说明补充“正常传输拆除不产生 ERROR”。

## 交付

- 预留快照过滤、日志降级、测试与文档。

## 验收

- 首次连接日志不再出现 `reservation assigns this node's own address` WARN；其他 peer 的预留快照仍正常发送。
- 正常连接/停止不再出现 `ERROR I/O error: UDP demultiplexer shut down`；真实传输错误仍以 ERROR 呈现。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 两处都是噪声/协议冗余，不改变地址预留与传输语义；随 rc.10 一起发布（票 047）。

## Resolution

- 分支：`feat/048-log-noise`；实现提交 `146a9de`、文档 `bc1b9cc`，合并 `feat/v0.1-rc10` 为 `7770dc6`。实现分支未 push；随票 047 推送/发布，`main` 合并需用户真机确认后由票 047 执行。
- 预留快照过滤：`send_reservation_snapshot(peer)` 跳过 `assigned == peer` 的条目，其余条目照常发送；不改变预留状态机、文件或生命周期，不新增释放/过期/租约。首次连接不再把对端自己的地址发给对端，因此不再触发 `reservation assigns this node's own address` 拒绝。
- 日志降噪：CLI `RedactingFormat` 仅过滤 `ERROR I/O error: UDP demultiplexer shut down` 这一条已知正常拆除消息；同一文本出现在 WARN/INFO/DEBUG，或任何真实 TUN/传输错误，均保持原输出。未修改、未复制 `p2p-sdk`。
- 测试：core 新增 `snapshot_skips_the_address_assigned_to_its_recipient`（排除收件人自身地址、其他条目完整、预留文件不变）；CLI 新增目标消息被过滤与其他错误/级别不被误吞的测试。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；合并最新 rc10 后唯一用例 **557**。两轴评审修复后集成分支 `feat/v0.1-rc10` @ `59080d1`，另含 actor/CLI netns 用例 `f2f69c2` 与短临时目录修复 `1c3daa3`，唯一用例 **568**；日志过滤在评审修复 `116bf80` 中从子串 `contains` 收紧为“级别 + 可选时间戳 + 精确消息”匹配，含同样子串的真实错误不再被吞。
- 残余：真实双机首次连接与正常停止路径的日志效果未实测，归票 015；过滤只针对该精确文本，若 SDK/quinn 改变措辞需同步更新常量。
