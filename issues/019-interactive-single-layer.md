---
id: 019
title: 交互流程单层化与命令式菜单
status: closed
blocked_by: [017, 018, 020]
blocks: [022]
assignee: Claude Code
---

# 交互流程单层化与命令式菜单

## 交付

1. **首次运行单层化**
   - 删除“角色选择只生成配置 → 启动引擎 → 菜单里再选创建/加入”的双层流程。
   - 角色选择只发生在普通用户的 `p2p-net config init`（018）：
     - 创建邀请：写入本机 `.1` 配置 + 一次性“创建待办”。
     - 加入邀请：粘贴 INVITE，读取分配地址/地址簿生成配置，并把 INVITE 写入一次性 0600 待办。
   - `sudo p2p-net` 启动时消费待办，不再询问角色：
     - 创建待办：启动引擎 → 自动生成 INVITE → 提示粘贴 REPLY → 提交 → 显示比较码并确认 → 进入菜单。
     - 加入待办：启动引擎 → 自动用待办中的 INVITE `JoinInvite` → 显示 REPLY 与比较码 → 确认 → 进入菜单 → 删除待办。
   - 没有待办或已有配置：直接进入命令菜单；不在菜单前再次询问角色。
   - `sudo p2p-net` 无调用者配置：打印“先运行普通用户 `p2p-net config init`”后退出，不生成配置、不进入角色选择。
   - 首次动作失败时保留可用会话（引擎已启动则继续菜单），错误提示后可重试；不静默退出。
2. **命令式菜单**
   - 命令：`status`、`peers`、`invite`、`join`、`disconnect`、`doctor`、`config`、`help`、`quit`。
   - 启动时打印一次完整命令菜单；之后提示符为 `p2p-net> `，不再重复打印整屏；`help` 重新打印。
   - 不再显示数字选择；数字不作为主界面（解析层可保留兼容别名或直接拒绝，以 SPEC 为准）。
   - `invite` 默认自动分配下一个地址；`invite <IP>` 用于对已知 peer 重新配对。
   - `config` 显示路径/来源/内容入口（调用 018）。
3. **退出与信号**
   - 保持现有语义：只停止本进程启动的引擎；附着的引擎不动；`quit`/SIGINT/SIGTERM 清理 TUN/路由/socket。
4. **测试**
   - 命令解析（全部命令、未知命令、help）。
   - 待办决策函数：创建待办直接产生 invite 动作，加入待办直接产生 join 动作，不存在第二次角色选择。
   - 无配置的 root 启动只输出引导，不创建配置。
   - 待办只消费一次；加入成功后删除，失败后保留或按 018 规则处理。
   - 菜单只打印一次（启动）与 `help` 时打印。

## 验收

- 普通用户 `p2p-net config init` 选择创建后，`sudo p2p-net` 首次启动直接看到 INVITE，而不是先问角色或回到 `p2p-net>`。
- 普通用户 `p2p-net config init` 选择加入并粘贴 INVITE 后，`sudo p2p-net` 首次启动直接看到 REPLY 与比较码。
- `sudo p2p-net` 在没有配置时只提示先运行 `p2p-net config init`。
- 之后界面只显示 `p2p-net> `，输入 `status`/`invite` 等命令工作；`help` 能看到完整菜单。

## Resolution

- 分支：`feat/019-interactive`（基于集成分支 `feat/v0.1-rc3-intro` tip `1b29cd7`；完成前 `git merge feat/v0.1-rc3-intro` 为 up to date）。
- 提交：
  - `ad64221` `feat(net-cli): 启动消费待办并改为命令式交互菜单`
  - 本文件提交：`docs(issues): 填写票 019 Resolution`
- 待办消费接口：
  - `interactive::plan_session(StartupAction, config_exists, Option<PendingAction>) -> StartupPlan`：纯决策函数，创建待办 → `CreateInvite`，加入待办 → `JoinInvite(String)`，无待办 → `Menu`，无调用者配置 → `GuideNoCallerConfig`，非 root 无引擎 → `ConfigManagement`；不再二次询问角色。
  - `read_pending_action` 只调用 `pending::read_pending`（不删除）；待办损坏时只告警并清理，绝不记录 INVITE 内容。
  - 创建待办启动后走 `pairing::pair_create`（020 自动分配下一个地址）→ INVITE → 粘贴 REPLY → 比较码确认 → 菜单；加入待办走 `pairing::pair_join(&invite)` → REPLY/比较码确认 → 菜单。失败只打印错误并保留引擎/会话进入菜单，**同时保留待办**供下次启动重试；仅当首次创建/加入动作成功后才由 `finish_pending` 删除待办。
  - 附着已有引擎时不重复启动；有待办按同一规则读取，否则直接菜单。
- rc.3 审查修复（019 偏差修正）：
  - 原实现用 `take_pending` 在首次动作前读+删，join 失败后待办已丢失；现改为先 `read_pending`，动作成功后 `clear_pending`，失败保留。损坏待办仍告警并清理。
  - 测试：`pending_is_read_without_being_consumed_before_the_first_action`、`pending_is_cleared_only_after_a_successful_first_action`、`corrupt_pending_is_warned_about_and_cleared`。
- 菜单接口：
  - `interactive::menu::parse_menu(&str) -> Option<MenuAction>`；动作 `Status | Peers | Invite { peer: Option<VirtualIp> } | Join | Disconnect { target: Select|Peer(VirtualIp)|All } | Doctor | Config { action: Path|Show|Init } | Help | Quit`。
  - `menu_text()` 在启动时打印一次，`help_text()` 供 `help` 重印；数字 1–9 与旧别名仅作兼容解析，菜单与帮助只展示命令。
- 测试（2026-12-02，Linux 5.4 x86_64，先 `source env.sh`）：
  - `cargo fmt --all -- --check`：通过。
  - `cargo clippy --workspace --all-targets -- -D warnings`：通过，无警告。
  - `cargo test --workspace`：通过。net-cli 单元 61、`config_commands` 8、`config_check` 4、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1；net-core 单元 187、`quic_loopback` 2；0 failed / 0 ignored。
  - SKIP：`netns_e2e` 的超大包子断言仍按既有原因 SKIP（内核分片/拒绝，由 003 组件测试覆盖），不计为通过。
- 未纳入本票：地址分配与 INVITE 信封（020）、介绍控制流（021）、真实双机/三机手工验收（015）。票状态保持 open。
