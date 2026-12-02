---
id: 011
title: CLI 帮助与人类可读输出中文化
status: open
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
