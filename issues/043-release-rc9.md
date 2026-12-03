---
id: 043
title: v0.1.0-rc.9 构建与发布
status: closed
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

- 集成分支 `feat/v0.1-rc9` @ `f4712e7` 已推送；tag `v0.1.0-rc.9` 指向该提交；Release 工作流 run `47032241887` 成功（gnu/musl build + publish）。
- Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.9>。
- 资产已下载到 `binarys/net/rc.9/`，`sha256sum -c SHA256SUMS` 全部 OK；musl（static-pie）`--version` 为 `p2p-net 0.1.0`、`--help` 正常。gnu 在 Ubuntu latest 构建，要求 GLIBC 2.38+；本机 glibc 2.31 无法运行（预期），跨机优先 musl。
- SHA256：musl `2263fa1563ef5c4d27fbc06c7b9a7db2de5fe4a1fdae8464bd9f8045680f0be4`，gnu `a328f0fc11febbd3080a90edef8860a48a99553304d0714ec6f1b78c16a95eb7`。
- 自动化：最终唯一用例 540，0 failed / 0 ignored；真实双机/三机验收仍归票 015。按 rc.8 先例，用户真机确认 rc.9 后再合并 `main` 并记录 merge SHA。
