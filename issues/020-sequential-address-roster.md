---
id: 020
title: 顺序地址分配、地址簿与运行时新增 peer
status: closed
blocked_by: [017, 018]
blocks: [019, 021, 022]
assignee: Claude Code
---

# 顺序地址分配、地址簿与运行时新增 peer

## 交付

1. **地址分配器（net-core）**
   - 地址簿 = 本机虚拟 IP + 配置中的全部 peer；分配下一个 = 地址簿中最大末位 + 1。
   - 从 `.2` 开始（创建者固定 `.1`）；跳过 `.0`/`.255`；超过 `.254` 返回明确错误。
   - `.1` 固定创建方；`.2`–`.254` 共 253 个可加入地址；地址簿含自身最多 254 个（`.1`–`.254`）。目标规模 2–5 台，硬上限 8 个 peer；该上限写入 SPEC 与错误提示。
   - 分配单调递增、**永不复用空洞**：`.3` 掉线后仍保留 `.3`，下一个新节点取当前最大 +1（例如 `.6`），`.3` 重启继续用自己的配置地址。
   - 邀请创建即预占并持久化；邀请未完成也不回收（v0.1 明确接受地址消耗）。
   - 加入方不得重新分配：从 INVITE 的 `assigned_ip` 读取；缺失时按兼容规则处理并记录。
2. **INVITE 信封 v2**
   - 信封：`{sdk, ip, assigned_ip?, roster?}`；`assigned_ip` 是创建方分配给加入方的地址，`roster` 是创建方当前地址簿（含自身）。
   - 加入方校验：`assigned_ip` 在 /24、非 `.0/.255`、不等于对方 IP、不与 roster 冲突；roster 去重、包含对方 IP。
   - 旧 `p2pnet1` 信封（无 `assigned_ip/roster`）仍可解码：按旧的对方 IP +1 规则兼容，并在日志标注 legacy。
   - 新信封仍使用 `p2pnet1:` 前缀；未知字段拒绝保持不变。
3. **运行时新增 peer 与配置写回**
   - 邀请创建时为未知 peer 注册进 actor 配置（`Idle` 状态），数据面在配对确认后照常 `add_peer`。
   - 配置写回：原子写入当前配置路径（018），0600，保留/恢复调用者属主；写到临时文件后 rename；失败时回滚内存并报错。
   - 地址簿合并：去重、忽略自身、校验同 /24、拒绝超过 8 个 peer；重复条目幂等。
4. **交互对接**
   - `config_for_creator` 不再预置 `.2`；首次创建邀请时分配。
   - `config_for_invite` 使用 `assigned_ip`，peers 来自 roster（去掉自身）。
   - 019 的 `invite` 默认调用分配器；`join` 使用新信封。
5. **测试**
   - 分配序列：`.2/.3/.4`；删除/离线不改变下一地址；`.254` 后报耗尽。
   - 信封 v2 往返、legacy 兼容、冲突/越界/重复拒绝。
   - 注册 peer → 写配置 → 重启加载后地址与属主保持。
   - 配置写回并发/失败路径（临时文件清理）。

## 验收

- A 连续创建三次邀请，分配 `.2/.3/.4`，配置每次都持久化。
- `.3` 离线后 A 再邀请得到 `.5`（若 `.4` 已分配）；`.3` 用原配置重启仍是 `.3`。
- 加入方配置的自身地址来自 INVITE，不是本地推导。
- 运行时新增 peer 不需要重启引擎。

## Resolution

- 分支：`feat/020-roster`（基于集成分支 `feat/v0.1-rc3-intro` tip `e4d402a`）。
- 提交：
  - `7981cac` feat(net-core): 新增顺序地址分配与地址簿合并
  - `70b0287` feat(net-core): 支持 INVITE v2 信封与分配地址
  - `f3ef727` feat(net-core): 运行时注册 peer 并原子写回配置
  - `bcd1d4a` feat(net-cli): 对接顺序地址与 v2 加入流程
  - 本票文档为独立 `docs(issues)` 提交。
- 关键接口：
  - `net_core::roster::{address_book, next_address, merge_peers}`；`ConfigError::AddressExhausted`（文案含 `.2`–`.254` 共 253 个可加入地址；地址簿含自身最多 254 个）。
  - `net_core::pairing::{encode_invite_v2, decode_envelope, PairingEnvelope, Pairing::create_assigning, Pairing::create_assigning_with}`；`encode_pairing_text`/`decode_pairing_text` 保持旧信封兼容。
  - `ActorHandle::spawn_persistent(config, data_plane, events, config_path, owner)`；`ActorHandle::spawn` 仍用于无持久化测试。
- 测试命令与结果（Linux x86_64，先 `source env.sh`）：
  - `cargo fmt --all -- --check`：通过。
  - `cargo clippy --workspace --all-targets -- -D warnings`：通过。
  - `cargo test --workspace`：通过。net-core 单元 187；net-cli 单元 57；`config_check` 4；`cleanup`、`run_dry_run`、`netns_e2e`、`tun_kernel` 各 1；`quic_loopback` 2（含 v2 信封往返）。
  - `netns_e2e` 的超大包子断言仍为 SKIP（内核不可稳定复现，由 003 组件测试覆盖），不计为通过。
- 未纳入本票：019 的启动待办消费与最终命令菜单、021 介绍控制流、真实三机验收（015）。
- rc.3 审查修复：运行时配置写回改为 `write_peers_atomic`，只替换 `[[peers]]`，保留手写 `[network]/[tun]/[log]` 与文件值，不持久化 CLI 覆盖（见票 018 Resolution）。地址上限措辞统一为“`.1` 固定创建方；`.2`–`.254` 共 253 个可加入地址；地址簿含自身最多 254 个”，`roster.rs` 实现不变。
