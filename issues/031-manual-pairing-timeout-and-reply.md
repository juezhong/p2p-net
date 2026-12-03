---
id: 031
title: 手工配对：取消超时与 6 位码，改为直接连接
status: closed
blocked_by: []
blocks: [015, 033]
assignee: Claude Code
---

# 手工配对：取消超时与 6 位码，改为直接连接

## 背景

rc.5 真实双机测试中，邀请方执行 `invite` 生成 INVITE 后在终端等待“粘贴 REPLY”。加入方完成 `config init`、启动引擎、`join` 并回传 REPLY 的过程超过了 120 秒；邀请方再粘贴 REPLY 时得到：

```text
错误: 引擎返回错误：internal error: no pairing in progress
```

这不是网络失败，而是 actor 的 120 秒配对步骤超时先把会话清成 `Idle` 并释放了临时地址，CLI 却仍停在同步的 stdin 提示上；REPLY 到达时已经不存在配对会话。加入方这边又被要求在邀请方尚未看到 REPLY 时确认 6 位比较码；用户按 `y` 后连接无法完成，最后只能 Ctrl+C。

用户明确的设计决定：

1. **所有设计都不能有 120 秒超时**；`p2p-transfer` / `p2p-tunnel` 的连接阶段没有这种应用层超时，p2p-net 也不应该有。
2. **不要 6 位比较码**；INVITE/REPLY 已经通过可信渠道交换，直接连接即可。`p2p-transfer` 的 `verify_user` 已经采用这种“自动确认 + 安全提示”的流程（`p2p-transfer/crates/transfer-cli/src/interactive.rs:28-40`）。
3. 用户 Ctrl+C 是因为命令卡住，不是用户操作错误；根因是等待/超时设计。
4. 票 030/033 会处理“加入方在 config 阶段粘贴短入网凭证、不记 IP、地址预留广播”的配置流程；本票只处理连接阶段。

## 发现

1. **120 秒超时被用在人工复制/粘贴和连接阶段**
   - `PAIRING_TIMEOUT = 120s`（`crates/net-core/src/actor.rs:44`）同时用于 `AwaitingReply`/`ReadyJoiner`/`Pairing` 和 `Connecting`；`start_pairing`、`submit_reply`、`confirm_pairing` 都会重置为 120 秒（同文件 `1068`、`1170`、`1262`）。
   - INVITE 有效期是 1200 秒（`crates/net-core/src/pairing.rs:33-35`），但 actor 在 120 秒就丢弃会话；两者不一致。
   - CLI 的 `prompt` 是阻塞读 stdin（`crates/net-cli/src/interactive/pairing.rs:184`），没有进度、没有剩余时间，也不会在引擎超时时返回。
2. **6 位比较码是多余的人工步骤**
   - 交互式 `join` 要求用户确认 `[y/N]`（`crates/net-cli/src/interactive/pairing.rs:127-143`、`225-240`）；actor 也要 `PairAction::Confirm`（`crates/net-core/src/actor.rs:1193-1287`）。
   - 用户已经在带外交换 INVITE/REPLY；再要求 6 位码只会增加一次失败点，且日志中确认时邀请方还没有显示比较码。
   - SDK 仍要求一个 `ManualConfirmation` 才能 `connect_transport`，但可以像 p2p-transfer 一样用本端已算出的码自动 `confirm`，不让人工输入。
3. **过期/不存在会话被归为 `NetError::Internal`**
   - `submit_reply_inner`、`confirm_pairing_inner`、`handle_cancel_pairing` 都返回 `NetError::Internal("no pairing in progress")`（`crates/net-core/src/actor.rs:1158-1163`、`1203-1208`、`1298-1300`），CLI 显示 `internal error`，退出码 7。
   - 类似地，“地址簿尚未合并”（同文件 `983-986`）、“peer 已有活动会话，请先 disconnect”（`630-632`）、“peer 未连接”（`645`）、“手工拒绝”（`1217`）都是内部错误。
4. **无效 REPLY 会破坏可重试状态**
   - actor 在 envelope 解码失败时会恢复 `AwaitingReply`（`crates/net-core/src/pairing.rs:543-550`），注释明确说“保留 pending 以便修正后重试”。
   - 但 `receive_reply_now` 失败时 `?` 直接返回，`state` 已经被 `take()` 且未恢复（同文件 `552-555`）；下一次提交只能得到 `pairing is not ready`。
   - CLI 更激进：任何 `handle_response` 错误都发送 `CancelPairing`（`crates/net-cli/src/interactive/pairing.rs:196-205`），一次粘贴错误/截断就要求重新生成 INVITE。
