# p2p-net 实现票

本目录是 `docs/SPEC.md` 的实现任务图。票不是步骤清单：每张票有 `blocked_by` / `blocks`，只有依赖全部关闭后才能开工；同一时刻可并行处理 frontier 上的票。

- 001–051：v0.1 Linux x86_64 CLI（已发布）。
- 052–064：v0.2 Windows 10/11 x64 GUI（已发布 `v0.2.0`）。
- 065–077：v0.3 Android 17 arm64-v8a App（规格已定，未实现；见 SPEC §19）。

## 约定

- `status: open | in-progress | closed`；认领时写 `assignee`。
- 票号即依赖引用；关闭时在票内追加 `## Resolution`（分支、提交 SHA、测试命令与结果、遗留风险），并更新 `docs/STATUS.md`。
- 实现提交在 `feat/*` 分支，验证通过后合入 `main` 并推送；`## Resolution` 记录分支、
  提交 SHA、测试命令与结果。发布相关变更按 tag 走 GitHub Release，不编造 PR 编号。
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
| [010](010-runtime-dir-fallback.md) | UX：sudo/运行时目录 |
| [011](011-chinese-cli-help.md) | UX：中文帮助 |
| [012](012-interactive-cli.md) | UX：交互式 CLI |
| [013](013-zero-handwritten-config.md) | UX：零手写配置 |
| [014](014-release-rc2.md) | 发布 rc.2 |
| [015](015-real-two-machine-acceptance.md) | 手工 Gate（rc.10） |
| [016](016-no-systemd.md) | UX：完全移除 systemd |
| [017](017-spec-v01-introduction.md) | 规格：单层交互/XDG/顺序地址/介绍 |
| [018](018-config-path-privilege.md) | UX：配置路径与免 root |
| [019](019-interactive-single-layer.md) | UX：单层交互与命令菜单 |
| [020](020-sequential-address-roster.md) | 多节点：顺序地址与地址簿 |
| [021](021-peer-introduction.md) | 多节点：介绍与自动建链 |
| [022](022-release-rc3.md) | 发布 rc.3 |
| [023](023-explicit-config-path-and-join-guidance.md) | UX：显式配置路径与加入提示 |
| [024](024-release-rc4.md) | 发布 rc.4 |
| [025](025-config-directory-path.md) | UX：配置目录路径与诊断 |
| [026](026-explicit-pending-and-address-semantics.md) | UX：移除 pending，邀请方分配连续地址 |
| [027](027-invite-address-lifetime.md) | 地址：邀请失败不占用地址 |
| [028](028-verify-local-no-release.md) | 本地验证（不发布） |
| [029](029-release-rc5.md) | 发布 rc.5 |
| [030](030-config-init-input-and-guidance.md) | UX：config init 接收短入网凭证 |
| [031](031-manual-pairing-timeout-and-reply.md) | 配对：取消超时与 6 位码 |
| [032](032-pairing-persistence-and-control-consistency.md) | 一致性：持久化与控制面 |
| [033](033-address-reservation-ack-and-broadcast.md) | 地址：预留持久化、回执与广播 |
| [034](034-invite-reuses-reservation-address.md) | 地址：连接阶段不再分配/推荐地址 |
| [035](035-config-mode-reserve.md) | UX：config 模式凭证与离线冲突防护 |
| [036](036-reserve-cli-syntax-and-help.md) | UX：reserve 语法、帮助与严格分阶段文案 |
| [037](037-simplify-pairing-flow.md) | UX：简化配对流程（严格分阶段） |
| [038](038-invite-candidate-selection.md) | UX：裸 invite 优先预留并列出候选 |
| [039](039-peer-hostname-display.md) | UX：记录并显示 peer hostname |
| [040](040-graceful-offline-notice.md) | UX：优雅退出通告离线并自动关闭会话 |
| [041](041-peer-local-names.md) | UX：本机 peer 名称与名称寻址 |
| [042](042-reinvite-active-session.md) | UX：实时断开选择与重新邀请活动会话 |
| [043](043-release-rc9.md) | 发布 rc.9 |
| [044](044-control-message-id-dedup.md) | 修复：控制消息 ID 与重放 |
| [045](045-graceful-leave-reliable-delivery.md) | 修复：退出通知可靠投递与快速离线 |
| [046](046-drop-counter-semantics.md) | UX：丢包计数与展示 |
| [047](047-release-rc10.md) | 发布 rc.10 |
| [048](048-log-noise-cleanup.md) | 清理：预留快照与拆除日志噪声 |
| [049](049-crash-detection-latency.md) | 修复：崩溃断链检测时延（rc.11） |
| [050](050-reconnect-boundary-and-terminal.md) | 设计：重连能力边界与终止出口（rc.11） |
| [051](051-release-v0.1.0.md) | 发布 v0.1.0（仅 Linux x86_64） |

## v0.2 Windows 里程碑映射

