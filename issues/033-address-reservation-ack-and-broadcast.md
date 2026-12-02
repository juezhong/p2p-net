---
id: 033
title: 地址预留回执、持久化与全网广播
status: closed
blocked_by: [030, 031]
blocks: [015]
assignee: Claude Code
---

# 地址预留回执、持久化与全网广播

## 背景

rc.5 的地址分配只在本机 actor 内维护临时预留，其他已同步节点看不到。考虑这个顺序：

1. A 给 C 分配 `.3`，C 迟迟不上线；
2. D 加入，B 给 D 分配地址；
3. B 不知道 A 已把 `.3` 给 C，于是也给 D 分配 `.3`；
4. C、D 真正连接时地址冲突。

用户要求：A 把地址给 C 后，C 回一个回执（能自动就自动，否则手动粘贴一个类似 REPLY 的短东西）；A 收到回执前**也可以先广播预留**；A 广播给当前在线的所有人；此时**不更新 roster/成员表**，因为 C 还没上线，只是把 `.3` 标成预留；B 给 D 分配时必须跳过 `.3`，改用 `.4`。

用户进一步要求：**预留不能只在 A 的内存，必须写入文件；收到广播的成员也要写入自己的文件。** 否则 B 在线、A 下线时，B 重启/失忆后仍可能把 `.3` 分出去。配置阶段的短凭证/回执见票 030；连接阶段的 SDK INVITE/REPLY 见票 031。

## 术语与状态

- **入网凭证**：邀请方生成的短凭证（`p2pjoin1:`），只含地址、roster、nonce，不含 SDK INVITE。
- **入网回执**：加入方接受凭证后生成的短回执（`p2pack1:`），回传给邀请方。
- **预留（reservation）**：
  - `Offered`：**半预留**。A 已生成凭证并广播，C 还不一定接受。
  - `Acknowledged`：**半确认**。C 已回执，地址和配置已确认，但 C 还没连接。
  - `Committed`：**正式成员**。C 连接成功并持久化为 peer；预留转为 roster。
  - `Released` / 已删除：显式取消或删除，地址回到可用池。**没有自动过期。**
- **owner**：生成该预留的邀请方；只有 owner 能推进自己预留的状态。其他成员只存储/合并。
- **成员/roster**：真正连接成功并持久化的 peer；只有配对成功后才更新。

## 目标流程

1. **邀请方生成凭证、写文件、立即广播**
   - A 在菜单执行 `reserve`（地址预留，不是连接阶段的 `invite`）。
   - A 从“已持久化 peer + 本地预留 + 远程预留”中选下一个空闲地址（例 `.3`），生成 nonce 和短凭证。
   - A 把这条预留**原子写入本地 0600 预留文件**（`Offered`），写盘成功后再通过已认证控制流向所有已连接成员广播 `AddressReservation{state=Offered}`。
   - **不要等回执才广播**；否则 C 回执慢的窗口里 D 仍可能抢 `.3`。写盘失败时不要广播、不要打印可用凭证。
   - A 打印凭证和加入方步骤；不打印需要抄写的 IP。
2. **加入方 config 接受凭证**
   - C 在 `config init` 粘贴短凭证；校验后写入本机 `.3` 和 roster；打印短回执（见票 030）。
   - C 把回执发给 A（手动粘贴；将来有本地发现/控制通道可自动回传）。
3. **邀请方确认回执**
   - A 在菜单粘贴回执（`reserve ack`）；校验 nonce/地址，把预留从 `Offered` 改为 `Acknowledged`，**先写文件再广播**。
   - 此时仍**不更新 roster/peer 表**；C 还没有连接。`status`/`peers` 把预留标成“半预留/半确认/未上线”，与已连接成员分开。
4. **其他节点接收、落盘、跳过**
   - B 收到 `Offered`/`Acknowledged` 后先校验，再**写入自己的 0600 预留文件**，最后才让分配器使用它。
   - B 给 D 执行 `reserve` 时，分配器遍历“持久 peer + 本地预留 + 远程预留”，跳过 `.3`，得到 `.4`。
   - B 的持久 peer 表和 roster 不变；只是 `status`/`peers` 多一条远程预留。
   - 如果 B 写盘失败：内存中仍应跳过 `.3` 以免立即冲突，但必须报错并标记“未持久化”，不能假装已经落盘。
