---
id: 013
title: 零手写配置与自动虚拟 IP
status: closed
blocked_by: [012]
blocks: [014]
assignee: Claude Code
---

# 零手写配置与自动虚拟 IP

依据：[docs/SPEC.md](../docs/SPEC.md) §8、§9；用户要求不再手写
`virtual_ip`、`prefix_len`、`mtu`、peer 表，也不要求管理密钥文件。

## 设计结论

- 不新增用户管理的密钥：现有 INVITE/REPLY 已包含 TLS 临时身份与 HMAC，
  配对码本身就是凭据；持久身份密钥不是 v0.1 的必要条件。
- 配置文件仍作为内部稳定接口保留，但由交互流程自动生成；高级用户仍可手写。
- 两节点默认值：网络名 `p2p`、前缀 `/24`、MTU `1160`、TUN `p2pnet0`。
  创建方 `10.77.0.1`，加入方默认 `10.77.0.2`。

## 交付

1. 交互初始化（接入 012 的无参数流程）：
   - 创建方：自动写 `virtual_ip = 10.77.0.1`、peer `10.77.0.2`。
   - 加入方：粘贴 INVITE 后，用 `decode_pairing_text` 读取对方虚拟 IP，自动
     推导本机 IP（同 /24 内对方末位 `+1`/`-1`，避开 0/255），写配置。
   - 写入路径：`euid == 0` → `/etc/p2p-net/config.toml`；否则 XDG 配置路径；
     `P2P_NET_CONFIG` 可覆盖。文件权限 0600。
   - 保存后运行配置校验；失败时打印具体字段，不启动引擎。
2. 加入方保存 INVITE，守护进程启动后自动执行 JoinInvite，避免重复粘贴。
3. `net-core` 新增配置序列化/保存 API（`NetworkConfig → ConfigFile → TOML`），
   与现有 `ConfigFile` 解析保持 roundtrip。
4. 文档：README/SPEC 说明「交互模式无需手写配置」与默认虚拟 IP；保留手写配置
   的高级用法。默认按需启动、退出清理 TUN；完全不提供 systemd，文档不涉及 systemd。
5. 测试：IP 推导、TOML roundtrip、文件权限、无效 INVITE/冲突 IP 的错误路径。

## 验收

- 两台全新机器各自运行 `sudo p2p-net`，只靠交换一条 INVITE 和一条 REPLY
  即可完成配对，不要求用户编辑配置文件。
- 现有 `run --config` / `config check` / 手写配置仍然可用。
- fmt/clippy/test 通过。

## Resolution

- 分支：`ticket/013-zero-config`（基于 `feat/v0.1-ux-interactive` @ 09f2dbc）
- 实现提交：`8d3f7cc8a1eb661899572dcf88724d45a2c1fe34` feat(cli): 交互模式自动生成配置与虚拟 IP（ticket 013）
- 变更文件：
  - `crates/net-cli/src/interactive.rs`：把首轮角色选择抽成纯函数 `build_init_config` / `config_for_invite` / `creator_config`；加入方解码 INVITE 后按末位 ±1 推导本机地址并保留 INVITE 供自动加入；`persist_config` 负责渲染、0600/0700 权限、保存后重新解析校验；新增推导边界、无效 INVITE、自/重复/跨子网、权限与 roundtrip 单测。
  - `crates/net-core/src/config.rs`：为现有 `render_config`（`NetworkConfig → ConfigFile → TOML`）补充程序化生成配置（含空 peer）的 roundtrip 测试。
  - `README.md`：新增「交互式快速开始（无需手写配置）」，说明默认虚拟 IP、INVITE/REPLY 交换与路径优先级；手写配置保留为高级路径。
  - `docs/SPEC.md` §8.1/§8.2/§11：记录交互自动分配、路径优先级、0600/0700 与保存后校验；未修改任何 systemd 段落。
- 测试命令与结果：
  - `cargo fmt --all -- --check`：通过
  - `cargo clippy --workspace --all-targets -- -D warnings`：通过（0 warning）
  - `cargo test --workspace`：通过。net-cli 单测 46 passed；cleanup 1 passed、config_check 4 passed、run_dry_run 1 passed；net-core 单测 129 passed；netns_e2e / quic_loopback / tun_kernel 各 1 passed；doc-tests 0。
- 手工/测试证据（debug 二进制，全部使用 `P2P_NET_CONFIG`，未写 `/etc`）：
  - 创建方：`sudo -n env P2P_NET_CONFIG=<临时路径> p2p-net`，输入 `1` → 写出 `virtual_ip = "10.77.0.1"`、peer `10.77.0.2`；文件 0600、新建目录 0700；`config check` 通过；退出后 `ip link show p2pnet0` 不存在，控制 socket 已清理。
  - 加入方：构造合法 `p2pnet1:` 信封（对方 `10.77.0.1`），输入 `2` 并粘贴 → 自动推导 `10.77.0.2`、peer `10.77.0.1`；文件 0600、目录 0700；引擎启动后自动打印「正在使用刚粘贴的 INVITE 加入…」并执行 `JoinInvite`（无重复提示）；dummy SDK 文本被引擎以 `invalid pairing text` 拒绝后退出码 2，引擎停止、无 `p2pnet0` 与控制 socket 残留；`config check` 通过。
  - 现有 `run --config` / `config check` / 手写配置入口未改动。
- 未验证/风险：
  - 两台真实机器的交互式「创建邀请/加入邀请」端到端配对未执行（归 ticket 015）；自动 `JoinInvite` 仅用 dummy SDK 文本验证到「引擎确实发起 JoinInvite」这一层。
  - root 默认路径 `/etc/p2p-net/config.toml` 仅单测覆盖；手工冒烟刻意使用 `P2P_NET_CONFIG`，未触碰系统目录。
  - 已存在的父目录不会被 chmod（避免把 `/tmp` 等共享目录改成 0700）；只有本次新建的父目录保证 0700。
  - `derive_self_ip` 只按末位 ±1 推导，不探测真实冲突；v0.1 的冲突检测仍在配对阶段（`PairingError::Conflict`）。

## 评审补充（2026-12-02，不重开此票）

- 角色到配置的策略已移入 `net-core::config_init`（`InitRole`、`config_for_creator`、`config_for_invite`、`derive_self_ip`），`net-cli` 只负责把用户输入映射为 `InitRole` 并写文件。
- 加入方的 INVITE 只在本次交互运行的内存中保留，**不写入磁盘**（SPEC §9.1 禁止配对文本落盘）。若引擎启动后自动 `JoinInvite` 失败，会话继续运行，用户可通过「加入邀请」重新粘贴 INVITE；无需修改已生成的配置文件。

