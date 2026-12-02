---
id: 010
title: sudo/无 XDG_RUNTIME_DIR 时控制 socket 路径回退
status: closed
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

## Resolution

- 分支：`ticket/010-runtime-dir`（基于 `feat/v0.1-ux-interactive`）。
- 实现提交：`50d2fed`（`fix(control): 加固运行时目录回退并补齐测试`）。
- 改动文件：`crates/net-core/src/control.rs`、`crates/net-cli/src/run.rs`。
- 结论：`default_runtime_dir()` 顺序为 XDG → root 的 `/run` → 存在且属主匹配的
  `/run/user/<uid>` → `$TMPDIR|/tmp/p2p-net-<uid>`；已存在候选必须是属主为当前
  euid 的目录，缺失候选可接受。`default_socket_path()` 统一产出
  `.../p2p-net/control.sock`。`run`/`pair`/`status`/`peers`/`disconnect`/`doctor`
  均经由该函数定位（`client::send` 是本机命令的统一入口）。
- 测试：
  - `cargo fmt --all -- --check`：通过。
  - `cargo clippy --workspace --all-targets -- -D warnings`：通过（exit 0）。
  - `cargo test --workspace`：通过（含 `control::tests` 19 项、netns e2e、QUIC
    loopback、TUN userns 集成测试）。
  - 新增单测：XDG 不可用回退 `/run/user`、`/run/user` 缺失回退 TMPDIR、root
    `/run` 回退、属主不匹配拒绝、常规文件拒绝、缺失候选接受、socket 路径形状。
- 真实 sudo 验收（本机 `sudo -n` 可用，普通 uid=1000，`/dev/net/tun` 与
  `CAP_NET_ADMIN` 可用）：
  - `sudo -n env -u XDG_RUNTIME_DIR -u TMPDIR p2p-net run --config ...` 成功，
    控制 socket 为 `/run/p2p-net/control.sock`；目录 `0700 root:root`、socket
    `0600 root:root`。
  - 同一 sudo 环境下 `status`、`peers`、`status --json`、`pair --create`
    （返回 INVITE）、`disconnect --all`、`doctor`（控制 socket 检查通过）均成功。
  - 发送 SIGTERM 后 socket 被删除、TUN 接口消失、`rp_filter` 恢复为 1。
- 未验证/风险：
  - 验收在本容器内完成（root + 全部 capability、`/run/user/1000` 不存在），
    未在报告者 Fedora 主机的交互式 sudo 上复测；`/run/user/<uid>` 分支仅由
    单测覆盖。
  - `pair` 仅验证控制 socket 连通与 INVITE 生成，未做双节点真实配对（属其他
    验收票）。
  - `crates/net-cli/src/doctor.rs` 的 `default_socket_path()` 失败文案仍写作
    “XDG_RUNTIME_DIR 未设置”；该文件由其他票负责，本票未改。回退生效后该分支
    实际已难以触发。
  - `README.md`/`docs/SPEC.md` 仍只描述 `$XDG_RUNTIME_DIR` 路径，文档同步由其
    他票处理（本票不修改 `docs/STATUS.md`）。