5. **C 连接成功后提交**
   - C 启动引擎；A 为 `.3` 生成连接用的长 SDK INVITE，C `join`，双方按票 031 直接连接（无 6 位码、无 120 秒）。
   - 连接成功：A 把 C 持久化为 peer，广播 roster；B 收到 roster 后删除 `.3` 的远程预留（写文件），加入 `.3` 成员。
6. **C 一直不上线**
   - 预留**没有自动过期**；只有 A 显式 `reserve cancel`/删除，或配置文件/预留文件被删除时才释放。A 的引擎/进程退出/下线**不自动释放**，重启从预留文件恢复。
   - 显式取消/删除：A 先写 `Released` 文件，再广播；B 删除远程预留（写文件），`.3` 回到可用池。
   - A 重启/下线：从预留文件恢复；B 在线且已落盘时继续跳过 `.3`，B 重启也从文件恢复。A 永久不回来时 `.3` 会一直占住，除非在成员上显式 `reserve forget` 或删除成员的配置/预留文件；这是“不出错”优先于自动回收的取舍。

## 持久化设计

每个节点（owner 和成员）都维护一份预留文件，建议放在配置文件同目录（0600，父目录 0700），例如 `reservations.toml`：

```toml
[[reservation]]
inviter = "10.77.0.1"      # owner
assigned = "10.77.0.3"
nonce = "base64-8-bytes"
state = "offered"          # offered | acknowledged
owner = true               # 本机生成的为 true；收到广播的为 false
epoch = 7                  # owner 单调递增；用于拒绝旧广播
updated_at = 1760000000
```

规则：

- **先写盘，再广播/使用。** owner 在 `Offered`/`Acknowledged`/`Released` 变更时先原子写文件；接收方先写自己的文件，再让分配器使用。
- **单调状态。** 状态只前进：`Offered < Acknowledged < Released/Deleted`；`Committed` 由 roster 提交替代。更高状态必须来自不更旧的 `epoch`；同一状态只在 `epoch` 更新时刷新；更高 `epoch` **不得**把 `Acknowledged` 退回 `Offered`；旧 `epoch`/旧状态一律忽略。`Released` 是终态；保留 tombstone 直到配置/预留文件被删除或显式清理，防止旧广播把它“复活”。
- **owner 权威。** 只有 owner 能推进自己的预留；成员只存储/合并。owner 重连后重新广播当前快照；成员用 owner 的状态覆盖过期本地副本。
- **成员持久化远程预留。** B 必须把 A 的预留写入自己的文件，并在启动时加载；这样 A 下线/重启、B 在线或重启都不会忘记 `.3`。
- **同步。** 控制流建立/roster 同步时交换预留快照（或发送全量 `AddressReservation` 列表）；接收方按 `(inviter, assigned, nonce, epoch)` 合并。未完成同步前不要分配新地址（沿用“已连接控制流 + 至少一次 roster”的门槛，再加预留同步）。
- **写盘失败。** owner：不广播、不返回可用凭证；成员：内存跳过 + 报错 + `status` 标未持久化，不能声称已落盘。
- **无自动过期。** 预留只由显式 `reserve cancel`/`reserve delete`、本机配置/预留文件删除，或成员显式 `reserve forget` 结束。owner 的完整快照只用于合并已有状态，**不因为快照里没有某条预留就静默删除它**（避免 owner 文件丢失导致误释放）。A 永久下线时 `.3` 会一直占住；成员可以用显式 `reserve forget` 清理，但必须明确这是人工删除，不是超时。没有租约、没有 120 秒。

## 协议与控制面

新增控制消息（名称可调整）：

```text
AddressReservation {
  state: Offered | Acknowledged | Released,
  inviter: VirtualIp,       // A
  assigned: VirtualIp,      // .3
  nonce: [u8; 8],           // 与短凭证一致
  roster: Vec<VirtualIp>,   // 可选；帮助接收方校验，不写成员表
  epoch: u64,               // owner 单调递增
  origin: VirtualIp,        // 广播源，用于去重/防环
  ttl: u8,                  // 默认 1
}
```

