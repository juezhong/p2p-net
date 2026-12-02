---
id: 036
title: reserve 命令语法、帮助与分阶段文案修正
status: open
blocked_by: []
blocks: [015, 037]
assignee: Claude Code
---

# reserve 命令语法、帮助与分阶段文案修正

## 背景

rc.6 实测中，用户按提示粘贴回执失败：

```text
p2p-net> reserve ack p2pack1:AQEC7Lo0o06JUdyfZEIQkYEoZg
未知命令：reserve ack p2pack1:...
```

帮助只写 `reserve [ack|cancel|forget]`，没有说明：
- `reserve ack` 需要**无参数**执行后再粘贴回执；
- `reserve ack <回执>` 这种更自然的内联形式不被接受；
- 回执大小写敏感，但解析器先做了统一小写（`crates/net-cli/src/interactive/menu.rs:175-192` 的注释与实现）。

另外，裸 `reserve` 每执行一次就新分配一个地址；用户在确认回执过程中误执行，凭空多出 `.3` 预留。`invite` 在连接阶段还打印配置阶段提示（`crates/net-cli/src/interactive/pairing.rs:212`），容易被误解。

## 发现

1. `parse_reserve` 只接受 `[]`、`["ack"]`、`["cancel", ip]`、`["forget", inviter, ip]`；`reserve ack <receipt>` 落到 `None`，外层报“未知命令”。
2. 帮助/菜单文案（`menu.rs:86`、`menu.rs:215`）与实际参数不符：没有 `reserve ack <RECEIPT>`、`reserve list`、`reserve cancel/forget` 的完整形式。
3. 单独粘贴 `p2pack1:` 被当成未知命令并脱敏；没有任何“你是不是想执行 `reserve ack <回执>`”的提示。
4. 裸 `reserve` 无条件新建预留；没有列表、没有“已有半预留/半确认”的提示，容易误分配。
5. 配置管理模式头部/帮助仍以 `config path|show|init` 为主（`crates/net-cli/src/interactive/mod.rs:238`、`338-342`），虽然直接输入 `path/show/init` 可用，但帮助没有体现；用户明确希望去掉 `config` 前缀。
6. `invite` 打印“config 阶段的短入网凭证...”的提示（`pairing.rs:212`），连接阶段不应再出现配置阶段说明。
7. `invite` 的“已用: .1, .4”没有区分“已持久化成员”和“预留”，用户无法判断 `.2/.3` 的状态。

## 目标

1. **`reserve` 子命令语法完整且与帮助一致**
   - `reserve`：新建预留（裸命令语义按票 036/038 的防误分配规则；见下）。
   - `reserve ack`：交互提示粘贴回执。
   - `reserve ack <RECEIPT>`：内联接受 `p2pack1:`；必须保留原始大小写，不能用小写化后的 token。
   - `reserve cancel <IP>`：owner 显式释放。
   - `reserve forget <INVITER> <IP> [--yes]`：成员删除远程孤儿。
   - `reserve list`：列出本机/远程活跃预留与状态（`Offered`/`Acknowledged`），以及可选的 `Released` 墓碑（标注）。
   - 帮助文本逐条写出上述形式；菜单里的 `reserve [ack|cancel|forget]` 改为准确形式。

2. **未知命令的智能提示**
   - 输入以 `p2pack1:` 开头：提示“检测到入网回执，请执行 `reserve ack <回执>`”。
   - 输入以 `p2pjoin1:` 开头：提示“检测到入网凭证，请运行 `config init` 并选择加入方”。
   - 输入 `ack`：提示 `reserve ack`。
   - 仍对完整凭证/回执脱敏，不回显全文。

3. **裸 `reserve` 防误分配**
   - 若本机已有活跃本地预留（`Offered`/`Acknowledged`），裸 `reserve` 不静默再分配；先列出这些预留，并提示用 `reserve list`、`reserve ack`、`reserve cancel <IP>` 或显式 `reserve new`（名称可定）创建新预留。
   - 只有确认“确实要为另一个加入方新建”时才分配下一个地址。
   - 这条与票 034 的“裸 invite 复用已确认预留”配套：配置阶段不应因重复执行而制造孤儿地址。

4. **config 模式去前缀**
   - 配置管理模式头部与 `help` 直接显示 `path | show | init | set-address <ADDR> | doctor | help | quit`。
   - 保留 `config path/show/init/set-address` 作为兼容别名；引擎模式也可接受 `path`/`show` 等直观别名（若与现有命令冲突则只保留 config 模式）。
   - 更新相关测试。

5. **分阶段文案**
   - `invite`/`join` 只打印连接阶段说明，删除“config 阶段短凭证”的提示；`reserve`/`config init` 只打印配置阶段说明。
   - `invite` 输出分区展示：已持久化成员、活跃预留（本地/远程）、本次分配地址；不再笼统写“已用”。
   - `reserve ack` 成功后的下一步提示归票 034，但文案必须指向连接阶段的 `invite`。

6. **测试**
   - `reserve ack p2pack1:...` 内联成功；大小写不同的合法回执不被破坏；`reserve ack` 交互仍可用。
   - `reserve list`/`cancel`/`forget` 解析与帮助一致；错误参数给出 usage。
   - 单独粘贴回执/凭证得到对应提示；未知命令仍脱敏。
   - 已有活跃预留时裸 `reserve` 不新增；`reserve new`（或等价）可显式新增。
   - config 模式 `path/show/init` 与 `config path/...` 都可用，帮助展示直接形式。
   - `invite`/`join` 输出不含 config 阶段提示。

## 验收

- 用户可以按帮助一次性完成 `reserve ack <回执>`，不会再出现“未知命令”。
- 帮助与实际解析完全一致；config 模式可以用 `path`/`show`/`init`。
- 裸 `reserve` 不会因为重复执行制造新的孤儿预留；有活跃预留时先列出并要求明确动作。
- 连接阶段输出不再混入配置阶段说明。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖票 033；与票 034、035、037 配套。
- 不改预留生命周期（无自动过期）。