| 票 | 里程碑 | 依赖 |
| --- | --- | --- |
| [052](052-net-core-platform-split.md) | 预因子：平台面拆分 | 无 |
| [053](053-embedded-engine-facade.md) | 预因子：Engine facade/序号/快照 | 052 |
| [054](054-wintun-provider.md) | Wintun provider + TUN 自检 | 053 |
| [055](055-net-engine-ipc.md) | net-engine + 命名管道（mock TUN） | 053 |
| [056](056-windows-first-end-to-end.md) | 首个 Windows 真实端到端（headless） | 054、055 |
| [057](057-tauri-config-wizard.md) | GUI：数据目录 + 配置向导 | 052、053 |
| [058](058-tauri-start-stop-uac.md) | GUI：启动/停止 + UAC + 运行面板 | 056、057 |
| [059](059-tauri-pairing.md) | GUI：添加成员/配对/peer 行 | 058 |
| [060](060-tauri-recovery-diagnostics.md) | GUI：边界状态/恢复/诊断/离线预留 | 059 |
| [061](061-nsis-installer.md) | NSIS 安装包（基础） | 054、058 |
| [062](062-uninstall-thorough-cleanup.md) | 卸载彻底清理 + 共享驱动保护 | 061 |
| [063](063-windows-acceptance.md) | Win10/11 ↔ Linux 真机验收 | 059、060、062 |
| [064](064-release-v0.2.0.md) | v0.2.0 发布与文档收口 | 063 |

依赖图（frontier 从上到下）：

```text
052 ─► 053 ─┬─► 054 ─┐
            └─► 055 ─┴─► 056 ─► 058 ─┬─► 059 ─► 060 ─┐
052+053 ─────► 057 ─────────────┘      └─► 061 ─► 062 ─┴─► 063 ─► 064
```

- 052–056 是可并行的预因子/平台路径；057 可与 054–056 并行。
- 061 可在 058 后与 059/060 并行；063 必须等 059、060、062 全部关闭。
- CI 可以验证构建、单测、mock 与安装/卸载 smoke；真机证据只认 SPEC §18.11 的真实 Windows 10/11 x64 ↔ Linux v0.1.0。
- 截至 2026-12-03：052/053 已关闭；054–062 为 `in-progress`（源码合并、真机验收未执行）；063（真机验收）与 064（发布）保持 open。没有 Windows 真机证据，按 SPEC §18.9 不得创建 tag/Release。

## v0.3 Android 里程碑映射

| 票 | 里程碑 | 依赖 |
| --- | --- | --- |
| [065](065-platform-neutral-gui-runtime.md) | 平台中立 GUI runtime 接缝（预因子） | 无 |
| [066](066-android-shell-and-config-wizard.md) | Android 空壳与配置向导 | 065 |
| [067](067-android-ci-and-signing.md) | Android CI 构建与签名基线 | 066 |
| [068](068-android-vpnservice-tun-fd.md) | 启动 VPN 与 TUN fd | 066 |
| [069](069-android-in-process-engine.md) | Android 进程内引擎接入 | 068 |
| [070](070-android-pairing-control-plane.md) | Android 配置与配对控制面 | 069 |
| [071](071-android-first-peer-ping.md) | Android 首连与 ping | 070 |
| [072](072-android-multipeer-tcp-udp-mtu.md) | Android 多成员、TCP/UDP 与 MTU | 071 |
| [073](073-android-background-lifecycle.md) | Android 后台生命周期 | 071 |
| [074](074-android-permissions-network-switch.md) | Android 权限与网络切换 | 071 |
| [075](075-android-diagnostics-export.md) | Android 诊断导出 | 071 |
| [076](076-android-17-acceptance.md) | Android 17 真机验收 | 067、072–075 |
| [077](077-release-v0.3.0.md) | Android `v0.3.0` 发布 | 076 |

依赖图：

```text
065 → 066 → {067, 068}
068 → 069 → 070 → 071
071 → {072, 073, 074, 075}
{067, 072, 073, 074, 075} → 076 → 077
```

- 065–075 可部分并行；076 必须等 067 与 072–075 全部关闭；077 必须等 076 真机通过。
- 真机证据只认 SPEC §19.11 的 Android 17 arm64-v8a 真机清单；不做模拟器，Android 14–16 标“未在真机验证”。
- 截至 2026-12-11：065 已关闭；066–075 为 `in-progress`（代码已合入 `feat/android-v0.3`，Android CI 构建与 16 KiB/签名校验通过，真机验收未执行）；已发布预发布 `v0.3.0-rc.1` 供维护者真机验证。067 的 release 签名 secret 尚未配置，RC 为调试签名；076/077 保持 open。

## SDK 基线

`p2p-sdk` 0.2.0，GitHub `https://github.com/juezhong/p2p-sdk`，固定
`rev = e2f5cfb…`（ADR-0004 已合入 SDK `main`）。`Cargo.lock` 锁定同一 rev，
干净 checkout 可直接构建。
