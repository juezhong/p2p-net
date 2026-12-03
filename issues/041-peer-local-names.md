---
id: 041
title: 本机可设置 peer 显示名并用名称寻址
status: closed
blocked_by: []
blocks: [042, 043]
assignee: Claude Code
---

# 本机可设置 peer 显示名并用名称寻址

## 背景

rc.8 真机测试中，A 已能看到自动学到的 `fedora-vm`，但：

```text
p2p-net> disconnect fedora-vm
未知命令：disconnect fedora-vm（输入 help 查看帮助）
p2p-net> disconnect 10.77.0.2
peer 10.77.0.2: 已关闭
```

用户希望自己给朋友起一个本机记得住的名字（例如“老王”），用名称执行 `disconnect` / `invite`，不必记 IP，也不必依赖对方的主机名；IP 继续保留。名称只能用于本机显示和输入寻址，不能成为身份、信任、路由、地址分配或成员判定依据。

现状：`PeerConfig.label` 是显示名，票 039 只会在为空时写入自动学到的 hostname，CLI 没有设置/修改入口；命令解析只接受 `VirtualIp`，裸 `disconnect` 还使用启动时的旧配置（见票 042）。

## 目标

1. **本机改名命令**：
   - 交互菜单新增 `peers rename <IP|名称> <新名称>`（可给中文别名）与 `peers rename <IP|名称> --clear`；`peers` 无参数行为不变。非交互 CLI 如可行也提供同义子命令（`p2p-net peers rename ...`）。
   - 新增 actor 命令（例如 `Command::RenamePeer { peer, label: Option<String> }`）：只允许已配置 peer；用 `sys::sanitize_display_name` 净化（去首尾空白、拒绝空/控制字符、截断 64 字符），拒绝“看起来像 IP”的名称并在错误中说明。
   - 显式改名必须持久化到 `config.toml` 的 `[[peers]] label`（原子写、0600、属主规则沿用现有配置写入）；写盘失败返回错误且不改变内存，避免重启后名字消失。`--clear` 写回无 label，之后对端下一次 roster 可能重新填入 hostname。
   - 改名只改本机显示：不广播、不改变对端视图、不进入凭证/INVITE/REPLY，不改变信任、路由、地址、成员判定；允许重名。自动学到的 hostname 仍只在 label 为空时写入，绝不覆盖本机显式设置的名字。
2. **名称寻址**：
   - 所有指向已配置 peer 的命令参数接受“虚拟 IP 或唯一显示名”：交互 `invite [目标]`、`invite <目标>`、`disconnect <目标>`，以及非交互 `p2p-net pair <目标>`、`p2p-net disconnect <目标>`（若某命令本票不改，需在票内说明理由）。
   - 解析顺序：先按 `VirtualIp` 解析；失败再在**引擎实时状态快照**的 `PeerStatus.display_name` 中精确匹配（trim 后）。不得使用 CLI 启动时加载的旧 `NetworkConfig` 作运行时成员/名称来源。
   - 唯一匹配 → 对应虚拟 IP；零匹配 → 可操作错误（提示 `peers` 查看名称）；多个同名 → 报错并列出所有匹配的 IP，绝不静默选第一个。
   - 解析只发生在 CLI；发给 actor 的仍是 `VirtualIp`，actor 继续做最终校验，不信任 CLI 快照。
   - `reserve cancel`/`reserve forget` 等以预留地址为参数的命令本票不强制支持名称（预留可能尚未成为持久 peer）；文档明确，避免把同名误解析成另一个地址。
3. **显示与选择一致性**：
   - `peers`、`status`、裸 `invite` 的候选列表、裸 `disconnect` 的活动会话列表、确认提示都统一显示 `10.77.0.2 (老王)`；IP 始终保留。
   - 裸 `invite` 与裸 `disconnect` 都以“带 IP + 名称 + 状态”的编号列表呈现，由用户选择；不得只显示短地址或省略名称。
   - 名称为空/非法时只显示 IP，不回显未净化内容。
4. **文档与帮助**：
   - 菜单帮助、`peers --help`、README 的重连/断开示例、SPEC §2/§8.1/§11.4。
   - 明确“名称是本地别名，不是身份；允许重名；不参与任何协议判断”。
5. **测试**：
   - actor：改名成功持久化并出现在快照；非法/超长按 64 字符截断（与 039 一致）/控制字符/IP 形名称拒绝；未配置 peer 拒绝；写盘失败报错且内存不变；`--clear` 生效；旧 status JSON 兼容。
   - 解析：IP、唯一名称、未知名称、重复名称、首尾空白；名称不改变最终 `Pair`/`Disconnect` 的 IP。
   - CLI：`disconnect <名称>`、`invite <名称>`、裸选择列表与单候选显示名称；旧配置无 peer 但引擎有 peer 的场景不得再走名称外的旧路径（与票 042 的实时快照修复配套）。
   - 名称仅显示：改名后连接、地址、预留、roster、控制消息载荷均不受影响。

## 交付

- actor 改名命令与持久化、CLI 解析/展示/帮助、测试与文档。

## 验收

- 已连接/已配置的 `.2` 设置本机名称“老王”后，`peers`、`status`、裸 `invite` 候选列表、裸 `disconnect` 活动列表都显示 `10.77.0.2 (老王)`；`disconnect 老王`、`invite 老王` 与使用 IP 等价。
- 重名时报歧义并列出 IP；不存在的名称给出可操作错误。
- 重启引擎后本机名称仍保留；对方看到的名字不受影响。
- 名称从不进入信任、路由、地址和成员判定。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 依赖票 039 的 `display_name` 与净化工具；与票 040/042 配套，真实双机验证归票 015。
- 不新增配置格式：继续使用 `[[peers]] label`；不引入持久身份。

## Resolution

- 分支：`feat/041-peer-names`；提交 `40de0a8`（改名命令与原子持久化）、`87e7f2c`（名称寻址与显示）、`31c032f`（文档）；合并 `aa00bde` 合入 `feat/v0.1-rc9`。评审修复 `fef4f52`/`f75d75f` 随 `9c0b053` 合入。
- 结果：新增 `Command::RenamePeer { peer, label }`、交互 `peers rename <IP|名称> <新名称>`/`--clear` 与非交互同义命令；仅允许已配置 peer，`sanitize_display_name` 去空白、拒绝空/控制字符、截断 64 字符并拒绝 IP 形名称；经 `write_peers_atomic` 原子写回 `[[peers]] label`，写盘失败报错且内存不变。`invite`/`disconnect`/`pair` 目标先按 IP、再按实时 `QueryStatus` 的 `display_name` 精确解析；重名报歧义并列出 IP，零匹配给 `peers` 提示；候选/选择列表统一显示 `IP (名称)`。名称只在本机显示/输入寻址，不广播、不进入信任/路由/地址/成员判定。`Roster.names` 只通告本机 hostname，本地别名不再转发；票 039 已增补说明。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；最终唯一用例 540，0 failed / 0 ignored（含改名持久化/非法名称/写盘失败/重名/实时快照解析/显示）。
- 残余：真实双机与跨重启的改名持久化、重名歧义、名称寻址未验证，归票 015；`reserve cancel`/`reserve forget` 仍只接受 IP；`Roster.names` 不再转发第三方名称，属票 041 的本地别名隔离取舍。
