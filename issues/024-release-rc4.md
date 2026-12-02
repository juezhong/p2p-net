---
id: 024
title: v0.1.0-rc.4 构建与发布
status: open
blocked_by: [023]
blocks: [015]
assignee: Claude Code
---

# v0.1.0-rc.4 构建与发布

## 交付

1. 合并 023 后跑：
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --locked --release --workspace`
2. 文档同步：README/STATUS/SPEC 记录 `--config PATH`、加入邀请引导、rc.4 变更。
3. 打 tag `v0.1.0-rc.4`，由 Release 工作流构建：
   - `p2p-net-v0.1.0-rc.4-linux-x86_64-musl`（推荐）
   - `p2p-net-v0.1.0-rc.4-linux-x86_64-gnu`
   - `SHA256SUMS`
4. 下载资产、校验 SHA256、运行 `--version`/`--help`；Release 说明写明配置路径与加入顺序提示。
5. 更新票 015 的验收命令为 rc.4。

## 验收

- CI 与 Release 全绿；资产可下载、校验匹配、musl 可启动。
- 不把 loopback/netns/模拟介绍写成真实三机成功；真实三机由票 015 执行。

## Resolution

- 分支：`feat/rc4-config-path`，基于 `main` `5214468`；票 023 提交 `000fc90`。
- 本地验证（2026-12-02，Linux 5.4 x86_64，先 `source env.sh`）：fmt/clippy/test（302 唯一用例）/`cargo build --locked --release --workspace` 通过；手工验证 `config init/path/show/check --config` 与 `--config` 前置形式。
- 文档：README/STATUS/SPEC 已记录 rc.4 的 `--config` 与加入提示。
- 待执行：tag `v0.1.0-rc.4`、push、GitHub Release、资产下载与 SHA256/启动校验。
