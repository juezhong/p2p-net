---
id: 030
title: config init 以短入网凭证完成加入方配置
status: closed
blocked_by: []
blocks: [015, 033]
assignee: Claude Code
---

# config init 以短入网凭证完成加入方配置

## 背景

rc.5 真实双机测试中，加入方在 `config init` 的“输入邀请方给你的地址”提示处直接粘贴了 INVITE。程序把它当 IPv4 地址解析，输出：

```text
config init: 地址无效: invalid TOML: invalid IPv4 address: p2pnet1:<整个 INVITE>
```

然后直接退出；用户补输的 `10.77.0.2` 和 `2` 被配置管理菜单当成未知命令。邀请方用 `--config DIR` 初始化后，提示仍让用户运行不带 `--config` 的 `sudo p2p-net`，实际会报“未找到调用者配置”。

用户进一步明确：**邀请方只给一个东西，加入方直接粘贴；不要记住/输入 IP；这个动作属于 config 阶段。** 配置阶段两台机器还没有建立连接，不能传数据，所以这个“东西”不能是连接阶段的 SDK INVITE，而应该是一个短小的**入网凭证**；加入方回一个短**入网回执**。SDK INVITE/REPLY 仍然只用于连接阶段（票 031）。

## 目标流程

1. **邀请方（已在线并同步）**
   - 执行地址预留动作（建议菜单 `reserve`；它不是连接阶段的 SDK `invite`）。
   - 从地址簿分配下一个地址（如 `.3`），生成短**入网凭证**，把 pending reservation **原子写入 0600 预留文件**（不是只放内存），写盘成功后再广播 `Offered`。
   - 凭证只含：版本、邀请方末段地址、分配地址、roster 末段、随机 nonce；不含 SDK INVITE、证书或候选地址。
   - 只输出这一段凭证和加入方步骤；不再让用户抄/发 IP。
   - 生成后立即向已连接成员广播 `Offered` 预留（见票 033），不要等回执后才广播；否则 C 回执慢时 D 仍可能抢 `.3`。写盘失败时不要广播、不要打印可用凭证。
2. **加入方（config 阶段，无需 root）**
   - `config init` 选择加入方后，提示：`粘贴邀请方给你的入网凭证（以 p2pjoin1: 开头）: `。
   - 校验凭证；把 `assigned_ip` 写为 `virtual_ip`，把 roster 去重后写为 peer 表；不要求用户知道/输入 IP。
   - 打印短**入网回执**（以 `p2pack1:` 开头），让用户发回邀请方。
   - 配置阶段只写本地配置，不连接、不信任、不广播；配对成功后才提交成员关系。
3. **邀请方确认回执**
   - 邀请方在菜单粘贴回执（建议 `reserve ack`）；校验 nonce/地址后把预留标为 `Acknowledged` 并广播（见票 033）。
   - 此时仍然**不更新 roster/peer 表**，因为 C 还没上线；只在预留表中占住 `.3`。其他节点分配时跳过 `.3`，所以 B 给 D 会得到 `.4`。
4. **连接阶段**
   - 邀请方为已确认的 `.3` 生成连接用的长 SDK INVITE；加入方在菜单 `join` 粘贴一次，生成 REPLY；没有 6 位比较码、没有应用层超时（票 031）。
   - 连接成功后邀请方才持久化 C 为 peer、广播 roster；其他节点把 `.3` 从预留转为已持久化成员。
5. **C 迟迟不上线**
   - 预留**没有自动过期**；只有邀请方显式 `reserve cancel`/删除，或配置文件/预留文件被删除时才释放。A 的引擎/进程退出/下线都不释放，重启从预留文件恢复；收到广播的成员也把远程预留写入自己的文件（票 033），所以 B 在线、A 下线时 `.3` 仍然被跳过。owner 离线删除配置/预留文件时，远端成员不会自动知道，需要在成员上显式 `reserve forget`；owner 在线应先 `reserve cancel` 广播。
   - 显式取消/删除时先写 `Released` 再广播，`.3` 回到可用池；C 若已写配置但未连接，需要重新 `config set-address` 或重新入网。

## 凭证设计（短，不是 SDK INVITE）

建议格式：

