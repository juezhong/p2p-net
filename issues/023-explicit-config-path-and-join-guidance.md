---
id: 023
title: 显式配置路径与加入邀请提示
status: closed
blocked_by: []
blocks: [024]
assignee: Claude Code
---

# 显式配置路径与加入邀请提示

## 背景

rc.3 实测时，用户在一台机器执行 `config init` 选择“创建”，在另一台选择“加入”，加入方直接看到“粘贴 INVITE”而不知道创建方还需要先 `sudo p2p-net` 生成 INVITE；同时 `config init/path/show` 与无子命令交互模式只能使用 XDG 默认路径，无法显式指定/迁移配置目录。

## 交付

1. **全局 `--config PATH`**
   - `p2p-net --config PATH`（无子命令）进入交互模式并使用该路径。
   - `p2p-net config init|path|show [--config PATH]` 使用该路径；`config check` 继续支持。
   - `p2p-net run --config PATH` 保持可用；`sudo p2p-net --config PATH` 启动引擎时使用同一路径。
   - 优先级保持：`P2P_NET_CONFIG` > 显式 `--config` > sudo 调用者默认 XDG > 当前用户 XDG。
   - 待办文件（`pending-create`/`pending-join.txt`）始终与配置同目录；迁移时随配置一起移动。
2. **加入提示**
   - `config init` 选择“加入”前提示：先由创建方运行 `sudo p2p-net` 生成 INVITE；还没有 INVITE 时按 Ctrl+C 退出，取得后重新运行。
   - 创建方 `config init` 成功后明确下一步是生成 INVITE（`sudo p2p-net`；自定义路径用 `sudo p2p-net --config PATH`）。
   - `config path` 显示配置、来源、待办路径，并提示自定义路径的启动命令。
3. **文档**
   - SPEC §8.2/§11、README 增加显式路径与迁移说明；不改变 XDG 默认、不恢复 `/etc`。
   - 票 022 发布文档更新 rc.4 版本引用。
4. **测试**
   - clap：`--config` 在子命令前后均可解析；无子命令交互路径传递。
   - `config init/path/show --config` 使用显式路径；待办与配置同目录。
   - 加入提示文本包含“先运行 sudo p2p-net 生成 INVITE”。
   - `cargo fmt/clippy/test` 全绿。

## 验收

- 普通用户 `p2p-net config init --config /data/p2p-net/config.toml` 在指定目录写配置与待办。
- `sudo p2p-net --config /data/p2p-net/config.toml` 读取同一文件并消费待办。
- 加入方在尚未取得 INVITE 时能看到明确指引，不再误以为流程卡死。
- 默认行为仍为 XDG，`/etc` 不回归。

## Resolution

- 分支：`feat/rc4-config-path`（基于 `main` `5214468`）。
- 全局 `--config PATH`：`Cli` 顶层 global 参数，支持 `config init/path/show/check`、`run`、`doctor` 与无子命令交互；`run --config` 旧用法保持。
- 加入提示：`config init` 选择加入前打印“创建方先运行 `sudo p2p-net` 生成 INVITE，未取得按 Ctrl+C”；创建方成功后提示生成 INVITE 及自定义路径启动命令；`config path` 增加迁移提示。
- 文档：SPEC §8.2/§11、README 配置先行章节补充显式路径与迁移说明；默认仍为 XDG，不恢复 `/etc`。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 通过（302 唯一用例）；手工验证 `config init --config /tmp/...`、`config path --config`、`config check --config`、`config show --config` 与 `--config` 前置形式。
- 提交 SHA 与发布证据见票 024/STATUS。
