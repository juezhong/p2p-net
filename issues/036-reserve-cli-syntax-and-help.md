---
id: 036
title: reserve 命令语法、帮助与严格分阶段文案
status: closed
blocked_by: []
blocks: [015, 037]
assignee: Claude Code
---

# reserve 命令语法、帮助与严格分阶段文案

## 背景

rc.6 实测中：

```text
p2p-net> reserve ack p2pack1:AQEC7Lo0o06JUdyfZEIQkYEoZg
未知命令：reserve ack p2pack1:...
```

帮助只写 `reserve [ack|cancel|forget]`，没有说明 `reserve ack` 需要无参数执行后再粘贴，也没有说明内联形式不被接受；回执大小写敏感，而解析器先做了小写化（`crates/net-cli/src/interactive/menu.rs:175-192`）。

另外，裸 `reserve` 每执行一次就新分配一个地址（误产生 `.3`）；`invite` 在连接阶段还打印 config 阶段提示（`crates/net-cli/src/interactive/pairing.rs:212`）。用户明确要求：**config 阶段只出现 config 阶段内容，连接阶段只出现连接阶段内容，不能混**。

## 发现

1. `parse_reserve` 只接受 `[]`、`["ack"]`、`["cancel", ip]`、`["forget", inviter, ip]`；`reserve ack <receipt>` 落到 `None`。
2. 帮助/菜单（`menu.rs:86`、`menu.rs:215`）与实际参数不符，没有 `ack <RECEIPT>`、`list`、`cancel/forget` 的准确形式。
3. 单独粘贴 `p2pack1:` 被当成未知命令并脱敏，没有“请执行 `reserve ack <回执>`”的提示。
4. 裸 `reserve` 无条件新建；没有列表/已有预留提示。
5. 配置管理模式头部/帮助仍以 `config path|show|init` 为主（`interactive/mod.rs:238`、`338-342`），虽然直接 `path/show/init` 可用，帮助没有体现。
6. `invite` 打印 config 阶段提示；`join`/`reserve` 也有阶段混用文案风险。
7. `invite` 的 `已用: .1, .4` 没有区分持久成员与预留。

## 目标

1. **`reserve` 子命令与帮助一致**
   - `reserve`：新建预留（防误分配规则见下）。
   - `reserve ack`：交互提示粘贴回执。
   - `reserve ack <RECEIPT>`：内联接受 `p2pack1:`；保留原始大小写，不能使用小写化 token。
   - `reserve cancel <IP>`：owner 显式释放。
   - `reserve forget <INVITER> <IP> [--yes]`：成员删除远程孤儿。
   - `reserve list`：列出本机/远程活跃预留（`Offered`/`Acknowledged`）及状态；可标注 `Released` 墓碑。
   - 帮助逐条写出上述形式，删除含糊的 `[ack|cancel|forget]`。

2. **未知命令提示**
   - 输入以 `p2pack1:` 开头：提示执行 `reserve ack <回执>`。
   - 输入以 `p2pjoin1:` 开头：提示运行 `config init` 并选择加入方。
   - 输入 `ack`：提示 `reserve ack`。
   - 仍对完整凭证/回执脱敏。

3. **裸 `reserve` 防误分配**
   - 若本机已有活跃本地预留（`Offered`/`Acknowledged`），裸 `reserve` 不静默再分配；先列出，并提示 `reserve list` / `reserve ack` / `reserve cancel <IP>` / 显式 `reserve new`（名称可定）。
   - 只有明确“为另一个加入方新建”时才分配。
   - 如果票 035 采用“离线仅初始 `.1`”方案，config 模式的裸 `reserve` 也遵循同样前置检查。

4. **config 模式去前缀**
   - 配置管理模式头部与 `help` 直接显示 `path | show | init | set-address <ADDR> | doctor | help | quit`。
   - 保留 `config path/show/init/set-address` 兼容别名；引擎模式至少接受 `path`/`show` 直观别名（若与现有命令冲突则只在 config 模式启用）。
   - 更新测试。

5. **严格分阶段文案**
   - `invite`/`join`：只打印连接阶段说明与 INVITE/REPLY；不出现 config 凭证、config init、`reserve` 等词。
   - `reserve`/`config init`：只打印 config 阶段说明；不出现 `join`、连接 INVITE 等词（票 037 的 `reserve ack` 自动生成连接 INVITE 时，也只输出“复制这段 INVITE 给对方执行 join”，不混入 config 步骤）。
   - `invite` 输出按票 034：不打印任何配置性地址；只输出可复制粘贴的 INVITE 文本与一句连接阶段说明。
   - `reserve` 输出只输出 `p2pjoin1:` 凭证与加入方 config init 步骤，不打印连接阶段内容。

6. **测试**
   - `reserve ack p2pack1:...` 内联成功；大小写不同的合法回执不被破坏；`reserve ack` 交互仍可用。
   - `reserve list`/`cancel`/`forget` 解析与帮助一致；错误参数给 usage。
   - 单独粘贴回执/凭证得到对应提示；未知命令仍脱敏。
   - 已有活跃预留时裸 `reserve` 不新增；显式新建可用。
   - config 模式 `path/show/init` 与 `config ...` 都可用；帮助展示直接形式。
   - `invite`/`join` 输出不含 config 阶段词；`reserve`/`config init` 输出不含连接阶段词。

## 验收

- 用户可以按帮助一次性完成 `reserve ack <回执>`。
- 帮助与实际解析完全一致；config 模式可用 `path`/`show`/`init`。
- 裸 `reserve` 不会重复制造孤儿预留。
- config/connection 文案严格分层，互不出现。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖票 033；与 034、035、037 配套。
- 不改预留生命周期（无自动过期）。

## Resolution

- 分支：`feat/036-reserve-cli`；合并提交 `c95d920`（`--no-ff`）合入 `feat/v0.1-rc6`；最终审查修复 tip `8739420`。
- 提交：`b6f8ce2`（reserve 语法/守卫/未知命令提示/配置模式直连）、`e20e387`（SPEC 同步）。
- 结果：支持 `reserve`、`reserve new`、`reserve ack`、`reserve ack <RECEIPT>`（保留大小写）、`reserve cancel <IP>`、`reserve forget <INVITER> <IP> [--yes]`、`reserve list`；帮助与解析一致；活跃本地预留存在时裸 `reserve` 不分配；`p2pack1:`/`p2pjoin1:`/`ack` 给出对应命令提示并脱敏；配置模式直接 `path|show|init|set-address|doctor|help|quit`，保留 `config ...` 别名；config/connection 文案严格分层。
- 审查修复：解析与列表渲染去重；`pending_broadcast` 在引擎列表可见；`is_sensitive_input` 恢复 `starts_with`。
- 测试：同票 034 命令全绿；唯一用例 460，0 failed。
- 残余：引擎 `reserve list` 的快照不含 `Released` 墓碑（离线模式显示）；真实多机归票 015。
