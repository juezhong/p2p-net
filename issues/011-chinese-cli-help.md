---
id: 011
title: CLI 帮助与人类可读输出中文化
status: closed
blocked_by: []
blocks: [014]
assignee: Claude Code
---

# CLI 帮助与人类可读输出中文化

依据：[docs/SPEC.md](../docs/SPEC.md) §11。用户要求帮助文本使用中文。

## 交付

1. `crates/net-cli/src/main.rs`：把 clap 的 `about`、子命令说明、参数说明全部
   改为中文；命令名、参数名和 JSON 字段保持稳定，英文脚本不受影响。
2. `run`、`pair`、`peers`、`status`、`disconnect`、`config check`、`doctor`
   的人类可读输出统一中文；`status --json` 的字段名与枚举值保持英文稳定。
3. 会话状态展示使用中文（空闲/配对中/连接中/已连接/重连中/失败/已关闭），
   但 `status --json` 仍输出 `idle`/`connected` 等稳定值。
4. 更新依赖英文断言的测试（`run_dry_run`、`client` 单元测试等）。
5. 新增测试：`--help`/子命令帮助包含中文关键字；JSON 快照不变。

## 验收

- `p2p-net --help`、`p2p-net run --help`、`p2p-net pair --help` 等均为中文说明。
- `status --json` 的字段和值不发生兼容性变化。
- fmt/clippy/test 通过。

## Resolution

- 分支：`ticket/011-chinese-help`（基于 `feat/v0.1-ux-interactive` @ bba2536）
- 实现提交：`6b208b720e215956441f6bbc2dea5208d4edb293` feat(cli): CLI 帮助与人类可读输出中文化
- 变更文件：
  - `crates/net-cli/src/main.rs`：clap `about`、全部子命令说明、参数帮助改为中文；`config check` 与 stdin 读取错误中文化；新增 `help_text_is_chinese` 测试（顶层 `--help`、`run --help`、`pair` help 含中文关键字）。
  - `crates/net-cli/src/run.rs`：运行时/启动错误（Tokio 运行时、配置路径、信号处理器、控制 socket 绑定）中文化。
  - `crates/net-cli/src/client.rs`：状态序列化、disconnect 参数、状态快照缺失、控制协议与连接错误中文化。
  - `crates/net-cli/src/doctor.rs`：剩余 `engine returned no status snapshot` 中文化。
- 测试命令与结果：
  - `cargo fmt --all`：通过
  - `cargo fmt --all -- --check`：通过
  - `cargo clippy --workspace --all-targets -- -D warnings`：通过（0 warning）
  - `cargo test --workspace`：全部通过（net-cli 26 passed；net-core 121 passed；e2e/quic/tun 集成测试均通过）
- 兼容性：`status --json` 的 serde 字段名与 `idle`/`connected` 等枚举值未改动，`status_snapshot_json_fields_are_stable` 快照测试通过。
- 有意保留的英文（协议/技术术语）：
  - 命令名、参数名、value name（`run`/`pair`/`--json`/`PATH`/`INVITE` 等）保持英文稳定。
  - 错误前缀 `run:`/`config:`/`status:`/`disconnect:`/`doctor:`/`pair:` 为命令标识，保留英文。
  - 来自 `net-core` 的错误 `Display` 文本（配置/网络/TUN 等）与 `category()` 类别名属技术输出，保留英文。
  - 标识符与协议术语：`TUN`、`MTU`、`INVITE`、`REPLY`、`DATAGRAM`、`CAP_NET_ADMIN`、`CapEff`、`socket`、`peer`、`XDG_*` 等。
  - clap 内置文案（`Usage:`、`Commands:`、`Options:`、`Print help`、`Print version`）为 clap 默认标签，非本仓库字符串。
  - `doctor` 检查项标签（`/dev/net/tun`、`CAP_NET_ADMIN`、`DATAGRAM`）为稳定标识，保留英文。

