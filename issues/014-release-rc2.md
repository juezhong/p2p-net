---
id: 014
title: v0.1.0-rc.2 构建与发布
status: open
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
