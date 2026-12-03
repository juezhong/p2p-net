---
id: 032
title: 配对持久化与控制面一致性
status: closed
blocked_by: []
blocks: [015]
assignee: Claude Code
---

# 配对持久化与控制面一致性

## 背景

票 027 把“连接成功”作为地址提交点，但成功回调里命令结果先于写盘完成，写盘失败只发一个异步 `Event::Error`；CLI 不把事件错误当成命令失败，仍打印“配对成功/地址簿已从 INVITE 导入”。同时控制 socket 的绑定与配置路径校验存在竞态。这些问题不一定在 rc.5 的双机日志里出现，但会让“已连接但未持久化”的 peer 变成状态里看不见、重启后消失的孤儿。

## 发现

1. **Connected 先 resolve 成功，再写盘**
   - `Feedback::Connected` 成功路径在 `actor.rs:1541-1552` 先 `record.resolve(CommandOutcome::success(...))`，随后才在 `1561-1576` 调 `merge_peers_and_persist`。
   - 写盘失败只 `warn!` 并发送 `Event::Error`；CLI 的 `handle_response` 对 `Event::Error` 只打印（`crates/net-cli/src/interactive/pairing.rs:100-107`），随后仍打印“配对成功”（同文件 `135-138`）和“地址簿已从 INVITE 导入”（同文件 `235-240`）。
   - `status()` 的 peers 只从 `self.config.peers` 生成（`crates/net-core/src/actor.rs:2413-2443`）；写盘失败时 `self.config` 未更新，已连接的 peer 从 `status`/`peers` 消失，只剩一条 reservation，甚至显示为 Connected 的“未持久化”预留。
   - 之后一次成功的 roster merge 从旧的 `self.config` 重新生成 peer 表并覆盖文件（`merge_peers_and_persist`），会把这个 peer 永久丢掉；actor 里的连接还在，但重启后不存在。
2. **写盘函数在 rename 之后才回读校验**
   - `write_peers_atomic`/`write_virtual_ip_atomic` 先 `write_secret_file`（其中 `rename` 已替换目标），再 `read_config_file` 回读比较（`crates/net-core/src/config_store.rs:85-95`、`111-119`）。
   - 回读失败时函数返回错误，但磁盘已经是新内容；actor 按失败保留旧 `self.config`，下一次成功写入会用旧配置覆盖新内容，静默丢失刚写入的 peer。
3. **控制 socket 绑定会无条件删除已有 socket**
   - `bind_listener` 发现路径是 socket 就直接 `remove_file`（`crates/net-core/src/control.rs:199-210`）。`plan_startup` 的“先探测再启动”存在竞态（`crates/net-cli/src/interactive/mod.rs:128-163`、`daemon.rs:64-67`）：两个 `sudo p2p-net` 同时启动时都可能认为没有引擎，第二个 `run` 会夺走第一个的 socket；两个 actor 可能同时写同一配置文件。
   - 先退出者的 `SocketPathGuard` 还会删除后者的 socket（`control.rs` 的 `Drop`），留下无法再被控制的引擎。
4. **附着时不校验引擎实际使用的配置**
   - `run_inner` 在 `Attach` 分支用请求路径加载 `NetworkConfig`（`crates/net-cli/src/interactive/mod.rs:154-159`），但 `StatusSnapshot` 不含引擎的配置路径（`crates/net-core/src/actor.rs:224-243`），socket 又是按 euid 共享。`sudo p2p-net --config B` 可能附着到用 A 启动的引擎，CLI 却用 B 做 `assigned_ip`/peer 预检。
5. **`config init` 的“拒绝覆盖”存在 TOCTOU**
   - `entry_exists` 检查、再提示、再 `init_at` 检查，最后 `write_secret_file` 的 rename（`crates/net-cli/src/config_cmd.rs:243-263`、`config_store.rs:128-145`）。并发的引擎 peer 写回或另一个 `config init` 可在最后一次检查后创建文件，随后被 rename 覆盖。
6. **控制服务器遇到瞬时 accept 错误就退出**
   - `serve_until` 的 `let (stream, _address) = accepted?;`（`control.rs:270`）把任意 `accept()` 错误当成致命错误，整个控制服务器停止；此后引擎仍在跑但无法 `status`/`pair`/`disconnect`。
7. **手工拒绝使用内部错误**
   - `confirm_pairing_inner` 的拒绝路径 `NetError::Internal("pairing rejected")`（`actor.rs:1217`），而不是已有的 `PairingError::Rejected`（退出码 5）；该变体除介绍配对路径外基本是死代码。

## 交付

