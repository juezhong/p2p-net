---
id: 013
title: 零手写配置与自动虚拟 IP
status: open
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
   的高级用法。默认按需启动、退出清理 TUN，不提供 systemd unit、也不要求常驻；
   systemd 只在文档中作为可选高级用法一句带过，需要开机自启时由用户自行配置。
5. 测试：IP 推导、TOML roundtrip、文件权限、无效 INVITE/冲突 IP 的错误路径。

## 验收

- 两台全新机器各自运行 `sudo p2p-net`，只靠交换一条 INVITE 和一条 REPLY
  即可完成配对，不要求用户编辑配置文件。
- 现有 `run --config` / `config check` / 手写配置仍然可用。
- fmt/clippy/test 通过。
