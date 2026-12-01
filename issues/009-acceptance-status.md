---
id: 009
title: v0.1 验收、状态与交接
status: closed
blocked_by: [002, 003, 004, 005, 006, 007, 008]
blocks: []
assignee: Claude Code
---

# v0.1 验收、状态与交接

依据：[docs/SPEC.md](../docs/SPEC.md) §1.2、§12、§16、§17。

## 交付

1. 全量验证并记录**真实输出**：
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`（记录 passed/ignored/failed 与关键用例名）
   - userns/netns 测试是否实际执行或 skip 及原因
2. 更新 `docs/STATUS.md`：日期、分支、提交、SDK 依赖（本地 path 0.2.0、未推送）、API 概览、测试证据、**未验证项**清单。
3. 更新 `README.md` 状态行与用法；核对 `AGENTS.md` / `WORKFLOW.md` 不再说“无实现代码”。
4. 逐票补 `## Resolution`（提交 SHA、测试、遗留风险），把 `status` 改为 `closed`；保持任务图 `blocked_by/blocks` 一致。
5. 更新工作区 wayfinder 记录 `.scratch/p2p-net-v0/tickets/020-sdk-spec.md` 与 `map.md`：p2p-net 已消费 SDK 0.2.0；说明 SDK 未推送、p2p-net 未推送。
6. 输出一份**手工验收清单**（两台真实 Linux 机器）：LAN、至少一种 NAT、防火墙 `NoDirectPath`、拔网重连、超大包、默认路由/DNS 未变、退出无残留、3 台 full mesh。

## 验收

- 所有票关闭；文档与代码一致；没有把 loopback/netns/CI 结果写成真实双机成功。
- 明确列出 v0.1 Gate 中**未满足**的手工项（真实双机）与发布阻塞（SDK rev 未推送、path 依赖）。

## 备注

- 本票只做验证、文档与收口，不新增功能；发现问题回到对应票修复。
- `docs/STATUS.md` 是状态权威；不得只写“已完成”而不给命令与计数。

## Resolution

- 分支：`feat/v0.1-implementation`；验收基线 tip `7f6deed3aafd0320b0ffa4b264ce1cefc7cf7849`（`merge: address code review findings`）。本票只改文档，文档提交位于该 tip 之上。
- 验证（Linux 5.4.0-150-generic / rustc 1.100.0 / cargo 1.100.0）：
  - `cargo fmt --all -- --check` → exit 0。
  - `cargo clippy --workspace --all-targets -- -D warnings` → exit 0；仅有 `p2p-sdk` 依赖 manifest 的 cargo lint 提示。
  - `cargo test --workspace` → **150 passed / 0 failed / 0 ignored**：net-cli 单元 25、`cleanup` 1、`config_check` 4、`run_dry_run` 1、net-core 单元 116、`netns_e2e` 1、`quic_loopback` 1、`tun_kernel` 1、doc-tests 0。
  - `cargo build --release` → exit 0，`target/release/p2p-net` 14 MB。
  - `netns_e2e`、`quic_loopback`、`tun_kernel`、`cleanup`、`run_dry_run`、`config_check` 均真实执行；`netns_e2e` 的输出包含真实 SDK 经 veth 配对、比较码一致、ICMP/TCP/UDP 成功与 TUN/路由清理。
- 显式 SKIP：仅 `netns_e2e` 的 oversize 子断言（`skipped:not reproducible through the kernel; covered by the 003 component test`），未计为通过；本次无环境驱动的 skip，0 ignored。
- 发布阻塞：`p2p-sdk` 0.2.0 分支 `feat/adr-0004-data-plane` @ `e2f5cfb` 未推送，`Cargo.toml` 仍为绝对 `path` 依赖，必须改为 `git` URL + 固定 `rev`；在此之前 `.github/workflows/ci.yml` 无法在干净 checkout 运行。分支未推送、未开 PR。
- 手工 Gate：SPEC §12.2 的真实双机（LAN、至少一种 NAT、防火墙 `NoDirectPath`、拔网重连、超大包、默认路由/DNS、无残留、3 节点 full mesh）**未执行**；自动化 loopback/netns 结果不代表真实网络成功。清单见 `docs/STATUS.md` §7。

### Addendum：依赖形态与最终 tip

- 验收后追加 `3dbae44`（`fix(build): pin p2p-sdk via local git rev`）：SDK 依赖由绝对 `path` 改为本地 `file://` git URL + 固定 `rev`，避免 `cargo fmt --all` 改写 SDK 检出；最终全量验证在该提交上重跑并全绿（150 个唯一用例）。
