---
id: 047
title: v0.1.0-rc.10 构建与发布
status: open
blocked_by: [044, 045, 046, 048]
blocks: [015]
assignee: Claude Code
---

# v0.1.0-rc.10 构建与发布

## 交付

1. 在集成分支 `feat/v0.1-rc10` 上完成票 044–046、048 与评审修复，验证后推送；按 rc.8/rc.9 先例，**先发布 prerelease，用户真机确认后再合并 `main`**。
2. 打 tag `v0.1.0-rc.10` 并推送，触发 Release 工作流构建：
   - `p2p-net-v0.1.0-rc.10-linux-x86_64-musl`（静态，推荐）
   - `p2p-net-v0.1.0-rc.10-linux-x86_64-gnu`（需要目标机 glibc ≥ 构建机）
   - `SHA256SUMS`
3. 下载资产到 `binarys/net/rc.10/`，执行 `sha256sum -c SHA256SUMS`，运行 musl 产物 `--version`。
4. 更新 README 顶部状态与 `VERSION` 示例、`docs/STATUS.md` 的版本/Release/SHA256/未验证项。
5. 更新票 015：验收基线改为 rc.10（`blocked_by` 指向本票），增加“重连后再退出同样自动离线”和新的丢包计数含义；真实多机步骤保持不变。
6. 不把单机/netns 验证写成真实双机成功。

## 验收

- 集成分支与 tag 已推送；CI/Release 工作流成功。
- 三个资产可下载、校验匹配；musl 可启动。
- 用户确认 rc.10 的重复退出自动离线、名称寻址、显式候选选择与丢包展示后，再合并 `main` 并记录 merge SHA。
- 真实双机/三机、NAT、NoDirectPath、重连仍归票 015。

## 备注

- 发布流程、资产命名与校验方式沿用票 043（rc.9）。
