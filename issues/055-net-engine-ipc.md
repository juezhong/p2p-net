---
id: 055
title: net-engine 进程与命名管道（mock TUN）
status: in-progress
blocked_by: [053]
blocks: [056]
assignee: Claude Code
---

# net-engine 进程与命名管道（mock TUN）

## 目标

交付 `net-engine.exe`：解析启动参数、取得单实例互斥量、建立本机命名管道、完成 `Hello`/`HelloAck`、按帧服务控制请求与事件、在 `stop`/管道断开/GUI 退出时清理退出。本票用 mock TUN 在 CI 证明协议与生命周期，不接真实 Wintun。

## 交付

- `net-engine.exe`（Windows x64，target-gated；Linux 默认门禁不构建）：`--pipe`、`--nonce`、`--gui-pid`、`--protocol-version`、`--config`、`--data-dir`、`--log-dir`；`--version` 不要求提权并输出 `net-engine <version> (protocol <n>)`。
- 启动顺序：参数/路径校验 → 令牌已提升检查（否则退出 10）→ `Global\p2p-net-<tun_name>` 互斥量（失败退出 12）→ 建管道（DACL 限 GUI SID + SYSTEM，强制标签 Medium，`PIPE_REJECT_REMOTE_CLIENTS`）→ 30 s 内接受单连接 → `Hello` 校验 nonce/PID/SID/会话 → `HelloAck`（含 `instance_id`）→ UAC 后 preflight → 失败发 `fatal` 并退出 11，成功 `Engine::start` 并运行。
- 帧：`hello`/`hello_ack`、`ControlRequest` 单行 JSON、`response`、`event`（`seq` 十进制字符串）、`fatal`、`stop`；64 KiB 行上限；同一时刻一条在途请求；响应不携带 events。
- 生命周期：引擎持 GUI 进程句柄并监听唯一连接；`stop`、管道断开、GUI 退出 → `Engine::shutdown` 清理退出；未连接 30 s 退出 15；不自动重拉、不常驻。
- 日志：`<install>\logs\engine-*.log`，单文件 5 MiB、保留 5 个，沿用 `Redaction`；以 GUI 调用者身份写盘或显式 DACL 授予 GUI 读。
- 测试：`tokio::io::duplex` 覆盖帧/握手/超长行/断开；Windows CI 覆盖命名管道创建/连接/ACL/断连、互斥量、参数解析、引擎 + mock TUN 的进程级集成；一个测试客户端驱动 `stop`。

## 验收

- [ ] Windows CI：管道握手、帧格式、64 KiB 上限、单连接、断开清理、互斥量冲突退出 12、未提升退出 10 均有测试。
- [ ] 测试客户端能用 mock TUN 启动引擎、订阅事件、发业务命令、`stop` 并看到进程退出。
- [ ] `--version` 不需要提权；`--stop`/管道断开/ GUI 退出三条清理路径一致。
- [ ] Linux 现有测试不回归；Windows-only 目标不进入 Linux 默认门禁。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# Windows CI（windows-latest，无需提权）
cargo test -p net-engine --target x86_64-pc-windows-msvc
cargo test -p net-core --target x86_64-pc-windows-msvc
```

## 真机/CI 边界

- CI 只证明管道安全属性、协议、互斥量和 mock 生命周期；**不触发 UAC、不装 Wintun**。
- 真实 UAC 拉起、管道 DACL/Medium 标签、over-the-shoulder、GUI 进程句柄清理归 056/063。

## 备注

- 管道协议版本独立于 peer wire；不把 Unix control socket 带到 Windows。
- 本票不实现 GUI；测试客户端可以是非发布形态的 Rust 集成测试。
