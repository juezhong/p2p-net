---
id: 042
title: 断开与邀请改为显式候选选择，取消默认复用
status: closed
blocked_by: [040, 041]
blocks: [043]
assignee: Claude Code
---

# 断开与邀请改为显式候选选择，取消默认复用

## 背景

rc.8 真机测试暴露出三个相互关联的交互缺陷：

```text
p2p-net> invite
复用 .2（已配置成员）
错误: 引擎返回错误：pairing error: peer 已有活动会话；请先执行 disconnect，再重新配对

p2p-net> disconnect
错误: 配置里没有 peer；请先用 `p2p-net config init` 生成配置，再用 `invite` 配对
```

1. **裸 `disconnect` 使用启动时的旧配置**：交互进程在配对前加载 `config.toml`（peer 表为空），配对成功后引擎已持久化 `.2`，但 `select_peer` 仍用旧 `NetworkConfig`，于是报“配置里没有 peer”。`peers` 查询引擎所以能看到 `.2`，两者不一致。
2. **默认选择不合理**：裸 `invite` 单候选自动复用，多候选虽有列表但用户仍可能被默认/既有顺序带着走；用户明确要求“不存在默认连接”，连接五个人时不能默认选中某一个。裸 `disconnect` 也在配置 peer 里默认/自动选择，而不是从当前已连接会话中选择。
3. **活动会话的重新邀请逻辑自相矛盾**：票 038 对 `Connected` 候选要求二次确认，但确认后仍直接发 `Pair`，actor 必然返回 `AlreadyConnected`；`Reconnecting` 候选甚至不确认就自动选中并报错。结合票 040 的退出广播自动关闭，正常退出后不会再有“活动会话还要重新邀请”的场景；真正仍处于 `Reconnecting` 的只可能是崩溃/断网，应当先显式断开。

本票依赖票 040（对端自动离线）与票 041（名称与实时解析）；不重复实现它们。本票同时修订票 038 的“单候选自动复用”和“已连接候选二次确认”两段行为。

## 目标

1. **裸 `disconnect` 改为“活动会话列表 + 显式选择”**：
   - 不再读取 CLI 启动时的 `NetworkConfig`；查询引擎实时 `QueryStatus`。
   - 只列出**当前可断开的活动会话**：`Connecting`、`Connected`、`Reconnecting`、`Failed`。`Idle`/`Closed`/`Pairing` 不列入。
   - 列表统一为 `1) 10.77.0.2 (老王): 已连接` 这类“序号 + IP + 名称 + 状态”；**即使只有一个也打印列表并要求选择**，不自动选中。空行取消；`0`/越界/非数字报错且不断开任何会话。
   - 零个活动会话：报“当前没有可断开的活动会话”，不得再提示 `config init`。
   - `disconnect <IP|名称>` 与 `disconnect --all` 保持显式行为。
2. **裸 `invite` 改为“候选列表 + 显式选择”**：
   - 始终列出候选（即使只有一个），统一为“序号 + IP + 名称 + 状态/类型”；**不自动复用、不存在默认项**。空行取消且不建会话、不改文件。
   - 选择后打印“已选择 `10.77.0.2 (老王)`，复用该地址（半确认预留/已配置成员）”等明确信息，再进入 INVITE 流程。
3. **候选与活动会话分离**：
   - `QueryInviteCandidates`/裸 `invite` 的候选只包含可建立新连接的项：非活动状态的已配置 peer（`Idle`/`Closed`/`Failed`）与未处于活动会话的活跃本地 `Acknowledged` 预留；排除 `Pairing`/`Connecting`/`Connected`/`Reconnecting`。
   - 保持票 038 的来源优先级：存在活跃本地 `Acknowledged` 预留时只在预留中选择，不与已配置 peer 混列；没有时才用已配置 peer。
   - 所有已配置 peer 都在活动会话、且没有可用预留时：返回可操作错误，提示先用 `disconnect` 从活动列表中选择要断开的 peer，再 `invite`。不得把活动 peer 放进候选让用户“重新邀请”。
   - 这样正常退出由票 040 自动关闭；崩溃/断网留下的 `Reconnecting` 只能通过显式 `disconnect` 清理，不再存在“确认后自动断开重邀”的隐式路径。
4. **删除冲突逻辑**：
   - 删除 `confirm_connected_candidate`/`confirm_reconnect` 及“已连接候选二次确认”代码、测试和文档描述；不得保留确认后仍必然 `AlreadyConnected` 的路径。
   - 显式 `invite <IP|名称>` 指向活动会话时仍由 actor 返回 `AlreadyConnected`；交互 CLI 给出可操作提示，包含精确命令（`disconnect 10.77.0.2`，有名称时同时给出 `disconnect 老王`），但**不自动断开**。
   - `Pairing` 状态不作为候选；显式对 `Pairing` 目标重新 `invite` 的 actor 行为保持现有语义，CLI 不额外弹确认。
