---
id: 018
title: 配置路径与免 root 配置管理
status: open
blocked_by: [017]
blocks: [019, 020, 022]
assignee: Claude Code
---

# 配置路径与免 root 配置管理

## 交付

1. **路径解析（net-core）**
   - 优先级：`P2P_NET_CONFIG` > 显式 `--config`（`run`）> `sudo` 调用者的 XDG 配置 > 当前用户 XDG 配置。
   - 普通用户：`$XDG_CONFIG_HOME/p2p-net/config.toml`，未设置时 `$HOME/.config/p2p-net/config.toml`。
   - `sudo` 时以 `SUDO_UID` 查询 passwd 得到调用者 home，使用其 `~/.config/p2p-net/config.toml`；不读取 root 的 `HOME`，不使用 `/etc`。
   - 彻底删除 `/etc/p2p-net/config.toml` 默认；直接 root 登录时使用 root 自己的 XDG 配置。
   - 解析结果附带来源（env / 显式参数 / sudo 调用者 / 当前用户），供 `config path` 展示。
2. **配置管理命令**
   - `p2p-net config init`：普通用户可运行；按创建/加入角色生成配置，加入角色从 INVITE 读取分配地址与地址簿（依赖 020；本票先留接口）。
   - `p2p-net config path`：打印当前配置绝对路径与来源。
   - `p2p-net config show`：打印配置内容（不含 INVITE/REPLY，配对文本从不落盘）。
   - 交互模式启动时始终打印“配置: <路径>（<来源>）”。
3. **权限与属主**
   - 文件 0600、新建 `p2p-net` 目录 0700；已存在的共享父目录不改权限。
   - root 进程在 `sudo` 场景写配置时，写入后 `chown` 到 `SUDO_UID:SUDO_GID`；新建目录同样归调用者。
   - 原子写入（同目录临时文件 + rename），拒绝跟随符号链接覆盖。
4. **非 root 交互**
   - 无引擎且非 root：不再因 `XDG_RUNTIME_DIR`/无法创建 TUN 直接退出 3；进入配置管理（至少 `config path/show/init`、`doctor`、`help`、`quit`），并提示启动引擎用 `sudo p2p-net`。
   - 需要引擎的命令给出明确提示，不误报为配置错误。

## 验收

- 普通用户运行 `p2p-net config init` 能在 `~/.config/p2p-net/config.toml` 创建 0600 文件，不需要 sudo。
- `sudo p2p-net config path` 输出调用者的路径，而不是 `/root/...` 或 `/etc/...`；文件属主仍是调用者。
- 代码与文档中不存在 `/etc/p2p-net` 默认路径。
- 路径优先级、sudo 映射、权限/属主、符号链接拒绝均有单元测试。

## Resolution

（实现后填写：分支、提交 SHA、测试命令与结果。）
