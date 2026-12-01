---
id: 009
title: v0.1 验收、状态与交接
status: open
blocked_by: [002, 003, 004, 005, 006, 007, 008]
blocks: []
assignee:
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