```text
p2pjoin1:<base64url(payload)>
payload:
  v: 1
  net: <1 byte 网络标识或 0>
  inviter: <1 byte 末段，如 1>
  assigned: <1 byte 末段，如 3>
  roster: <1..8 bytes 末段列表，含 assigned>
  nonce: <8 bytes 随机数>
```

- 固定 `10.77.0` 前缀不写入；只传末段，凭证长度约 40–80 字符。
- 不含 SDK INVITE/证书/候选地址；因此 config 阶段不需要保存配对文本，也不需要 SDK `PendingCreator`。
- 回执建议：

```text
p2pack1:<base64url(payload)>
payload:
  v: 1
  inviter: <1 byte>
  assigned: <1 byte>
  nonce: <8 bytes，来自凭证>
  joiner_nonce: <8 bytes 随机数>
```

- 回执只表示“C 已接受这个地址并写好配置”，不建立信任；真正认证仍在连接阶段由 SDK 完成。
- 凭证/回执只通过可信带外渠道交换；如果未来有本地发现/控制通道，可自动回传，当前先支持手动粘贴。

## 发现（rc.5）

1. **无效输入直接中止，不重试**
   - 角色选择与加入地址都只读一次；解析失败就 `return ExitCode::from(2)`（`crates/net-cli/src/config_cmd.rs:67-95`）。
   - 在配置管理模式里，`config init` 返回后外层循环继续读 stdin，补输的地址/角色变成 `未知命令`（`crates/net-cli/src/interactive/mod.rs:209-235`）。
2. **IP 解析错误复用了 TOML 错误，且回显敏感文本**
   - `VirtualIp::from_str` 用 `ConfigError::Parse(format!("invalid IPv4 address: {s}"))`（`crates/net-core/src/config.rs:63-70`），该变体显示为 `invalid TOML: {0}`（`crates/net-core/src/error.rs:17`）。
   - 错误里带完整输入；输入是凭证/INVITE 时整段文本进入 stderr/日志。
3. **启动引导假定二进制叫 `p2p-net` 且没有 `--config`**
   - `NEXT_STEP`（`crates/net-cli/src/config_cmd.rs:26`）、`config init` 的“下一步”（同文件 `106-119`）、`GUIDE_NO_CALLER_CONFIG`（`crates/net-cli/src/interactive/mod.rs:35-36`）、配置管理模式头与 `NeedsEngine`（同文件 `203`、`230`）、`require_config`（同文件 `409`）都写死 `sudo p2p-net`。
   - 用户实际运行版本化文件名并用了 `--config`；`sudo p2p-net` 要么命令不存在，要么解析到别的路径。`init` 只在 `explicit.is_some()` 时打印自定义路径（`config_cmd.rs:115-119`），用 `P2P_NET_CONFIG` 时连这一行都没有，而 `sudo` 默认不继承该变量。
4. **未知命令回显可能泄露凭证/INVITE**
   - 主菜单与配置管理模式都把整行输入放进 `未知命令：{input}`（`crates/net-cli/src/interactive/mod.rs:232-234`、`327-330`）。
5. **地址摘要与输入格式不一致**
   - INVITE 摘要显示 `给你的地址: .2`；config init 只接受完整 IPv4。改为短凭证后，摘要和提示都要按凭证格式重写。
6. **小问题：`disconnect` 选择序号 0 被当成 1**
   - `index.saturating_sub(1)` 把 0 映射到第一个 peer（`crates/net-cli/src/interactive/pairing.rs:100-107`）。

## 交付

1. **加入方 `config init` 接收短入网凭证**
   - 角色 2 的提示改为“粘贴入网凭证”。
   - 校验 `v/net/inviter/assigned/roster/nonce`；`assigned` 在 `.2`–`.254`，roster 同 /24、去重、含邀请方与 assigned。
   - 写入本机地址和 peer 表；打印短回执；不要求用户输入/记忆 IP。
   - 保留 `config init --address ADDR` 作为脚本兼容，但交互主路径是凭证。
2. **可重试的交互**
   - 凭证/回执解析失败时重新提示，不退出；空行/EOF/`q` 视为取消。
   - 只有全部输入有效后才写配置；取消或失败不留下配置或临时文件。
   - 错误不得包含完整凭证/回执；以 `p2pjoin1:`/`p2pack1:` 开头但无效时给“凭证无效/回执无效”而不是“地址无效”。
