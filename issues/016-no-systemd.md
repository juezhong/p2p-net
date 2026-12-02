---
id: 016
title: 完全不提供 systemd 交付与文档
status: open
blocked_by: []
blocks: [014]
assignee: Claude Code
---

# 完全不提供 systemd 交付与文档

依据：用户 2026-12-02 决定——**完全不使用 systemd**。软件不运行时不得创建
TUN；退出时自动清理。不做常驻服务，不提供 unit，文档也不给出 systemd 用法。

现有交付中的 systemd 来自票 008（`packaging/p2p-net.service`），已与用户决定冲突。

## 交付

1. 删除 `packaging/p2p-net.service`；若 `packaging/` 因此为空则一并删除。
2. README：删除 systemd 安装、`systemctl`、`journalctl`、`sudo -u p2pnet` 相关内容；
   改为默认按需启动：交互式 `sudo p2p-net` 或前台 `sudo p2p-net run --config ...`；
   明确 TUN 只在运行时存在，`q`/SIGINT/SIGTERM 后自动删除。
3. `docs/SPEC.md`：
   - §7.2 删除 systemd 推荐；权限仍为 root 或 `CAP_NET_ADMIN`，不提供 unit、不 setuid。
   - §7.5 改为运行生命周期：v0.1 不提供服务管理器 unit；前台/交互按需运行；
     不设 `TUNSETPERSIST`，关闭 fd 即由内核删除接口。
   - §13 M4 删除“systemd 示例”。
   - §17 交付物删除 systemd。
   - §16 风险表中的“systemd/capability”改为“capability”。
4. `docs/STATUS.md`：删除 systemd 相关的“已验证/未验证/手工步骤/里程碑”描述，
   并记录“票 008 的 unit 已按用户决定移除（票 016）”。
5. `docs/ARTIFACTS.md`：删除“systemd 示例”。
6. `crates/net-cli/src/doctor.rs`：`CAP_NET_ADMIN` 提示改为“以 root（sudo）运行，
   或授予 CAP_NET_ADMIN”，不再提 systemd。
7. `issues/008-cli-complete-packaging.md`：追加 `## Post-close note`，说明 unit 已由
   票 016 移除；不重开票、不改历史 Resolution。
8. `issues/013-zero-handwritten-config.md` 的文档项已改为“完全不提供 systemd”。

## 验收

- 用户可见文档与代码中不再出现 systemd：
  `rg -i systemd README.md docs/ crates/` 无结果（`issues/` 历史票除外）。
- 不提供任何 unit/服务安装步骤；默认流程是按需启动、退出清理。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo test --workspace` 通过。
