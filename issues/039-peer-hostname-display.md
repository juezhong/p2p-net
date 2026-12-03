---
id: 039
title: 记录并显示 peer 的 hostname
status: closed
blocked_by: []
blocks: [015]
assignee: Claude Code
---

# 记录并显示 peer 的 hostname

## 背景

rc.7 真机测试中，A 只能看到 `peer 10.77.0.2`。用户希望在 `invite` 候选列表和 `peers` 中看到连接主机的 hostname（例如 `fedora-vm`，将来包括 Windows 主机名），而不是只靠 IP 辨认。

配置模型已有 `PeerConfig.label: Option<String>`（对应 `config.toml` 的 `[[peers]] label`），但从未赋值，也未进入 `StatusSnapshot` 或 CLI 显示。

## 目标

1. 启动引擎时读取本机 OS hostname，并通过**已认证控制面**与对端交换（例如在 `ControlBody::Roster` 增加可选的名称映射，用 serde default 兼容旧消息）。**不**把 hostname 放进 `p2pjoin1:`/`p2pack1:`/INVITE/REPLY。
2. 收到 hostname 后持久化为该 peer 的显示名；复用现有可选显示名字段（不新增配置格式）。仅在为空时写入，不覆盖用户手写的 label。
3. `StatusSnapshot::PeerStatus` 增加可选显示名（serde default，旧快照仍可反序列化）；`peers`/`status`/`invite` 候选列表显示为 `10.77.0.2 (fedora-vm)`。
4. 名称**仅用于显示**：不参与信任、路由、地址分配或成员判定；允许重名。
5. 输入校验：去首尾空白、限制长度（如 64 字符）、拒绝控制字符；非法/空 hostname 忽略，不回显未净化内容。
6. 兼容：
   - 旧 config（无 label）正常加载。
   - 旧 status JSON（无 name 字段）正常反序列化。
   - 旧控制消息（无名称映射）正常处理，不报错。
7. 文档：SPEC 术语/§8.1/§9.1/§9.6.2/§11、README 示例；说明名称是显示信息，不是身份。
8. 测试：
   - 两端交换后各自持久化并能在 `peers`/`invite` 中显示。
   - 已有非空 label 不被覆盖。
   - 非法/超长/控制字符 hostname 被忽略或净化。
   - 旧快照/旧控制消息兼容。
   - 重名 peer 正常显示。
   - 通过 roster 传播时，第三方成员也能学到名称（若采用该实现）。

## 交付

- hostname 获取与已认证交换、持久化、状态/CLI 显示、测试与文档。

## 验收

- A 的 `peers` 与 `invite` 候选列表显示 B 的 hostname（如 `fedora-vm`），同时保留 IP。
- 名称只作显示；删除或伪造名称不影响连接、地址与信任判断。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 与票 038 配套；038 的候选列表使用本票的显示名。
- 不改短凭证/回执格式；不改“无自动过期/无租约”。

## Resolution

- 分支：`feat/039-peer-hostname`；提交 `2b39864`（hostname 读取、控制面交换、持久化与显示）、`aaf1040`（STATUS 记录）；合并 `4d33361` 合入 `feat/v0.1-rc6`。
- 结果：启动读取 `/proc/sys/kernel/hostname` 并净化；`ControlBody::Roster` 增加可选 `names` 映射（serde default），广播本机与已知 peer 名称，第三方可经 roster 学到；仅在 `PeerConfig.label` 为空时持久化，绝不覆盖手写 label，写盘失败 fail-soft；`PeerStatus.display_name`（serde default）与 `peers`/`status`/invite 候选统一显示 `10.77.0.2 (fedora-vm)`，始终保留 IP；名称仅显示，允许重名，不参与信任、路由、地址分配或成员判定。
- 审查修复：`371d75f`（合并 `3ef80ab`）让 invite 候选与 peers/status 使用同一净化规则，拒绝控制字符/超长 label 回显。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 492，0 failed / 0 ignored。
- 残余：恶意已认证 peer 可为其第三方成员伪造显示名（设计允许，仅显示）；写盘失败时内存显示名与磁盘暂时不一致（后续成功写盘会持久化）；hostname 来源为 Linux `/proc`，其他本机平台不发送名称；真实双机 hostname 展示仍归票 015。

> 补充（票 041 起，不改写上方历史）：`Roster.names` 只通告发送方自己的 hostname，不再转发本地 peer 别名（本机别名不得重新广播）。因此第三方成员不再能通过 roster 学到其他 peer 的名称；上方 Resolution 中“广播本机与已知 peer 名称、第三方可经 roster 学到”的表述自票 041 起不再适用。
