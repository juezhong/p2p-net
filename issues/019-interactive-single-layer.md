---
id: 019
title: 交互流程单层化与命令式菜单
status: open
blocked_by: [017, 018, 020]
blocks: [022]
assignee: Claude Code
---

# 交互流程单层化与命令式菜单

## 交付

1. **首次运行单层化**
   - 删除“角色选择只生成配置 → 启动引擎 → 菜单里再选创建/加入”的双层流程。
   - 角色选择只发生在普通用户的 `p2p-net config init`（018）：
     - 创建邀请：写入本机 `.1` 配置 + 一次性“创建待办”。
     - 加入邀请：粘贴 INVITE，读取分配地址/地址簿生成配置，并把 INVITE 写入一次性 0600 待办。
   - `sudo p2p-net` 启动时消费待办，不再询问角色：
     - 创建待办：启动引擎 → 自动生成 INVITE → 提示粘贴 REPLY → 提交 → 显示比较码并确认 → 进入菜单。
     - 加入待办：启动引擎 → 自动用待办中的 INVITE `JoinInvite` → 显示 REPLY 与比较码 → 确认 → 进入菜单 → 删除待办。
   - 没有待办或已有配置：直接进入命令菜单；不在菜单前再次询问角色。
   - `sudo p2p-net` 无调用者配置：打印“先运行普通用户 `p2p-net config init`”后退出，不生成配置、不进入角色选择。
   - 首次动作失败时保留可用会话（引擎已启动则继续菜单），错误提示后可重试；不静默退出。
2. **命令式菜单**
   - 命令：`status`、`peers`、`invite`、`join`、`disconnect`、`doctor`、`config`、`help`、`quit`。
   - 启动时打印一次完整命令菜单；之后提示符为 `p2p-net> `，不再重复打印整屏；`help` 重新打印。
   - 不再显示数字选择；数字不作为主界面（解析层可保留兼容别名或直接拒绝，以 SPEC 为准）。
   - `invite` 默认自动分配下一个地址；`invite <IP>` 用于对已知 peer 重新配对。
   - `config` 显示路径/来源/内容入口（调用 018）。
3. **退出与信号**
   - 保持现有语义：只停止本进程启动的引擎；附着的引擎不动；`quit`/SIGINT/SIGTERM 清理 TUN/路由/socket。
4. **测试**
   - 命令解析（全部命令、未知命令、help）。
   - 待办决策函数：创建待办直接产生 invite 动作，加入待办直接产生 join 动作，不存在第二次角色选择。
   - 无配置的 root 启动只输出引导，不创建配置。
   - 待办只消费一次；加入成功后删除，失败后保留或按 018 规则处理。
   - 菜单只打印一次（启动）与 `help` 时打印。

## 验收

- 普通用户 `p2p-net config init` 选择创建后，`sudo p2p-net` 首次启动直接看到 INVITE，而不是先问角色或回到 `p2p-net>`。
- 普通用户 `p2p-net config init` 选择加入并粘贴 INVITE 后，`sudo p2p-net` 首次启动直接看到 REPLY 与比较码。
- `sudo p2p-net` 在没有配置时只提示先运行 `p2p-net config init`。
- 之后界面只显示 `p2p-net> `，输入 `status`/`invite` 等命令工作；`help` 能看到完整菜单。

## Resolution

（实现后填写：分支、提交 SHA、手工 smoke 与测试结果。）