- 只接受已认证控制流上的消息；消息不代表成员关系，也不转发数据。
- 接收方按 `(inviter, assigned, nonce)` 去重；`Released` 删除/标 tombstone；`Acknowledged` 覆盖 `Offered`（仅当 epoch/状态不倒退）。
- 广播沿用 roster/control 的发送路径；目标是 full mesh。未 full mesh 时可按 `origin/ttl` 单跳/多跳转发，避免环。
- 控制面不持久化 SDK INVITE/REPLY；预留文件只含地址、nonce、状态、epoch，不含配对文本，也不含过期时间。

## 分配器

`next_address` 的输入：

```text
已持久化 peer
+ 本地未取消预留（Offered/Acknowledged，owner=true）
+ 远程预留（Offered/Acknowledged，owner=false）
+ 本次操作新建的预留
```

- 任何来源占用 `.n` 都跳过；`.254` 后仍显式报地址耗尽。
- 远程预留只在预设同步完成后参与分配；`status`/`peers` 分区：已持久化成员 / 本机半预留 / 本机半确认 / 远程半预留/半确认（都标“未持久化/未上线”）。
- 预留文件加载失败/损坏时，不能静默当作“无预留”继续分配；应报错并阻止新分配，直到修复或显式清理，否则会重复分配。

## 冲突与并发

- 顺序流程（A 预留并广播 → B 再给 D）不会冲突。
- 若 A、B 在收到彼此广播前同时预留 `.3`：接收方用确定性规则裁决，例如比较 `(inviter_ip, nonce, epoch)`；失败方把本地预留改为 `Released` 并广播，通知自己的加入方重新配置。连接阶段地址冲突仍会拒绝，不能静默继续。
- owner 权威 + 持久化能解决“A 下线、B 在线/重启”的记忆问题，但不是分布式共识：A 在分区期间新建的预留，B 在收到广播前仍可能不知道；完整快照同步、显式删除和确定性冲突裁决是兜底。不能声称广播能解决网络分区。
- 用户手动串行加入 + 立即广播 `Offered` + 双方落盘 + 同步门槛是主要防线。

## 交付

1. **预留文件**
   - 新增 0600 `reservations.toml`（或配置同目录等价文件），原子写、父目录 0700；含 owner/remote、state、epoch、nonce，不含过期时间。
   - owner 先写后广播；成员先写后使用；加载/合并/损坏处理；Released tombstone。
2. **控制消息与状态机**
   - 新增 `AddressReservation` 消息及 `Offered/Acknowledged/Released` 状态迁移；只接受已认证控制流。
   - 接收方去重、epoch/版本、子网/roster 校验；不写 peer 表、不广播 roster。
   - 连接/roster 同步时交换预留快照；乱序/重复幂等。
3. **预留命令**
   - `reserve`：分配、生成短凭证/nonce、写 Offered 文件、广播、打印凭证和加入方步骤。
   - `reserve ack`：粘贴短回执，校验 nonce/地址，写 Acknowledged 文件并广播。
   - `reserve cancel <ip>`：owner 显式释放；写 Released 文件并广播；无自动过期；owner 回来不得复用旧 nonce/epoch。
   - `reserve forget <inviter> <ip>`：成员显式删除远程预留（需确认，提示可能仍被 C 使用）；用于 owner 永久下线/配置删除后的孤儿清理，不广播。
   - 删除配置文件/目录会删除本机预留文件；owner 若在线，应先 `reserve cancel` 广播，避免远端成员永远保留。
   - 菜单/帮助/SPEC 更新；明确 `reserve` 是地址预留，不是连接阶段的 SDK `invite`。
4. **分配器扩展**
   - `next_address` 接收本地/远程预留；`status`/`peers` 分区显示；地址耗尽仍显式报错。
   - 预留未同步/文件损坏时阻止新分配。
5. **持久化/重连**
   - A 重启/重连重新广播本地预留；B 重启从文件恢复远程预留；A 下线不影响 B 的跳过。
   - 同步时合并；旧状态不倒退；Released 终态/tombstone。