5. **`invite` 把“生成 INVITE”和“提交 REPLY”合并成一个阻塞命令**
   - 交互式 `invite` 生成 INVITE 后立即要求粘贴 REPLY（`crates/net-cli/src/interactive/pairing.rs:177-208`）。
   - 在等待 REPLY 期间无法执行 `status`/`peers`；如果用户误以为卡死，Ctrl+C 还会触发信号处理器结束本次启动的引擎（`crates/net-cli/src/interactive/daemon.rs:185-196`）。
   - 这不是用户错误；是没有进度、没有取消路径、又有超时的流程问题。
6. **加入方失败路径不清理会话**
   - `pair_join` 在 `handle_response` 后缺少 REPLY，或确认发送失败时直接返回，不发送 `CancelPairing`（`crates/net-cli/src/interactive/pairing.rs:225-239`），与 `continue_invite` 的错误路径不一致；actor 会话会一直留在配对/失败状态，直到显式取消或重新配对，地址预留仍然保留。
7. **连接阶段没有进度提示**
   - 发送 `Confirm` 后阻塞等待连接结果，没有任何“正在连接”的输出；用户只能看到终端静止。

## 交付

1. **删除应用层配对/连接超时**
   - 删除 `PAIRING_TIMEOUT` 以及 actor 中所有 `record.deadline` 的配对/连接用途；不再用 120 秒（或任何应用层秒数）自动取消手工配对。
   - 配对会话可由显式取消、引擎停止、进程退出、成功提交或连接失败结束；**地址预留不随会话/引擎退出/连接失败释放**，只有显式 `reserve cancel`/删除或配置/预留文件删除才释放。配对失败可重试，占用不变。
   - 与 p2p-transfer/p2p-tunnel 对齐：应用层只负责提示和调用 SDK；SDK 自身的传输超时保留，但不再叠加 p2p-net 的 120 秒。
   - 如果某个 SDK 调用确实需要等待上限，使用 SDK 自己的错误/超时，不新增人类可感知的短截止；在 SPEC 中写明“手工配对无应用层超时”。
   - 介绍配对如果仍需要退避/重试，使用事件驱动或 SDK 错误，不使用 120 秒人工等待超时；不得把手工配对和介绍配对混用同一个 deadline。
2. **删除 6 位比较码的人工确认**
   - 交互式 `join`/`invite` 不再显示 `[y/N]`；拿到 REPLY 后直接用本端 `comparison_code` 自动 `confirm`，与 p2p-transfer 的 `verify_user` 一致。
   - 保留一行安全提示：`INVITE/REPLY 已验证；请确保两个连接码通过可信、私密渠道交换。`
   - actor 的 `PairAction::Confirm` 可以保留给脚本/介绍配对；手工交互路径不再要求用户输入码。`Confirmation`/`confirm_pairing` 相关 CLI 代码删除或改为自动。
   - `PairingPrompt::ComparisonCode` 不再作为需要人工核对的 UI 事件；如保留，仅记录/调试，不再阻塞。
   - 更新 SPEC §9.1/§9.6/§11 的安全边界：手工配对信任带外交换的 INVITE/REPLY；不再有人工 SAS。介绍配对仍自动确认。
3. **稳定错误分类**
   - 新增 `PairingError::NoActiveSession`、`NotReady`、`AlreadyConnected` 等用户可纠正的变体；`NetError` 映射到退出码 5，CLI 显示中文可操作提示（例如“配对会话已取消或不存在，请重新执行 invite”）。
   - “地址簿尚未合并”改为配对/配置类错误；“peer 已有活动会话”提示先 `disconnect`；“手工拒绝”使用 `PairingError::Rejected`。
   - 不再让这些条件落到 `internal error`/退出码 7。
4. **REPLY 可重试（仅限信封层）**
   - actor：信封解码、对端不符、分配地址不符等**未进入 SDK** 的错误要恢复 `AwaitingReply(pending)`（或等价的可用状态），只有明确取消/已连接才销毁配对。
   - `PendingCreator::receive_reply_now` 在失败时也会消耗一次性状态；因此 **SDK 层拒绝**（SDK 文本无效、截断或与本次 INVITE 不匹配）后不能沿用同一 INVITE。actor 必须清空该会话并返回明确文案“本次 INVITE 已消耗，请重新生成新的 INVITE”，不得让后续粘贴落到误导性的 `pairing is not ready`。
   - CLI：信封解码失败、peer mismatch、分配地址不符时重新提示“REPLY 无效，请重新粘贴（直接回车取消）”；SDK 层拒绝则提示重新 `invite`。只有空行/显式取消/会话不存在才发 `CancelPairing`。
   - 加入方失败路径也统一清理会话：缺 REPLY、确认发送失败时向 actor 发送 `CancelPairing`（能连上时）；地址预留仍保留。
