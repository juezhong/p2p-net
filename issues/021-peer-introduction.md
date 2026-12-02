---
id: 021
title: peer 介绍控制通道与自动建链
status: closed
blocked_by: [017, 020]
blocks: [022]
assignee: Claude Code
---

# peer 介绍控制通道与自动建链

目标：A-B、A-C 已直连后，A 通过已认证链路把 C 介绍给 B，B 与 C 自动建立**直连**；A 只转发配对信令，不转发任何数据。

## 交付

1. **控制通道**
   - 复用每条 peer 的已认证 managed QUIC 连接上的双向流；不新增数据通道，不使用 UDP 控制包。
   - 每条消息一帧：长度前缀 + JSON；单帧上限 64 KiB；消息含 `version`、`msg_id`、`from`、`to`、`kind`。
   - 接收任务随连接 generation 重建；连接重连后重新接受流；发送失败返回可重试错误。
   - 不破坏 DATAGRAM 数据面；控制流与数据报互不影响。
2. **消息类型**
   - `Roster {members: [VirtualIp], epoch}`：发送方地址簿；接收方合并（020）并可继续介绍。
   - `PairOffer {from, to, session_id, invite, roster}`：创建方向目标发起，经介绍人转发。
   - `PairAnswer {from, to, session_id, reply}`：加入方回复，经介绍人转发。
   - 可选 `PairReject {reason}`；所有消息按 `(from, msg_id)` 去重，按 `session_id` 关联。
3. **自动建链流程**
   - 直连配对确认后：向所有已连接 peer 发送 `Roster`；对地址簿中尚未连接的 peer，按确定性规则发起配对（虚拟 IP 较小的一方为创建方，较大的一方等待）。
   - 发起方生成针对目标 IP 的 INVITE，`PairOffer` 发给能到达目标的已连接 peer（介绍人）；介绍人收到 `to != self` 的消息只做单跳转发，不再向外扩散。
   - 目标收到发给自己的 `PairOffer` 后自动 `JoinInvite`，生成 `PairAnswer` 沿介绍人回传；发起方 `SubmitReply`。
   - **自动确认**：介绍配对不要求人工比较码，直接 `Confirm { accept: true }`；在日志/事件中记录 `introducer`、`session_id`，并明确这是“信任介绍人”策略。
   - 首次手工配对的 INVITE/REPLY 仍由人核对 6 位比较码，不自动确认。
   - 已连接、正在配对、已在地址簿中且状态满足的 peer 跳过；失败可重试，但必须有上限/退避，避免风暴。
   - 介绍人离线/目标不可达：记录事件并等待下一次 roster/连接事件；不允许数据中继，NoDirectPath 仍失败。
4. **事件与状态**
   - 新增事件：`IntroductionStarted/IntroductionSucceeded/IntroductionFailed {peer, introducer, reason}`（或等价日志字段）。
   - `status` 能看出 peer 是手工配对还是介绍建立；`doctor` 可显示控制通道可用性。
5. **安全与文档**
   - 明确信任边界：介绍人可以冒充/替换成员；只应在自己控制的介绍人网络中使用。
   - 目标校验 `PairOffer` 的 `from`/`to`/`assigned` 字段与地址簿一致；不符则拒绝并记录。
   - 控制消息不持久化 INVITE/REPLY；进程重启后按配置地址重新介绍/配对。
6. **测试**
   - 帧编解码、大小上限、坏帧不影响数据面。
   - 去重、确定性发起方规则、单跳转发（不二次扩散）、目标校验。
   - 地址簿合并后自动注册 peer；介绍成功后 `add_peer` 不重复。
   - 3 节点模拟或 QUIC loopback：A-B、A-C 直连后 B-C 自动建链；A 不转发数据（数据面计数为 0 或不可达测试）。

## 验收

- 三节点场景：B、C 分别与 A 手工配对后，无需人工再交换 B/C 的 INVITE/REPLY，B-C 自动进入 `Connected` 并可直接 `ping`。
- 断开 A 后 B-C 数据仍直连可用。
- 直接手工配对仍显示并确认比较码；介绍配对日志明确标注信任介绍人。
- 2 节点场景行为不回归。

## Resolution

- 分支：`feat/021-introduction`（基于 `feat/v0.1-rc3-intro` tip `1b29cd7`）。
- 提交：
  - `4fa6054` feat(net-core)：介绍控制协议与 QUIC 控制流（`introduction.rs`、`PeerControl`）。
  - `9a69952` feat(net-core)：actor 介绍状态机、`PairingBackend` 接缝、三节点模拟。
  - `4d52011` feat(net-cli)：介绍事件/状态展示与控制通道诊断。
  - `fb9d006` test(net-core)：三节点 QUIC loopback 控制流。