3. **邀请方输出**
   - 只给一段短凭证；附一行：`加入方运行 config init → 选择 2 → 粘贴这段凭证`。
   - 明确说明这不是连接阶段的 INVITE；连接阶段会另发长 INVITE。
   - 根据票 033 广播预留；不要打印需要抄写的 IP。
4. **专用错误与脱敏**
   - 不再用 `ConfigError::Parse` 表示地址/凭证解析失败；新增 `ConfigError::InvalidAddress`/`InvalidCredential` 或等价变体，错误不含完整输入。
   - 主菜单/配置管理模式未知命令：以 `p2pjoin1:`/`p2pnet1:` 开头或长度超阈值时，只打印“已隐藏凭证/配对文本”。
   - 配置管理模式为 `config set-address` 增加“地址无效”分支，不落到 `Unknown`。
5. **精确的启动命令**
   - 用当前可执行文件路径和最终配置文件绝对路径生成下一步命令；只要来源不是默认 XDG（显式 `--config`、`P2P_NET_CONFIG`、自定义 `XDG_CONFIG_HOME`），一律打印：
     `sudo <当前可执行文件> --config <配置文件>`
   - `GUIDE_NO_CALLER_CONFIG`、配置管理模式提示、`require_config`、`config show/path` 的 `NEXT_STEP` 都按解析结果生成，不再写死 `p2p-net`。
   - 使用 `--config` 但文件不存在时，区分“路径下没有配置”和“没有默认调用者配置”，提示用相同 `--config` 初始化。
6. **序号校验**
   - `disconnect`/任何序号选择拒绝 0 和越界值，不默认到第一个 peer。
7. **测试**
   - 交互：粘短凭证→写入本机地址与 peer 表、打印回执；非法凭证→提示→重试；输出不含完整凭证；EOF 取消不写文件。
   - 凭证/回执 roundtrip：末段编码、roster 去重、nonce 匹配、错误版本/子网/重复地址被拒绝。
   - `config init --config DIR` 与 `P2P_NET_CONFIG=DIR` 的输出包含当前可执行文件和 `--config`；`sudo` 无 `--config` 的错误指向同一路径。
   - `config set-address nope` 在配置管理模式报“地址无效”，不报未知命令，不回显输入。
   - `disconnect` 序号 0/越界被拒绝。

## 验收

- 邀请方只输出一段短入网凭证；加入方在 `config init` 粘贴后即得到正确本机地址与 peer 表，不需要知道任何 IP，并打印回执。
- 在错误提示处粘贴凭证得到明确提示且可以继续；终端/日志不出现完整凭证。
- 配置阶段不连接、不信任、不广播 roster；配对成功后才提交成员关系。
- 短凭证不是 SDK INVITE；连接阶段仍用长 INVITE/REPLY（票 031）。
- 预留没有自动过期；只有显式取消/删除或配置/预留文件删除才释放。
- A 重启或 A 下线、B 仍在线时，`.3` 仍是预留；B 重启后仍从文件恢复并跳过 `.3`。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 备注

- 地址预留的广播、回执确认、跨节点跳过与释放见票 033；连接阶段的无 6 位码/无超时见票 031。
- 本票只记录 rc.5 自检与用户设计决定，未改代码。真实双机验收仍归票 015。

## Resolution

- 分支：`ticket/030-config-credential`；合并提交 `46f10f5`（`--no-ff`）合入 `feat/v0.1-rc6`；审查修复后集成分支 tip `e06ea03`。
- 提交：`c550bc9`（`net-core::credential` 短凭证/回执）、`4e1cb14`（`config init` 接收凭证、重试、精确启动指引、脱敏）、`43f77c5`（SPEC）；`9315391` 为全局审查修复。
- 结果：加入方在 `config init` 粘贴 `p2pjoin1:`，写入本机地址与 roster 并打印 `p2pack1:`；非法输入重试、EOF/空行取消不写；启动指引按当前可执行文件与配置绝对路径生成；`disconnect` 拒绝序号 0；错误不再回显凭证全文。邀请方实际生成凭证由票 033 的 `reserve` 接入。
- 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 414，0 failed / 0 ignored（Linux x86_64，`source env.sh`）。
- 残余：配置阶段不建立信任，连接阶段仍用 SDK INVITE/REPLY；SDK 拒绝 REPLY 时需重新生成 INVITE。真实双机/三机归票 015。