1. **先持久化，再报告成功**
   - `Connected` 成功后先执行 `merge_peers_and_persist`；只有写盘成功才 `resolve(success)`、广播 roster、打印“导入成功”。
   - 写盘失败时 `resolve(failure)`（配置/I/O 类错误），CLI 不打印成功/导入；明确告知用户 peer 已连接但地址簿未保存，下一步是修权限后重试还是断开。
   - 决定并实现一致状态：要么断开该连接，要么在 `status` 中显式列出“已连接但未持久化”，禁止后续 merge 用旧配置覆盖它；不能让它悄悄从 `status` 消失。
   - 写盘失败保留 reservation 的既有策略要与状态展示一致。
2. **写盘回读与 actor 状态一致**
   - 在 rename 前完成可验证的序列化/校验，避免“rename 成功但回读失败”时 actor 与磁盘分叉；若回读失败，必须把错误作为持久化失败处理，并重新读取磁盘决定内存状态，不能用旧 `self.config` 继续覆盖。
   - 为 `write_peers_atomic`/`write_virtual_ip_atomic` 增加注入回读失败的测试。
3. **socket 独占**
   - 绑定前探测 socket 是否仍有活引擎（连接测试/锁文件）；有活引擎时拒绝启动第二个 `run`，不要删除 socket。
   - `SocketPathGuard` 只删除自己创建的 socket（记录 inode/设备或使用锁），不能在退出时删掉后启动引擎的 socket。
   - 处理两个 `sudo p2p-net` 同时启动的竞态；增加并发启动测试。
4. **附着配置校验**
   - `StatusSnapshot` 增加可选 `config_path`（serde 默认，兼容旧输出），`status`/启动时返回。
   - 附着后比较规范化路径；不一致时拒绝配对操作或明确警告，并给出引擎实际路径与请求路径。
5. **`config init` 不覆盖并发创建的文件**
   - 使用 `O_EXCL` 创建临时文件/目标，或 rename 前再次原子检查；确保并发 `config init` 与引擎写回不会静默覆盖。
6. **控制服务器容错**
   - `accept()` 的 `EINTR`/瞬时错误重试，不退出循环；只有 shutdown 或不可恢复错误才结束。
7. **拒绝错误分类**
   - 手工拒绝路径使用 `PairingError::Rejected`，保持退出码 5 与稳定文案。
8. **测试**
   - 注入 `write_peers_atomic` 失败：命令返回失败、CLI 不打印“导入成功”、`status` 不再隐藏已连接 peer、后续 merge 不丢 peer。
   - 回读失败：磁盘与内存不分叉。
   - 两个 `run` 并发绑定：第二个被拒绝，第一个 socket 仍可用。
   - 附着 A 配置的引擎后用 B 附着：拒绝或警告。
   - 并发 `config init`/引擎写回不覆盖。
   - `accept()` 瞬时错误后控制服务器继续服务。

## 验收

- 写盘失败时用户看到明确失败，不会看到“配对成功/地址簿已从 INVITE 导入”；`status` 与配置文件一致，重启后不会丢 peer。
- 任意时刻只有一个引擎持有控制 socket；退出一个引擎不会破坏另一个。
- 引擎的配置路径与 CLI 请求路径不一致时不会静默混用。
- `config init` 不会覆盖并发创建的有效配置。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 本票只记录 rc.5 自检发现，未改代码。真实多机验收仍归票 015。

## Resolution

- 分支：`ticket/032-persistence-consistency`；合并提交 `0b27a82`（`--no-ff`）合入 `feat/v0.1-rc6`；审查修复后 tip `e06ea03`。
- 提交：`35802b5`（原子写先校验、`config init` 原子拒绝覆盖）、`66918f9`（控制 socket 排他/guard 只删自己的 socket/accept 重试）、`7687573`（先持久化再报成功、附着配置校验、`unpersisted_peers`/`config_path`）、`9c6659a`（SPEC）、`6a4172e`（回读失败注入测试）；`9315391` 为全局审查修复。
- 结果：`Connected` 成功路径先 `merge_peers_and_persist`，写盘失败返回 `ConfigError::Persist`（退出码 2），CLI 不打印“配对成功/导入成功”；已连接但未持久化的 peer 在 `status` 可见且不会被后续旧配置 merge 丢弃；写后回读失败从磁盘对齐；控制 socket 用锁与连接探测独占，guard 按 dev/inode 只删自己的 socket；`config init` 用 `O_EXCL` + 原子 link 不覆盖并发配置；`accept()` 瞬时错误重试；手工拒绝使用 `PairingError::Rejected`（退出码 5）。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 414，0 failed / 0 ignored（Linux x86_64，`source env.sh`）。
- 残余：`unpersisted` 仅内存态，重启且磁盘仍不可写时该 peer 消失；旧引擎无 `config_path` 时附着校验跳过；真实多机归票 015。