- 实现要点：`u32 BE` 长度前缀 + JSON、单帧 ≤64 KiB、`version/msg_id/from/to/kind`；`Roster/PairOffer/PairAnswer/PairCommit/PairReject`；`(from,msg_id)` 去重；控制 accept loop 随 generation 重建；发送前重新 `current()`；DATAGRAM 数据面不变。确定性发起方为虚拟 IP 较小者；介绍人只单跳转发；目标按本地地址簿校验 `from/to/assigned/roster`；配对自动确认并记录 `introducer`/`session_id`，事件/日志明确“信任介绍人”。介绍路径不转发业务数据；`NoDirectPath` 仍失败。
- 自动化证据：
  - `cargo test --workspace`：**net-core 单元 203 passed；quic_loopback 3 passed；net-cli 58 passed**；`netns_e2e`、`tun_kernel`、`cleanup`、`run_dry_run` 等集成测试通过。`netns_e2e` 的超大包子断言仍为显式 SKIP（与本次改动无关）。
  - 三节点**模拟**（`actor.rs::three_nodes_introduce_the_missing_edge_without_relaying_data`）：A-B、A-C 手工配对后，B 经 A 自动介绍与 C 建立直连；B/C 均标记 `origin=introduced`、`introduced_by=A`；A `forwarded ≥ 3` 且数据面收发计数为 0（审查后恒 0 的 `data_relayed` 字段已删除）；B→C 包直达；`disconnect --all`（A）后 B-C 仍 Connected 且数据可用。
  - 目标校验（`target_rejects_a_pair_offer_that_contradicts_its_address_book`）：伪造的 assigned 地址被拒绝，目标状态保持 Idle 并计数 `rejected`。
  - 真实 SDK **三节点 QUIC loopback**（`quic_loopback.rs::three_node_control_streams_coexist_with_datagrams`）：A-B、A-C 已认证连接上互发控制帧，DATAGRAM 数据面不受影响；B-C 独立直连收发。
- 边界：以上 loopback/模拟只证明控制流与自动编排逻辑，**不冒充真实三机**；真实三机介绍建链与断开介绍人后的数据可用性仍由票 015 验证（当前【未验证】）。
- rc.3 审查修复（`feat/rc3-review-fixes`）：
  - 介绍步骤超时不再只置 `Idle` 后永久跳过：`expire_deadlines` 对 `origin=Introduced && previous_state=Pairing` 调 `fail_introduction`（清 introductions、发 `IntroductionFailed`、退避、下次 Roster/连接可重试）；尝试次数只在 `start_introduction` 计一次，`fail_introduction` 仅读取用于退避，`MAX_INTRODUCTIONS` 语义恢复为“已发起的自动尝试次数”。
  - 目标接受 `PairOffer` 不再要求 roster 每个成员都在本地地址簿：roster 去重、同 /24、含创建方与自身、peer 数可被 `merge_peers` 接受；接受后先合并并持久化 roster，再 `JoinInvite`。
  - `PairOffer.roster` 直接取自 INVITE 信封（legacy 时才回退当前地址簿），避免生成后地址簿变化导致 offer 与 envelope roster 不一致。
  - `PairReject` 按 `(channel_from, session_id)` 关联；介绍人无路径时生成的 reject（`from=介绍人`）也能正确失败对应介绍。
  - `IntroductionStarted/Succeeded/Failed` 事件与日志补齐 `session_id`，serde 默认值保持旧 JSON 兼容。
  - `replays` 计入 `IntroductionStatus`（去重命中时递增），`ControlStats` 不再暴露恒 0 字段；删除恒 0 的 `data_relayed`，三节点测试改用数据面包计数断言 A 不转发数据。
  - 控制通道资源上限：incoming 改为有界 64，满时丢弃并计数 `dropped`；每连接最多并发读 16 帧（Semaphore），单帧读超时 10 s，generation 切换/runner 退出用 `JoinSet` 取消旧流；移除 no-op。
  - 测试：`introduced_pairing_timeout_fails_the_introduction_and_allows_retry`、`target_accepts_and_merges_an_offer_with_unknown_roster_members`、`pair_offer_uses_the_invite_roster_even_if_the_address_book_changed`、`no_path_reject_from_the_introducer_fails_the_matching_introduction`、`introducer_without_a_path_rejects_and_the_creator_recovers`、`replayed_control_messages_are_counted_as_replays_not_rejected`、`full_incoming_queue_drops_and_counts_instead_of_growing`；domain 旧 JSON 兼容测试。
