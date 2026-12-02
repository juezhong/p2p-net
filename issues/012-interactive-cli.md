---
id: 012
title: 无子命令交互式 CLI
status: closed
blocked_by: [010]
blocks: [013, 014]
assignee: Claude Code
---

# 无子命令交互式 CLI

依据：[docs/SPEC.md](../docs/SPEC.md) §11；用户要求从命令式过渡到交互式，
降低手工测试与日常使用的心力。

## 交付

1. `p2p-net` 无子命令时进入交互模式（保留现有子命令供脚本使用）：
   - 若控制 socket 已可达：附着到已运行的引擎，不重复启动。
   - 若不可达且 `euid == 0`：拉起 `p2p-net run --config <path>` 子进程，
     stdout/stderr 写入运行时目录下的日志；等待 socket 就绪；子进程提前退出时
     打印日志尾部并返回失败。
   - 若不可达且非 root：提示用 `sudo` 运行，退出 3。
2. 交互菜单（中文）：
   - 状态 / peers
   - 创建邀请：打印 INVITE，提示粘贴对方 REPLY，打印 6 位比较码，询问是否一致
   - 加入邀请：提示粘贴 INVITE，打印 REPLY 与 6 位比较码，询问是否一致
   - 断开 peer / 全部断开
   - doctor
   - 帮助 / 退出
3. 配对仍走现有控制 socket 与 `Command::Pair`；不复制 SDK 调用，不绕过比较码。
4. 退出时若引擎由本进程拉起，询问是否停止并发送 `SIGTERM`；附着模式不停止
   用户已有的引擎。`Ctrl+C` 至少不能留下被误认为正常退出的半状态。
5. 测试：
   - 菜单输入解析、配置路径选择、非 root 提示等纯逻辑单测；
   - 现有控制 socket/配对测试保持通过；
   - 手工冒烟：`sudo p2p-net` 能初始化、启动、显示状态并退出。

## 验收

- 用户无需记住子命令即可完成「启动 → 配对 → 看状态 → 退出」。
- 命令式入口仍然可用，JSON 协议不变。
- fmt/clippy/test 通过。

## Resolution

- 分支：`ticket/012-interactive-cli`（基于 `feat/v0.1-ux-interactive` @ 51cf993）
- 实现提交：`122be3a87a85cd5c1856d13d4316cfe233dc0bd4` feat(cli): 无子命令交互式 CLI（ticket 012）
- 变更文件：
  - `crates/net-cli/src/main.rs`：声明 `mod interactive;`，`command` 改为 `Option<Commands>`；无子命令走 `interactive::run()`，现有子命令保持不变；新增 `no_subcommand_enters_interactive_mode` 并更新既有解析测试。
  - `crates/net-cli/src/interactive.rs`：接通未接线草稿并修正：附着/启动决策、非 root 退出码 3、中文数字+别名菜单（含“全部断开”）、配对复用控制 socket 与 `Command::Pair`、仅对本次拉起的引擎询问停止、SIGINT/SIGTERM 停止本次拉起的引擎、日志尾部 UTF-8 安全截断；新增菜单解析、启动决策、配置路径选择、非 root 退出码、日志截断等纯逻辑单测。
  - `docs/SPEC.md` §11：先于代码记录无子命令交互入口、附着/启动/非 root 退出码 3、中文菜单、配置路径优先级与退出/Ctrl+C 行为。
- 测试命令与结果：
  - `cargo fmt --all -- --check`：通过
  - `cargo clippy --workspace --all-targets -- -D warnings`：通过（0 warning）
  - `cargo test --workspace`：通过。net-cli 单测 38 passed；config_check 4 passed、cleanup 1 passed、run_dry_run 1 passed；net-core 单测 128 passed；netns_e2e / quic_loopback / tun_kernel 各 1 passed；doc-tests 0。
- 手工冒烟（debug 二进制，配置置于工作区 `.tmp`，未写 `/etc`）：
  - 非 root：直接运行 `p2p-net` → 输出 `sudo p2p-net` 提示，`exit=3`。
  - root 启动：`printf '1\n2\nq\ny\n' | sudo -n env P2P_NET_CONFIG=<临时 config> <debug>/p2p-net` → 自动拉起 `run --config`，显示状态与 peers，退出码 0；随后 `ip link show p2pnet0` 显示不存在，`/run/p2p-net/control.sock` 已删除，仅剩 `interactive.log`。
  - Ctrl+C：向交互进程直接发送 `SIGINT`（`sudo -n kill -INT <pid>`）→ 交互进程 `exit=130`；TUN 立即消失，引擎日志出现 `engine_stopped`，控制 socket 在约 2 秒内清理完毕。
  - 附着模式：先手动启动 `run --config`，再交互运行 → 只打印“已连接引擎”、不重复启动；退出时未询问停止，引擎与 `p2pnet0` 保持运行；随后手动 SIGTERM，引擎与 socket/TUN 正常清理。
  - 冒烟残留清理：删除工作区临时配置目录与 `/run/p2p-net`；确认无 `p2pnet0` 与残留控制 socket。
- 未验证/风险：
  - 未做两台真实节点的交互式“创建邀请/加入邀请”端到端冒烟；该路径复用既有控制 socket 与 `Command::Pair`，协议层由 net-core 测试覆盖，双机验收仍归 015。
  - root 默认配置路径 `/etc/p2p-net/config.toml` 仅单测覆盖，冒烟刻意使用 `P2P_NET_CONFIG` 避免写入系统目录。
  - Ctrl+C 采用“先 SIGTERM 本次拉起的引擎、再立即退出”，引擎清理是异步的，控制 socket 可能短暂残留（已实测 <2s）；不会留下引擎进程或 TUN。
  - 配置缺失时的自动生成逻辑来自 foundation 草稿，属于 ticket 013 范围；本票保持其可用并接入 012 流程，013 仍可继续细化。
  - 未修改 `crates/net-core/src/control.rs`、`crates/net-core/src/config.rs`、`README.md`、`docs/STATUS.md`。
