---
id: 012
title: 无子命令交互式 CLI
status: open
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
