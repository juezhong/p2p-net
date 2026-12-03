---
id: 043
title: v0.1.0-rc.9 构建与发布
status: open
blocked_by: [040, 041, 042]
blocks: [015]
assignee: Claude Code
---

# v0.1.0-rc.9 构建与发布

## 交付

1. 将 `feat/v0.1-rc9`（票 040–042 与审查修复）验证后推送；按 rc.8 先例，**先发布 prerelease，用户真机确认后再合并 `main`**。
2. 打 tag `v0.1.0-rc.9` 并推送，触发 Release 工作流构建：
   - `p2p-net-v0.1.0-rc.9-linux-x86_64-musl`（静态，推荐）
   - `p2p-net-v0.1.0-rc.9-linux-x86_64-gnu`（需要目标机 glibc ≥ 构建机）
   - `SHA256SUMS`
3. 下载资产到 `binarys/net/rc.9/`，执行 `sha256sum -c SHA256SUMS`，运行 musl 产物 `--version`。
4. 更新 README 顶部状态与 `VERSION` 示例、`docs/STATUS.md` 的版本/Release/SHA256/未验证项；把票 015 的验收基线改为 rc.9（`blocked_by` 指向本票，标题可保留“真实多机手工验收”）。
5. 不把单机/netns 验证写成真实双机成功。

## 验收

- 集成分支与 tag 已推送；CI/Release 工作流成功。
- 三个资产可下载、校验匹配；musl 可启动。
- 用户确认 rc.9 双机行为（优雅退出自动离线、名称寻址、断开/邀请的显式候选选择）后再合并 `main` 并记录 merge SHA。
- 真实双机/三机、NAT、NoDirectPath、重连仍归票 015。

## Resolution

- 待发布填充。
