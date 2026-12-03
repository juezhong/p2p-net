---
id: 046
title: 区分未知目的/对端离线/重连缓冲丢包并修正展示
status: closed
blocked_by: []
blocks: [047]
assignee: Claude Code
---

# 区分未知目的/对端离线/重连缓冲丢包并修正展示

## 背景

rc.9 真实双机验收中，双方 `status` 都出现了让用户误以为“链路质量下降”的计数：

```text
A: 未知目的丢包: 17 → 34
B: 未知目的丢包: 95 / 101
A: peer 10.77.0.2: 已配置、当前未连接（重连中）
   发送 67 包/5561 字节，接收 7 包/581 字节
   丢包: 队列满=0 过大=0 非法=0 重连中=74
```

代码现状：

- `route_ingress`（`engine.rs:315`）把 TUN 中“目的地址没有存活 peer runtime”的 IPv4 包都计入 `drop_unknown_destination`，其中还包括：
  - 地址确实不在地址簿；
  - 已配置但当前没有活动会话的 peer（`GoingAway` 后 runtime 已被移除）；
  - 连接建立前对尚未加入地址的 ping。
- 这是整次引擎运行的累计值（`engine.rs:72`/`211`），不会随会话结束清零。
- `drop_reconnecting`（`engine.rs:600` 等）是链接 `Reconnecting` 超过 50ms 缓冲后的丢弃（`RECONNECT_BUFFER`，`engine.rs:39`），CLI 把它放在 `丢包:` 行里显示为 `重连中=N`（`client.rs:731`），很容易被理解成链路丢包。
- 在“链路实际已死但尚未被检测”的窗口内，`try_send` 仍成功，`sent_packets` 继续增长（本次测试 67 包），显示得像发送成功，加剧误判。

本票只改统计口径与展示，不改变数据面转发/丢弃策略。

## 目标

1. **拆分全局计数**：
   - `drop_unknown_address`：目的地址不在地址簿/不是固定 `/24` 内主机地址。
   - `drop_peer_offline`：地址属于已配置 peer 或已知地址，但当前没有活动会话。
   - 保留每 peer 的 `drop_reconnecting`（重连期超过 50 ms 缓冲的丢弃）。
   - 旧快照/旧 JSON 仍可反序列化（新增字段用 serde default）。
2. **展示与文案**：
   - `status` 分开打印三类含义，例如“未知地址（不在地址簿）”“对端离线丢弃（未连接/已关闭）”“重连缓冲丢弃（>50 ms）”。
   - 明确这些是引擎启动以来的累计值；如实现成本低，同时给出“自上次查询以来”的增量。
   - 不再把 `drop_reconnecting` 混在“丢包”里暗示链路质量；`peers`/`status` 对离线 peer 说明丢包原因。
   - 对“已交给链路但未确认送达”的发送计数，至少在文档中说明其含义，避免把 `sent` 当成对端已收到。
3. **不改变**数据面转发、队列容量、MTU 或重连策略。
4. **测试**：
   - engine 单元：未知地址、离线 peer、重连缓冲三类分别计数；旧 JSON/snapshot 解码。
   - CLI 渲染：三类计数分别出现且文案正确。
   - 回归：健康连接只有正常流量时，未知地址与对端离线计数为 0。
5. **文档**：SPEC §5.3/§9.4、STATUS、帮助文案。

## 交付

- 计数拆分、CLI/状态展示、测试与文档。

## 验收

- 健康连接下只有正常流量时，“未知地址”“对端离线”均为 0。
- ping 一个离线/未连接的已配置 peer 时计入“对端离线”，不再显示为“未知目的”。
- 重连缓冲丢弃有独立、明确的文案，不被理解为链路质量下降。
- 旧状态 JSON 仍能解码；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 票 045 消除“正常退出后被误判为重连”的假窗口；本票让剩余的真实预期丢弃可被正确理解。

## Resolution

- 分支：`feat/046-drop-counters`；实现提交 `fdfcf87`，测试计数文档 `38e1b29`；合并 `feat/v0.1-rc10` 为 `d309406`。
- `StatusSnapshot` 新增 `drop_unknown_address`（不在地址簿）与 `drop_peer_offline`（已配置/已知地址但当前无活动会话），均 `serde(default)`，取代单一的 `drop_unknown_destination`；旧状态 JSON/快照仍可解码，旧合并计数无法追溯拆分时新计数为 0。
- Engine 维护仅用于丢弃归类的已知地址簿（配置 peer、活跃预留、已验证 roster、曾进入数据面的地址）；`LinkStats` 移除从未使用的每 peer `drop_unknown_destination`，保留 `drop_reconnecting`。未改变数据面转发、队列、MTU、重连或发送策略。
- CLI/SPEC/帮助：三类计数分开展示并注明为引擎启动以来累计；每 peer 的队列满/过大/非法与“重连缓冲丢弃（重连超过 50 ms，本地策略，不代表链路质量）”分行；离线 peer 说明丢包归属；“发送”标注为已交给本地链路、不代表对端已收到。
- 测试：三类计数、健康双向转发时未知地址/对端离线为 0、重连缓冲不混入、CLI 文案、旧快照解码。
- 验证：两轴评审修复后集成分支 `feat/v0.1-rc10` @ `59080d1`，另含 actor/CLI netns 用例 `f2f69c2` 与短临时目录修复 `1c3daa3`；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿，唯一用例 **568**，0 failed / 0 ignored。
- 偏差：未实现“自上次查询以来”的增量——CLI `status` 是一次性进程，没有自然的“上次查询”状态；明确标注为引擎启动以来累计。
- 残余：真实双机上的计数语义、展示与重连后再退出组合场景仍归票 015；不把本轮自动化写成真机验证。
