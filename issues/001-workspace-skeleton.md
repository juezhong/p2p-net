---
id: 001
title: workspace 骨架、配置与错误模型
status: closed
blocked_by: []
blocks: [002, 003, 005]
assignee: Claude Code
---

# workspace 骨架、配置与错误模型（M0）

依据：[docs/SPEC.md](../docs/SPEC.md) §4、§6.1、§6.2、§6.3、§6.5、§8、§10.1、§11、§17。

## 交付

1. Workspace `Cargo.toml`：
   - members：`crates/net-core`、`crates/net-cli`；v0.1 不建 TUI/GUI/Android crate。
   - `[workspace.package]`：version `0.1.0`、edition `2021`、rust-version `1.85`、license `GPL-2.0-only`。
   - `[workspace.dependencies]` 统一版本：`p2p-sdk`（**绝对 path 依赖**指向 `/home/jrlc/workspace/github_projects/P2P-Proj/p2p-sdk`，注释说明这是 SDK 分支未推送前的本机联调手段，发布前改成 `git` URL + 固定 `rev`）、tokio、tokio-util、async-trait、bytes、thiserror、tracing、tracing-subscriber、serde、toml、serde_json、clap、libc、tun。
   - 提交 `Cargo.lock`；`.gitignore` 只忽略 `/target`。
2. `net-core` 模块：
   - `config`：`NetworkConfig` / `PeerConfig` / `VirtualIp`、`VirtualIp::new` 子网校验、默认配置路径（`$XDG_CONFIG_HOME/p2p-net/config.toml` 或 `~/.config/...`）、TOML `deny_unknown_fields` 反序列化、§8.3 全部校验（自身 IP、peer 唯一/非自身/子网内、peer ≤8、prefix 必须 24、MTU 576–1160、接口名 1–15 且不含 `/` 与空白）。
   - `error`：`NetError` 及 `ConfigError`/`TunError`/`RouteError`/`PairingError`/`TransportError`/`PacketError`；`NetError::exit_code()` 按 §10.1 映射 0/2/3/4/5/6/7。
   - `domain`（或 `types`）：`SessionState`、`EngineState`、`Command`、`PairAction`、`Event`、`PairingPrompt`、`LinkStats`；全部 `Serialize`（`Event` 不得含 SDK/quinn 类型）。
   - `link`：§6.3 的 `PacketLink` trait、`SendError`、`LinkState`、`LinkStats` 的**类型定义**（实现留给 003/005）。
   - `io`：§6.3.1 的 `PacketSource` / `PacketSink` trait。
3. `net-cli`：clap 4 派生参数，二进制名 `p2p-net`，只实现 `config check [--config PATH]`；成功 0、配置错误 2。不要为未实现子命令加“成功”占位。
4. CI：`.github/workflows/ci.yml`（ubuntu-latest）跑 fmt、clippy `-D warnings`、`cargo test --workspace`，并在文件头注释说明：SDK 依赖当前是本地绝对路径，工作流要等 SDK rev 推送后才能运行。
5. 测试：合法/非法配置（每类错误各一）、默认路径解析、`VirtualIp` 边界（.0/.255/子网外/prefix≠24）、peer 重复/自身/超 8、MTU 边界、接口名、未知字段、退出码映射、`Event` JSON 稳定字段。

## 验收

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿（新仓库没有历史格式基线）。
- `cargo run -p net-cli -- config check --config <valid.toml>` 退出 0；非法配置退出 2 并输出稳定类别。

## 备注

- 环境：先 `source /home/jrlc/workspace/github_projects/P2P-Proj/env.sh`，cargo/rustc 在 `tools/` 下。
- 不实现 TUN、SDK 连接、控制 socket；这些属于 002/005/006。
- 本票只需让 `net-core` 能被 002/003/005 并行扩展；模块名与公开类型一旦确定，后续票不得重命名。

## Resolution

- 分支：`worktree-agent-abe1fa3de5de98ebf`，提交 `b4f7b2c`。
- 合并提交：`a32478a`（`feat/v0.1-implementation`）。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` → 全绿；28 passed / 0 failed（`net-cli` 集成 4 + `net-core` 单元 24），doc-tests 0。
- 备注：`LinkError` 定义在 `link.rs`（非 `error.rs`）；`domain` 新增 `LogRecord` 与 `Event::Log` 作为日志通道；`[workspace.lints.cargo] unused_workspace_dependencies = "allow"`（依赖留给 002/005/006，显式放行，rustc 警告未放宽）；`tun` 采用 `0.7`；`p2p-sdk` 已作为本机绝对 path 依赖写入 `[workspace.dependencies]`，但尚无 crate 实际引用，发布前需改为 git URL + 固定 `rev`。

### Addendum：依赖形态改为固定本地 git rev

- `Cargo.toml` 由绝对 `path` 依赖改为 `git = "file:///…/p2p-sdk"` + `rev = "e2f5cfb30d79e61e9d18c188b45fa699529bf6da"`。原因：`cargo fmt --all` 会格式化本地 path 依赖，反复改写 SDK 检出；git 源与发布形态一致，SDK 推送后只改 URL。
- 验证：`cargo fmt --all -- --check`、clippy、`cargo test --workspace` 在固定 git 源上全绿（150 个唯一用例）；提交 `3dbae44`。
