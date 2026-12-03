---
id: 052
title: net-core 平台面拆分：Windows 可编译、Linux 行为不变
status: open
blocked_by: []
blocks: [053, 057]
assignee: Claude Code
---

# net-core 平台面拆分：Windows 可编译、Linux 行为不变

## 目标

把 `net-core` 中只在 Unix 成立的实现从公共路径里拆出来，使 Windows 目标可以编译，同时 Linux CLI 的行为、输出、退出码、配置格式、control socket 与 TUN/路由清理逐项不变。这是 v0.2 的预因子（wide refactor），不交付任何 Windows 用户可见功能。

## 交付

- `tun` 拆为平台无关入口 + Linux 实现 + Windows 占位实现；Windows 实现由后续票 054 填充。
- `sys` 的 `geteuid`/`SUDO_UID`/`/proc`/`getpwuid_r`/`st_mode`/`chown`/`/dev/urandom` 等按平台 shim 拆分；Windows 侧提供等价接口（hostname、随机数、路径/属主校验）。
- `control`（Unix socket）改为 `feature = "control-socket"` + `cfg(unix)` 双重门控，只由 `net-cli` 启用；Windows 目标不编译该模块。
- `tun`、`libc` 等 Unix-only 依赖改为目标条件依赖；`p2p-sdk`/`quinn` 仅在运行时路径使用，纯配置面可不引入。
- Linux workspace 的 fmt/clippy/test 不要求 Windows SDK/MSVC；Windows-only 目标由 Windows CI 构建。
- 不改变 `config.toml`/`reservations.toml` schema、0600/0700 语义、CLI 命令与事件语义。

## 验收

- [ ] Linux `net-cli` 的全部现有测试通过，行为无回归。
- [ ] `net-core` 在 `x86_64-pc-windows-msvc` 下通过 `cargo check`（允许 Windows 侧 TUN 为占位实现）。
- [ ] Windows 编译路径不再无条件引用 `std::os::unix`/`libc`/`/proc`。
- [ ] `control-socket` 未启用时，核心 crate 不包含 Unix socket 代码；`net-cli` 启用后行为不变。
- [ ] 没有为 Windows 新建空 crate 或虚假进度。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# Windows CI（windows-latest）
cargo check -p net-core --target x86_64-pc-windows-msvc
cargo check -p net-cli --target x86_64-pc-windows-msvc || true
```

`net-cli` 的 Windows 编译不是本票目标；若 `p2p-sdk`/运行时依赖暂不支持，记录具体失败点并交由 053/056 处理，不伪造通过。

## 真机/CI 边界

- 全部可在 Linux/Windows CI 完成；**不需要**真实 Windows 主机、UAC、Wintun 驱动或数据面。
- Windows 编译通过不等于 Windows 可用；本票不产生任何 Windows 真机证据。

## 备注

- 这是 expand 阶段：先把平台差异变成可编译的 shim，不删除 Linux 路径，也不改 CLI 行为。
