---
id: 024
title: v0.1.0-rc.4 构建与发布
status: closed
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
- 发布执行：`main` @ `782422a`；tag `v0.1.0-rc.4` 已推送；GitHub Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.4>。资产 `sha256sum -c` 全部 OK；musl `--version`/`--help` 正常；gnu 在本地旧 glibc 上按预期报 `GLIBC_2.38` 缺失。SHA256：musl `7f5ce818f289c71b39e5f90977a8e67d5eaf706056cbddbe033008c4a1ec6bf6`，gnu `a9dc23b107bdd0dad5fc17cef213d917531f5b4689ceaf05ed4b54bbbae8a725`。
- 发布后仍未验证：真实双机/三机、真实 NAT、`NoDirectPath`、重连与清理，归票 015。