6. **冲突裁决与显式删除**
   - 确定性规则（如 `(inviter_ip, nonce, epoch)`）；失败方释放并提示加入方重新配置；连接阶段地址冲突仍拒绝。
   - 无自动过期；显式 `reserve cancel`/`reserve delete` 或配置/预留文件删除；成员可用显式 `reserve forget` 清理孤儿。不声称分区强一致。
7. **测试**
   - A 写文件后广播；模拟 A 在写盘后、广播前崩溃 → 重启重新广播，B 仍跳过。
   - B 收到后落盘、重启 → 仍跳过 `.3`；A 下线、B 在线/重启 → 仍跳过。
   - A 重启后旧 `Offered` 不覆盖 B 已存的 `Acknowledged`；`Released` 不被旧广播复活。
   - C 不上线，A 显式取消/删除后 `.3` 可再次分配；B 文件同步删除。
   - A、B 同时预留 `.3` 的冲突裁决与错误提示。
   - 预留文件损坏/写盘失败：报错、阻止新分配、不静默重复分配。
   - 未同步 roster/未连接控制流时远程预留不参与分配。
8. **文档**
   - SPEC §8.1/§9.7/§11 增加短凭证、回执、预留文件、三态（半预留/半确认/正式）、广播、无自动过期/显式删除、冲突边界。
   - README/STATUS 说明 `reserve` 与连接 `invite` 的区别，以及持久化/分区边界。

## 验收

- A 给 C `.3` 后，B 给 D 得到 `.4`，不会出现 `.3` 冲突；C 未上线时 `.3` 是半预留/半确认，不是成员。
- **A 下线、B 仍在线或 B 重启后，`.3` 仍被跳过**；不依赖 A 的内存。
- C 上线连接成功后 `.3` 转为持久成员并广播 roster；B 的远程预留删除并落盘。
- C 一直不上线时，A 可以取消并让 `.3` 重新可用；取消/释放能传播到在线成员并落盘。
- 没有 120 秒超时，也没有自动过期；预留保持由显式取消/删除或配置/预留文件删除决定，引擎退出不自动释放。
- 并发/分区冲突会明确报错，不会静默分配同一地址。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖票 030（短凭证/回执格式）与票 031（连接成功后的提交/无超时/无 6 位码）。
- 本票只记录 rc.5 自检与用户设计决定，未改代码。真实双机/三机验收仍归票 015。

## Resolution

- 分支：`ticket/033-reservation-persistence`；合并提交 `f7a8322`（`--no-ff`）合入 `feat/v0.1-rc6`；审查修复后 tip `e06ea03`。
- 提交：`1af73b3`（`net-core::reservation`、控制面 `AddressReservation`、actor/分配器、CLI `reserve*`、状态分区）、`98670e5`（SPEC/README/STATUS）；`9315391` 为全局审查修复。
- 结果：`reservations.toml`（0600/父目录 0700、原子写）在 owner 与每个成员落盘；三态 `Offered`/`Acknowledged`/`Released`（`Committed` 由持久 peer/roster 表示），无 `expires_at`/租约/自动过期；先写盘再广播/使用；分配器跳过持久 peer、本地与远程预留；控制面全量快照同步、epoch/状态单调合并、`Released` 墓碑、owner 权威、快照缺失不静默删除；冲突按 `(inviter_ip, nonce, epoch)` 裁决；`reserve`/`reserve ack`/`reserve cancel`/`reserve forget` 与菜单已接入；连接成功后提交为成员并删除预留。
- 审查修复：`merge()` 改为状态秩主单调，更高 epoch 不得回退状态；`find_remote`/`forget` 以 `(inviter, assigned, nonce)` 为键，旧墓碑不遮蔽新 nonce；`commit_owner_entry` 写后回读失败从磁盘对齐，避免重复分配；新增预留写盘/回读失败注入测试；共享 `net-core::address` 校验；删除未使用 API。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 414，0 failed / 0 ignored（Linux x86_64，`source env.sh`）。
- 残余：广播不是分布式共识，分区期间仍可能短暂冲突；冲突提示走引擎事件/日志，附着的交互 CLI 不订阅事件流；真实双机/三机、LAN/NAT、分区归票 015。
