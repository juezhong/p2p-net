---
id: 014
title: v0.1.0-rc.2 构建与发布
status: closed
blocked_by: [010, 011, 012, 013, 016]
blocks: [015]
assignee: Claude Code
---

# v0.1.0-rc.2 构建与发布

依据：[docs/ARTIFACTS.md](../docs/ARTIFACTS.md)、`.github/workflows/{ci,build-binaries,release}.yml`。

## 交付

1. 在 `feat/v0.1-ux-interactive` 上完成 010–013，跑：
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --locked --release --workspace`
2. 合并到 `main`，等待 GitHub CI 通过。
3. 打 tag `v0.1.0-rc.2` 并推送，由 Release 工作流构建：
   - `p2p-net-v0.1.0-rc.2-linux-x86_64-musl`（推荐，静态）
   - `p2p-net-v0.1.0-rc.2-linux-x86_64-gnu`（glibc ≥ 2.38）
   - `SHA256SUMS`
4. 下载发布资产，校验 SHA256，运行 `--version`；在旧 glibc 主机上确认 musl
   可执行。
5. 更新 `docs/STATUS.md` 的版本、测试计数、发布 URL 与剩余手工 Gate；Release
   说明中写明 musl 推荐与 rc 状态。

## 验收

- GitHub CI 与 Release 工作流全绿；资产可下载、校验和匹配、musl 可启动。
- 不把 loopback/netns/CI 结果写成真实双机成功。

## Resolution

- 集成分支 `feat/v0.1-ux-interactive` @ `3014104`，合入 `main` 的合并提交
  `d7b54a5`；tag `v0.1.0-rc.2`（tag object `ecf6d53`，指向 `d7b54a5`）。
- 本地验证（`main` `d7b54a5`）：`cargo fmt --all -- --check`、
  `cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo test --workspace`（187 唯一用例，0 failed / 0 ignored）、
  `cargo build --locked --release --workspace` 全部通过。
- GitHub CI run `46794682072`（main，success）；Release run `46794828613`
  （success，含 gnu/musl 构建与 publish）。
- 发布资产：`p2p-net-v0.1.0-rc.2-linux-x86_64-musl`、
  `p2p-net-v0.1.0-rc.2-linux-x86_64-gnu`、`SHA256SUMS`；
  `sha256sum -c` 全部 OK；musl `--version` 输出 `p2p-net 0.1.0`；
  gnu 在本地旧 glibc 上按预期报 `GLIBC_2.38` 缺失（发布页已注明
  glibc ≥ 2.38，旧主机推荐 musl）。
- Release：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.2>
  （prerelease）；说明写明新增能力、musl 推荐与未验证项。
- 备注：历史中一条中间合并提交的签收被全局 hook 补成用户身份，已在发布前
  用只改提交消息的 rewrite 修正为 Claude Code；代码树与改写前逐字节一致。
- 剩余：真实双机手工 Gate（票 015）由用户执行；本发布不声称真实网络可用。
