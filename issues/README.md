# p2p-net v0.1 实现票

本目录是 `docs/SPEC.md` 的实现任务图。票不是步骤清单：每张票有 `blocked_by` / `blocks`，只有依赖全部关闭后才能开工；同一时刻可并行处理 frontier 上的票。

## 约定

- `status: open | in-progress | closed`；认领时写 `assignee`。
- 票号即依赖引用；关闭时在票内追加 `## Resolution`（分支、提交 SHA、测试命令与结果、遗留风险），并更新 `docs/STATUS.md`。
- 本阶段按用户要求**不 push、不开 PR**；`## Resolution` 记录实现提交 SHA 代替 PR 链接，不得编造 PR 编号。
- 所有实现必须通过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。
- `docs/SPEC.md` 是唯一规格；票内与规格冲突时先改规格再改代码。
- 真实双机 / 真实 NAT 证据不能由 loopback、netns 或 CI 冒充；未实测写“未验证”。

## 里程碑映射

| 票 | 里程碑 |
| --- | --- |
| [001](001-workspace-skeleton.md) | M0 |
| [002](002-linux-tun.md)、[003](003-packet-link-engine.md) | M1 |
| [004](004-netns-e2e.md)、[005](005-quic-link-pairing.md)、[006](006-cli-run-pair-status.md) | M2 |
| [007](007-failure-mtu-reconnect.md) | M3 |
| [008](008-cli-complete-packaging.md) | M4 |
| [009](009-acceptance-status.md) | Gate |

## SDK 基线

`p2p-sdk` 0.2.0 本地分支 `feat/adr-0004-data-plane`（`e2f5cfb`），尚未推送；`Cargo.toml` 使用本地 `file://` git URL + 固定 `rev`。SDK 推送/合并后只需把 URL 换成 GitHub 地址，见 [001](001-workspace-skeleton.md)。
