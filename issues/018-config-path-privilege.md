---
id: 018
title: 配置路径与免 root 配置管理
status: closed
blocked_by: [017]
blocks: [019, 020, 022]
assignee: Claude Code
---

# 配置路径与免 root 配置管理

## 交付

1. **路径解析（net-core）**
   - 优先级：`P2P_NET_CONFIG` > 显式 `--config`（`run`）> `sudo` 调用者 home 的配置 > 当前用户 XDG 配置。
   - 普通用户：`$XDG_CONFIG_HOME/p2p-net/config.toml`，未设置时 `$HOME/.config/p2p-net/config.toml`。
   - `sudo` 时以 `SUDO_UID` 查询 passwd 得到调用者 home，使用其 `~/.config/p2p-net/config.toml`；不读取 root 的 `HOME`，不使用 `/etc`。调用者的 `XDG_CONFIG_HOME` 在 `sudo` 下通常不保留，v0.1 不承诺读取；非默认位置请用 `P2P_NET_CONFIG` 或显式 `--config`。
   - 彻底删除 `/etc/p2p-net/config.toml` 默认；直接 root 登录时使用 root 自己的 XDG 配置。
   - 解析结果附带来源（env / 显式参数 / sudo 调用者 / 当前用户），供 `config path` 展示。
2. **配置管理命令**
   - `p2p-net config init`：普通用户可运行；按创建/加入角色生成配置，加入角色从 INVITE 读取分配地址与地址簿（依赖 020；本票先留接口）。
   - 创建角色在 `config init` 写一次性“待创建邀请”标记；加入角色把 INVITE 写入同目录 0600 待办文件（如 `pending-join.txt`），供下一次 `sudo p2p-net` 启动消费。
   - 待办文件不属于配置内容：`config show` 不显示 INVITE；消费后删除；绝不打日志。它是 §9.1 的唯一例外，需在 SPEC 与帮助文本中说明。
   - `p2p-net config path`：打印当前配置绝对路径、来源，以及待办文件路径（若存在）。
   - `p2p-net config show`：打印配置内容（不含 INVITE/REPLY）。
   - 交互模式启动时始终打印“配置: <路径>（<来源>）”；有待办时打印“待办: <路径>”。
   - `sudo p2p-net` 无配置时只打印：先用普通用户运行 `p2p-net config init`，再运行 `sudo p2p-net`；不生成 root 配置，不进入角色选择。
3. **权限与属主**
   - 文件 0600、新建 `p2p-net` 目录 0700；已存在的共享父目录不改权限。
   - root 进程在 `sudo` 场景写配置时，写入后 `chown` 到 `SUDO_UID:SUDO_GID`；新建目录同样归调用者。
   - 原子写入（同目录临时文件 + rename），拒绝跟随符号链接覆盖。
   - 待办文件由普通用户创建，root 只读并删除；删除失败不阻断启动，但记录警告。
4. **非 root 交互**
   - 无引擎且非 root：不再因 `XDG_RUNTIME_DIR`/无法创建 TUN 直接退出 3；进入配置管理（至少 `config path/show/init`、`doctor`、`help`、`quit`），并提示启动引擎用 `sudo p2p-net`。
   - 需要引擎的命令给出明确提示，不误报为配置错误。

## 验收

- 普通用户运行 `p2p-net config init` 能在 `~/.config/p2p-net/config.toml` 创建 0600 文件，不需要 sudo。
- 加入角色在 `config init` 粘贴 INVITE 后，配置与 0600 待办文件写入用户目录；`sudo p2p-net` 能读取待办并自动加入，消费后待办删除。
- `sudo p2p-net config path` 输出调用者的路径，而不是 `/root/...` 或 `/etc/...`；文件属主仍是调用者。
- `sudo p2p-net` 在无配置时只输出“先运行 p2p-net config init”的引导，不创建任何 root 配置。
- 代码与文档中不存在 `/etc/p2p-net` 默认路径。
- 路径优先级、sudo 映射、权限/属主、待办消费/删除、符号链接拒绝均有单元测试。

## Resolution

- 分支：`feat/018-config-path`（基于 `feat/v0.1-rc3-intro` tip `2d1bd69`；完成前 `git merge feat/v0.1-rc3-intro` 为 up to date）。
- 提交：
  - `4377bc0` `feat(net-core): 统一配置路径解析、原子写盘与一次性待办`
  - `c429c25` `feat(net-cli): config init/path/show 与免 root 配置管理`
  - `184858c` `fix(net-cli): root 无调用者配置时只打印引导`
  - 本文档提交：`docs(issues): 填写票 018 Resolution`
- 测试（2026-12-02，Linux 5.4 x86_64，rustc 1.100.0）：
  - `cargo fmt --all -- --check`：通过。
  - `cargo clippy --workspace --all-targets -- -D warnings`：通过，无警告。
  - `cargo test --workspace`：通过。net-core 单元 165、net-cli 单元 51、`config_check` 4、`config_commands` 8、`cleanup`/`run_dry_run`/`tun_kernel`/`quic_loopback`/`netns_e2e` 各 1；0 failed / 0 ignored。
  - SKIP：`netns_e2e` 的既有超大包子断言仍按原样 SKIP（内核分片/拒绝，非本票范围）；`config_store` 的 chown 失败用例在 root 环境下会 SKIP，本次以普通用户运行因此实际执行，属主正向用例用当前 euid/egid 验证。
- 提供接口（供 019/020 消费）：
  - `net_core::config_path::{resolve_config_path, resolve_with, sudo_owner, ConfigSource, ResolvedConfigPath, ConfigPathInputs}`；优先级 env > 显式 `--config` > sudo 调用者 > 当前用户。
  - `net_core::config_store::{write_config_atomic, write_secret_file, Owner}`：同目录 temp + rename、0600/0700、符号链接拒绝、属主恢复。
  - `net_core::pending::{PendingAction::{CreateInvite, JoinInvite(String)}, read_pending, clear_pending, take_pending, write_pending_create, write_pending_join}`；待办文件为 `<config_dir>/pending-create` 与 `<config_dir>/pending-join.txt`，本票不实现启动自动消费。
- 遗留：启动自动消费待办归票 019；顺序地址与 INVITE v2 归票 020；真实 `sudo`/双机手工流程归票 015 验证。
- rc.3 审查修复：新增 `config_store::write_peers_atomic`（读取现有 TOML，只替换 `[[peers]]`，保留 `[network]/[tun]/[log]` 与文件值，再原子写），actor 写回改用它，避免 `--virtual-ip/--tun-name/--mtu` 覆盖被持久化、避免丢失手写 `[log]`。测试：`write_peers_atomic_preserves_the_log_section_and_file_network_values`、`write_peers_atomic_rejects_peers_the_file_network_would_reject`、`runtime_overrides_are_not_written_back_and_the_log_section_is_kept`。`sudo` 路径措辞改为调用者 home 的 `~/.config/p2p-net/config.toml`，明确不承诺调用者的 `XDG_CONFIG_HOME`。