5. **流程清晰**
   - `invite` 生成 INVITE 后明确打印：把 INVITE 发给对方；对方在 `config init` 粘贴（票 030）；之后用 `reply` 粘贴 REPLY，收到后立即连接。
   - 如果保留“生成 INVITE + 等待 REPLY”在同一命令，至少打印“等待 REPLY；没有超时；可随时 Ctrl+C 取消本次邀请”，并在等待期间允许取消；建议拆出独立 `reply` 以避免阻塞（与 SPEC §9.1 第 3 步一致）。
   - 发送连接前打印“正在建立加密连接…”，不设截止时间；连接失败时显示错误，不把“慢”当成超时。
   - Ctrl+C 不再是因为“卡住只能 C-c”的唯一出路：提供显式取消（回车跳过/`cancel`），并说明会停止本次启动的引擎。
6. **测试**
   - 删除/改写依赖 120 秒超时的测试；新增“等待数分钟后 reply 仍能拿到结果”的等价测试（用可控时间/事件，不用 120 秒）。
   - 无效 envelope / peer mismatch 后，修正 REPLY 可重试；SDK 层拒绝 REPLY 后返回“需要新的 INVITE”，同一 INVITE 不再可用。
   - 会话取消/不存在时返回 `PairingError` 而非 `Internal`，CLI 文案可操作。
   - 手工 `join` /`invite` 不再出现 `[y/N]` 比较码提示；自动确认后直接进入连接。
   - `pair_join` 失败路径释放配对会话，但不释放地址预留。
   - 连接阶段没有 120 秒自动失败。

## 验收

- 按日志的真实顺序：邀请方 `invite` → 加入方 `config init`/启动/`join` → 邀请方 `reply`，中间间隔数分钟仍能完成配对；不会出现 `no pairing in progress`。
- 粘贴错误/截断的信封 REPLY 时提示重试，不需要重新生成 INVITE；若 SDK 已拒绝 REPLY（一次性状态被消耗），明确提示需要重新生成新的 INVITE。
- 手工配对不再显示/要求 6 位码；INVITE/REPLY 交换后直接连接，并有安全提示。
- 没有应用层 120 秒配对或连接超时；配对会话由用户/显式取消/连接结果结束，地址预留由显式 `reserve cancel`/删除决定。
- Ctrl+C 不再是“卡住”的唯一出路；显式取消/退出路径清晰。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 本票只记录 rc.5 自检与用户设计决定，未改代码。真实双机/三机与 NAT 仍归票 015。
- 6 位码移除后的安全边界：手工配对信任带外交换的 INVITE/REPLY；交换渠道必须可信、私密。介绍配对仍依赖介绍人信任。

## Resolution

- 分支：`ticket/031-pairing-no-timeout`；合并提交 `b3aeafc`（`--no-ff`）合入 `feat/v0.1-rc6`；审查修复后 tip `e06ea03`。
- 提交：`02de15b`（删除 `PAIRING_TIMEOUT`/`deadline`，无效 REPLY 可重试）、`43b49ef`（交互移除 6 位码、自动确认、REPLY 重试）、`143a453`（SPEC）；`9315391` 为全局审查修复。
- 结果：无应用层配对/连接超时；手工 `invite`/`join` 不再显示或要求 6 位码，INVITE/REPLY 后自动确认并提示安全边界；`NoActiveSession`/`NotReady`/`AlreadyConnected`/`NotConnected`/`Rejected` 等可纠正错误映射退出码 5；配对取消/拒绝/连接失败/引擎退出不释放地址预留。
- 审查修复：删除 net-core 内复制的 SDK v2 REPLY 预检与 `sha2`（遵守“不复制 SDK 实现”）。信封/对端不匹配仍保留 `AwaitingReply` 可重试；SDK 拒绝 REPLY 时 `PendingCreator` 已消耗，返回 `PairingError::FreshInviteRequired`，要求重新生成 INVITE。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 414，0 failed / 0 ignored（Linux x86_64，`source env.sh`）。
- 残余：SDK 一次性 `PendingCreator` 限制使 SDK 层无效 REPLY 不能复用同一 INVITE；真实双机/三机与 NAT 归票 015。
