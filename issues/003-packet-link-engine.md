---
id: 003
title: PacketLink、MockLink 与数据面引擎
status: closed
blocked_by: [001]
blocks: [004, 006, 007]
assignee: Claude Code
---

# PacketLink、MockLink 与数据面引擎（M1）

依据：[docs/SPEC.md](../docs/SPEC.md) §5.2、§5.3、§5.5、§6.3、§6.4、§12.1。

## 交付

1. `crates/net-core/src/mock_link.rs`：`MockLink` 实现 001 的 `PacketLink`，并提供测试控制端：
   ```rust
   impl MockLink {
       /// 返回一对相连链路及各自的控制端。
       pub fn pair(max_packet_size: usize) -> (MockLink, MockLink, MockControls, MockControls);
   }
   impl MockControls {
       pub fn push(&self, packet: Bytes);              // 对端 recv 收到
       pub fn disconnect(&self);                       // 本端 → Reconnecting{generation}
       pub fn reconnect(&self);                        // 本端 → Connected{generation+1}
       pub fn set_max_packet_size(&self, size: usize);
       pub fn close(&self);                            // 本端 → Closed
   }
   ```
   `send_datagram` 等价行为：`try_send` 把包送到对端队列；超过 `max_packet_size` 返回 `TooLarge`；未连接返回 `Closed`。
2. `crates/net-core/src/packet.rs`：IPv4 头部解析（版本=4、IHL≥5、总长、目的地址、DF 位读取）；长度/合法性校验；单元测试。
3. `crates/net-core/src/engine.rs`：数据面。
   - 每 peer 发送队列容量 **256**，满时丢最旧并计入 `drop_queue_full`；入队不阻塞 TUN 读。
   - ingress：`PacketSource::read_packet` → 校验 → 按目的虚拟 IP 查 peer：
     - 未命中 → `drop_unknown_destination`；
     - 包长 > `min(config.mtu, link.max_packet_size())` → `drop_too_large`（ICMP 留给 007）；
     - 命中 → 入该 peer 队列。
   - 每 peer 一个任务，独占 `Box<dyn PacketLink>`，`select!` 处理队列出队（`try_send`）与 `link.recv()` → `PacketSink::write_packet`。
   - 状态：`Connecting → Connected/Reconnecting/Closed` 映射为 `SessionState` 并广播 `Event::PeerState`；`LinkState` 的 `generation` 变化时清空该 peer 队列并重置统计窗口，重新计算有效 MTU。
   - 周期（1 s）广播 `Event::LinkStats { peer, stats }`，含发送/接收包与字节、四类丢弃、有效 MTU、generation。
   - TUN 写失败视为致命：广播 `Event::Error(NetError::Tun)` 并停止数据面。
4. 公开 API（006 依赖，不得改名）：
   ```rust
   pub fn spawn_data_plane(
       config: &NetworkConfig,
       source: Box<dyn PacketSource>,
       sink: std::sync::Arc<dyn PacketSink>,
       events: tokio::sync::broadcast::Sender<Event>,
   ) -> DataPlaneHandle;

   impl DataPlaneHandle {
       pub fn add_peer(&self, peer: VirtualIp, link: Box<dyn PacketLink>);
       pub fn remove_peer(&self, peer: VirtualIp);
       pub fn stats(&self, peer: VirtualIp) -> Option<LinkStats>;
       pub async fn shutdown(self);
   }
   ```
5. `crates/net-core/src/io_mock.rs`（或测试工具）：`MockIo` 实现 `PacketSource`/`PacketSink`，支持注入待读包与收集写出的包；仅在 `#[cfg(test)]` 或 `test-util` feature 下可用。

## 测试

- 单元：队列容量 256、第 257 个包丢最旧、统计计数、IPv4 解析拒绝畸形包、有效 MTU = min(config, link)。
- 组件：两个 `spawn_data_plane`（各用 `MockIo`）通过一对 `MockLink` 相连，双向注入 IP 包并断言到达；未知目的、超大包、`disconnect/reconnect` 后 generation 递增且队列/统计重置；`close` 后 peer 任务退出。

## 验收

- `cargo test --workspace`、clippy `-D warnings`、fmt 检查通过。
- 组件测试不依赖 root、netns 或 SDK。

## 备注

- `PacketSource/PacketSink`、`PacketLink`、`SendError`、`LinkState`、`LinkStats`、`SessionState`、`Event` 均已由 001 定义；本票只实现，不改签名。确需改签名先改 001 的类型并同步 SPEC。

## Resolution

- 分支：`worktree-agent-ae3f35973c39bc593`，实现提交 `09a1bde`。
- 合并：`6a2e24cbafd251b891d83e962fa61f703c2c960f`（`--no-ff`，无冲突）。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo test --workspace` 通过，共 53 个测试（net-core 49 单元 + net-cli 4 集成，doc-tests 0）。
- 与实现者的偏差：
  - 未知目的丢弃在数据面层面记录（`DataPlaneHandle::drop_unknown_destination()`），不进入每 peer `LinkStats`。
  - 非 `Connected` 状态下的发送当前计入 `drop_reconnecting`；50 ms 缓冲留给票据 007。
  - TUN 读失败按致命处理，与写失败一致。
  - `MockLink` 初始状态为 `Connected{generation: 1}`。
