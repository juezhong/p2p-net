---
id: 035
title: config 模式生成短入网凭证（无需引擎）
status: open
blocked_by: []
blocks: [015, 037]
assignee: Claude Code
---

# config 模式生成短入网凭证（无需引擎）

## 背景

rc.6 测试中，用户在配置管理模式执行 `reserve`，得到：

```text
`reserve` 需要运行中的引擎：请使用 `sudo ...` 启动引擎。
```

用户质疑：为什么发一个短入网凭证要先进引擎？是权限问题还是广播需要？并明确更希望在 config 阶段完成。

## 设计原因（现状）

- `reserve` 目前是 actor 的 `Command::Reserve`（`crates/net-core/src/actor.rs:1092` 附近）：它使用 actor 串行分配器、实时 roster/控制流，并在写盘后向已连接成员广播 `AddressReservation{Offered}`（票 033）。
- 写 `config.toml`/`reservations.toml` 本身**不需要 root**；TUN 才需要 root。需要引擎的是“实时分配 + 广播”，不是凭证本身。
- 因此可以把 config 阶段与运行时解耦：**先在 config 模式落盘并打印凭证，引擎启动后再广播**。这也符合票 033 已有的“owner 重启后重新广播当前快照”。

## 目标

1. **config 模式支持 `reserve` / `reserve ack`**
   - 无运行中引擎时，`reserve` 加载 `config.toml` + 同目录 `reservations.toml`，从“已持久化 peer + 本地/远程预留”中分配下一个地址，生成 `p2pjoin1:` 凭证，**原子写入 `Offered`**，打印凭证。
   - 此时不广播（没有引擎/控制流）；在状态中标记“待广播”。引擎下次启动、加载预留文件后，向所有已连接成员广播活跃本地预留（票 033 的启动重播）。
   - `reserve ack` 在 config 模式同样可用：校验 `p2pack1:` 回执的 nonce/地址，原子写 `Acknowledged`，标记待广播，打印下一步（见票 034）。
   - 有运行中引擎时仍走 actor 路径，写盘后立即广播；CLI 不应因为“config 模式”而拒绝附着到引擎。

2. **不需要 root**
   - config 模式的 `reserve`/`reserve ack` 以普通用户运行，不启动 TUN、不需要 `sudo`。
   - 明确输出：只有启动引擎需要 root；生成凭证/写预留文件不需要。

3. **文件所有权与权限**
   - `reservations.toml` 0600、父目录 0700；与 `config.toml` 同目录。
   - 若文件由 root 引擎创建，后续普通用户 config 模式必须能继续写：引擎写回时恢复调用者所有权（复用 `config_store` 的 owner 处理），或在无法写入时给出可操作的 `chown/chmod` 提示，不得静默失败。
   - 普通用户创建的凭证/预留，root 引擎必须能读取并广播；权限错误时失败关闭，不假装已持久化。

4. **分配门槛**
   - 初始 `.1` 且无 peer：允许直接 `reserve`。
   - 已有 peer 的节点：config 模式只有持久化配置，没有实时 roster/控制流。允许从持久化 peer + 预留文件分配，但必须提示“地址簿来自上次持久化状态，引擎启动后会重新同步/广播”；若配置缺失或预留文件损坏，失败关闭。
   - 不与票 033 的“引擎运行中需要控制流 + roster + 预留快照”门槛冲突：引擎路径仍严格；config 模式是显式的离线路径。

5. **测试**
   - 无引擎、无 root：`config init`（邀请方）→ `reserve` 成功，`reservations.toml` 含 `Offered`，凭证可被 `config init` 加入方解析。
   - 无引擎：`reserve ack` 更新为 `Acknowledged`；重启引擎后广播该状态（可用 actor/控制面测试模拟）。
   - 有引擎：`reserve` 仍即时广播，行为不回退。
   - root 创建的预留文件 → 普通用户 config 模式可写（或得到明确权限错误）；普通用户创建 → root 引擎可读/广播。
   - 配置文件缺失/预留文件损坏：`reserve` 失败关闭并阻止分配。

## 验收

- 用户在 `p2p-net --config DIR` 的配置管理模式就能完成 `reserve`，不需要先 `sudo` 启动引擎。
- 生成的短凭证、`reservations.toml` 与引擎启动后的广播状态一致；引擎启动后成员能看到 `Offered`。
- 权限/所有权错误有明确中文提示，不会静默丢预留。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖票 033 的预留文件与状态机；不改“无自动过期/无租约”。
- 与票 034（连接阶段复用地址）、036（CLI 帮助）、037（流程简化）配套。
- 真实双机/三机验收仍归票 015。
