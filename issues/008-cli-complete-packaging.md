---
id: 008
title: CLI 完整、日志与打包
status: closed
blocked_by: [006, 007]
blocks: [009]
assignee: Claude Code
---

# CLI 完整、日志与打包（M4）

依据：[docs/SPEC.md](../docs/SPEC.md) §7.5、§10.2、§10.3、§11。

## 交付

1. CLI 子命令补全：
   - `peers`：当前进程内的会话 + 配置中的静态 peer 列表；明确标注“未连接/未信任”，不得暗示已配对。
   - `disconnect <PEER_IP>` / `disconnect --all`：经控制 socket 执行；`--all` 保留 TUN 与 `run` 进程。
   - `doctor`：`/dev/net/tun`、`CAP_NET_ADMIN`（CapEff）、同名接口、配置校验、控制 socket 状态；连接后的 DATAGRAM 检查在守护进程有已连接 peer 时通过 status 查询，否则标注“需已连接 peer”。退出码：全部通过 0，发现问题按 §10.1 取最高类别。
   - `status --json`：稳定字段（`StatusSnapshot`），字段名与类型写入测试；供脚本/未来 GUI 使用。
   - `config check` 保持 001 行为。
2. 日志（SPEC §10.2）：
   - `tracing` 结构化字段：`peer`、`session_generation`、`event`、`category`、`duration_ms`。
   - 默认脱敏：不打印公网 IP/端口、不打印配对文本；`--verbose` 才显示地址，仍不打印密钥；不记录 IP 包内容。
   - 审计事件：配对开始/成功/失败、连接建立/断开、路由变更、致命错误。
3. 交付物：
   - `packaging/p2p-net.service`：systemd system unit，`User=p2pnet`、`AmbientCapabilities=CAP_NET_ADMIN`、`CapabilityBoundingSet=CAP_NET_ADMIN`、`DeviceAllow=/dev/net/tun rw`、`Restart=on-failure`，日志走 journald。
   - README 增加安装/运行/配对/常见问题；SPEC §7.2 的部署说明与 unit 一致。
4. 测试：
   - `peers`/`disconnect`/`doctor` 的参数解析与 JSON 输出快照（用构造的 `StatusSnapshot`）。
   - 日志脱敏单元：默认输出不含 IPv4 字面量/端口，`--verbose` 才含。
   - `doctor` 的各检查项可注入路径/环境（避免依赖真实 root）。

## 验收

- `cargo test --workspace`、clippy、fmt 通过。
- `status --json` 字段稳定且有测试锁定；默认日志不含公网地址与配对文本。
- 不修改 `run/pair` 的既有语义（006）与故障语义（007）。

## 备注

- 发布产物（二进制打包）不在 v0.1 自动化范围；`cargo build --release` 可复现即可。

## Resolution

- 分支：`worktree-agent-a53053b3059364d75`（tip `fd73b1c`），经 `--no-ff` 合并入 `feat/v0.1-implementation`。
- 合并提交（merge SHA）：`a632a0304ad0c092c9c306647ace24871acd41f3`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo test --workspace` 共 **134** 个测试全部通过（net-cli 31 = 25 单元 + 6 集成；net-core 103 = 100 单元 + 3 集成），含新增的脱敏、JSON 稳定性、`doctor` 与 CLI 参数解析测试，以及 007 及更早的集成测试（cleanup/config_check/run_dry_run/netns_e2e/quic_loopback/tun_kernel）。
- 偏差：
  - 控制 socket 缺失视为硬失败（exit 3），依据 SPEC §11。
  - SIGINT/SIGTERM 处理器在创建 TUN 之前安装，修复启动阶段的信号竞态。
  - 脱敏隐藏日志中所有 IPv4 字面量（含虚拟 IP）；人类可读的 CLI 输出仍显示虚拟 IP。
  - 无伪造守护进程的集成测试；JSON 字段稳定性由构造快照的 `serde_json::Value` 测试锁定。

## Post-close note

按用户 2026-12-02 的决定（完全不使用 systemd），票 016 已删除本票交付的
`packaging/p2p-net.service` 及 `packaging/` 目录，并移除文档/代码中的 systemd
内容。v0.1 改为按需运行：交互式 `sudo p2p-net` 或前台 `sudo p2p-net run`，
TUN/路由/控制 socket 只在运行期间存在，退出时清理。本票不重开、不修改上方
历史 Resolution。
