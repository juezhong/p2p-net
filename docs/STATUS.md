# p2p-net 状态交接

> 2026-12-01：v0.1 规格冻结，按 [issues/001](../issues/001-workspace-skeleton.md)–[009](../issues/009-acceptance-status.md) 开始实现。以最新源代码、分支与测试输出为准，而不是只凭本文。

## 当前状态

- 项目阶段：**实现进行中**。任务图已建立，代码从 M0 开始；具体进度看 `issues/` 的 `status` 与本文件后续更新。
- 实现依据：[docs/SPEC.md](SPEC.md)（唯一实现规格）；任务图：[issues/](../issues/)；`docs/ARCHITECTURE.md` 只保留高层结构与不变量。
- 语言：Rust + Tokio；v0.1 交付 CLI；v0.2 Android 自有 VpnService App；v0.3 桌面 TUI/GUI。
- SDK：`p2p-sdk` **0.2.0**，本地分支 `feat/adr-0004-data-plane`（`e2f5cfb`），包含 `TransportTuning`、`LinkOptions { prefer_shared_path }`、`max_datagram_size()`、`DirectPeerError::NoDirectPath`。该分支**未推送**，因此 workspace 暂用绝对 `path` 依赖；发布前必须改为固定 `git` rev（见 SPEC §4.4、§15 与 issues/001）。
- 已决范围：L3 TUN + QUIC DATAGRAM；full mesh（目标 2–5、上限 8）；手工两两配对；无中继/无信令服务器；MTU ≤1160、v0.1 不做应用层分片；不做 L2/广播/LAN 自动发现。
- 未验证项：见 [SPEC.md](SPEC.md) §16；未实测前不得对外声称可用。

## 下一步（实现票）

M0 [001](../issues/001-workspace-skeleton.md) → M1 [002](../issues/002-linux-tun.md)/[003](../issues/003-packet-link-engine.md) → M2 [005](../issues/005-quic-link-pairing.md)/[006](../issues/006-cli-run-pair-status.md)/[004](../issues/004-netns-e2e.md) → M3 [007](../issues/007-failure-mtu-reconnect.md) → M4 [008](../issues/008-cli-complete-packaging.md) → [009](../issues/009-acceptance-status.md) 验收。

阻塞：v0.1 Gate 的**真实双机**验收尚未进行；SDK 分支未推送，跨平台 CI 与发布 rev 固定仍未完成。

## 历史状态（2026-12-01 之前）

- 规范完成、实现未开始；仓库只有文档与 LICENSE。该状态已由本节取代。
