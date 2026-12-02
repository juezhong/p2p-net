---
id: 010
title: sudo/无 XDG_RUNTIME_DIR 时控制 socket 路径回退
status: open
blocked_by: []
blocks: [012, 014]
assignee: Claude Code
---

# sudo/无 XDG_RUNTIME_DIR 时控制 socket 路径回退

依据：[docs/SPEC.md](../docs/SPEC.md) §10.4、§11。用户实测：

```text
sudo ./p2p-net run --config ./fedora-net.toml
run: XDG_RUNTIME_DIR is not set; cannot place the control socket
```

## 问题

`default_socket_path()` 只读取 `$XDG_RUNTIME_DIR`。`sudo` 通常会清空该变量，
于是 `run` 直接退出 3，`status`/`pair`/`doctor` 也无法定位 socket。这是 v0.1
的可用性缺陷，不是用户配置错误。

## 交付

1. `net-core/src/control.rs` 新增 `default_runtime_dir()`，按优先级返回：
   - 非空的 `$XDG_RUNTIME_DIR`；
   - `euid == 0` 时的 `/run`（socket 路径变为 `/run/p2p-net/control.sock`）；
   - 存在且属主为当前 euid 的 `/run/user/<uid>`；
   - `$TMPDIR`（或 `/tmp`）下的 `p2p-net-<uid>`。
   - 已存在的候选目录必须是目录且属主为当前 euid；否则跳过/报错，避免复用
     他人的 0700 目录。
2. `default_socket_path()` 基于该目录返回 `.../p2p-net/control.sock`；`run`、
   `pair`、`status`、`disconnect`、`doctor` 共用同一逻辑。
3. 保持目录 0700、socket 0600、退出删除的既有语义；错误信息改为中文。
4. 测试：
   - 无 XDG 时仍返回可用路径；
   - 路径优先级用纯函数注入 `xdg/euid/tmpdir` 覆盖；
   - 目录属主检查在可用环境下覆盖，无法覆盖时写明原因。

## 验收

- 在 `sudo` 且未设置 `XDG_RUNTIME_DIR` 的 shell 中，`run` 能创建控制 socket，
  同一 `sudo` 下的 `status`/`pair` 可以连接。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo test --workspace` 通过。
- 不引入新的网络服务；socket 仍是本机 Unix socket。