5. **错误与显示**：
   - 裸 `invite` 的输出不再出现“复用 .n”这种单候选捷径；所有路径都先列候选再让用户选择。
   - `AlreadyConnected`、零候选、零活动会话三类错误必须各自可操作，不能互相误导。
6. **测试**：
   - 裸 `invite`：1 个候选也打印列表并要求选择；空行取消不建会话；多个候选不自动选第一个；活动会话不在候选；全活动时错误提示先 `disconnect`；来源优先级不变。
   - 裸 `disconnect`：活动会话列表包含 Connected/Reconnecting/Connecting/Failed，排除 Idle/Closed/Pairing；单活动会话仍需选择；空行/非法序号不断开；零活动会话提示正确。
   - 回归：启动配置为空、引擎快照有一个活动 peer 时，裸 `disconnect` 能列出并断开该 peer（旧配置缺陷）。
   - 显式 `invite <IP|名称>` 指向活动会话：返回 `AlreadyConnected` 且提示精确断开命令；不自动断开、不建新会话。
   - 删除票 038 的单候选自动复用/已连接二次确认测试，替换为本票语义。
7. **文档**：
   - SPEC §9.1/§9.5/§11.4 与 README 重连/断开示例；明确“候选只列可新连接的项，活动会话先 disconnect”；在票 042 中注明修订票 038 的对应段落。
   - 帮助菜单说明 `invite`/`disconnect` 都是列表选择，不设默认。

## 交付

- CLI 选择流程、actor 候选过滤与动态错误、删除旧确认逻辑、测试与文档。

## 验收

- 有 5 个已配置成员时，裸 `invite` 必须列出 5 个带 IP + 名称 + 状态的编号项，用户不选就不连接；不存在“默认 C”。
- 有活动会话时，裸 `disconnect` 从活动列表中选择，单会话也要显式确认。
- 正常退出由对端自动关闭；`Reconnecting` 不会出现在 `invite` 候选，用户先用 `disconnect` 选择清理。
- 裸 `disconnect` 不再因 CLI 启动旧配置报“配置里没有 peer”。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- **修订票 038**：本票取代票 038 的“裸 `invite` 单候选自动复用”和“`Connected`/`Reconnecting` 候选二次确认后重新配对”两段语义。候选解析、选择与错误提示以本票“目标”为准；票 038 的预留优先来源、只读 `QueryInviteCandidates` 与 `Pair { CreateInvite }` 复核机制保留。
- 依赖 040 的自动离线与 041 的名称/实时快照解析；真实双机回归归票 015。
- 本票不引入自动重连、应用层超时或默认选择。

## Resolution

- 分支：`feat/042-explicit-selection`；提交 `526c4ae`（候选按会话状态过滤）、`aa04736`（CLI 显式选择）、`e5a3ffb`/`eafe7e2`（文档与修订说明）；合并 `015c09c` 合入 `feat/v0.1-rc9`。评审修复 `0c9b47b`/`fef4f52` 随 `9c0b053` 合入。
- 结果：裸 `invite` 始终编号列出候选（序号 + IP + 名称 + 类型/状态），即使一个也要求显式选择；空行取消、非法序号不选。候选排除 `Pairing`/`Connecting`/`Connected`/`Reconnecting`，保留预留优先与不混列。裸 `disconnect` 使用实时 `QueryStatus`，只列 `Connecting`/`Connected`/`Reconnecting`/`Failed` 与 `unpersisted_peers`，单个也需显式选择；零会话与全活动均有独立可操作错误。删除 `confirm_connected_candidate`/`confirm_reconnect` 与单候选自动复用；显式 `invite <IP|名称>` 指向活动会话仍返回 `AlreadyConnected`，CLI 只给精确 `disconnect` 提示、不自动断开。全 `Pairing` 时改为提示显式 `invite <IP>` 或等待，不再指向裸 `disconnect`。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；最终唯一用例 540，0 failed / 0 ignored（含单候选强制选择、活动候选过滤、活动/未持久化断开选择、全 Pairing 错误、显式活动邀请不自动断开）。
- 残余：真实双机上的活动会话清理、`Reconnecting` 显式断开、候选选择交互归票 015；`Command::CreateNewInvite` 旧兼容路径仍允许覆盖进行中的 `Pairing` 且保留单候选自动复用，新 CLI 不使用。
