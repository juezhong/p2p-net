---
id: 051
title: v0.1.0 正式发布（仅 Linux x86_64）
status: closed
blocked_by: [049, 050]
blocks: []
assignee: Claude Code
---

# v0.1.0 正式发布（仅 Linux x86_64）

## 背景

rc.11 完成票 049/050（30 秒崩溃检测、60 秒重连终止窗口）并通过 586 用例与 netns 验收后，用户决定不再等待崩溃/终止窗口的真机测试，授权发布 `v0.1.0-rc.11`（prerelease）与 `v0.1.0`（正式）。正式版只在 Linux x86_64 交付；Android/Windows/macOS 尚未发布。

## 交付

1. 合并 `feat/v0.1-rc11` 到 `main`。
2. 打并推送 `v0.1.0-rc.11`（prerelease）与 `v0.1.0`（正式，非 prerelease）两个 tag，触发 Release 工作流：
   - `p2p-net-<tag>-linux-x86_64-musl`（静态，推荐）
   - `p2p-net-<tag>-linux-x86_64-gnu`（需要目标机 glibc ≥ 构建机）
   - `SHA256SUMS`
3. 下载两个 tag 的资产到 `binarys/net/rc.11/` 与 `binarys/net/v0.1.0/`，执行 `sha256sum -c SHA256SUMS` 与 musl `--version`。
4. 在正式 Release 页面显著标注：仅 Linux x86_64；真实 NAT、三机介绍、崩溃/重连真机时延仍由票 015 跟踪，正式发布不等于全部验收通过。
5. 更新 README、`docs/STATUS.md`、票 015 的发布事实与限制；不把自动化/netns 结果写成真机验收。

## 验收

- 两个 tag 已推送；两个 Release 工作流成功。
- `v0.1.0` 在 GitHub 上不是 prerelease，页面含“仅 Linux x86_64”说明。
- 资产可下载且校验匹配；musl 可启动。
- 票 015 保持 open，继续跟踪未验证的真实网络场景。

## 备注

- 发布流程与资产命名沿用票 047（rc.10）。同一 commit 同时提供 rc.11 与正式 v0.1.0，便于需要 prerelease 语义的旧脚本继续工作。

## Resolution

- `feat/v0.1-rc11` 合并 `main` 为 `0b122b6`；发布文档提交 `2f4361e`；tag `v0.1.0-rc.11` 与 `v0.1.0` 均指向 `2f4361e` 并已推送。
- Release run：`v0.1.0` = `47068715110`，`v0.1.0-rc.11` = `47068716454`，均成功；`v0.1.0` 的 `isPrerelease=false`，rc.11 为 prerelease。
- 资产：`binarys/net/v0.1.0/` 与 `binarys/net/rc.11/`；两个 tag 同一 commit，SHA256 相同——musl `8fab9b2febfa94e6a71543da5dbaa2943f4c48a1a4e7d71d8aa905c2a607d369`，gnu `d7c8daaf18b8d397a94529ea408f94888f5c3f2f531f53e70915d0f4b32c138a`；musl 为 static-pie，`--version` 为 `p2p-net 0.1.0`。
- 正式 Release 页面已标注“仅 Linux x86_64”，并说明 Android/Windows/macOS 未发布、票 015 仍跟踪真实 NAT/三机/崩溃时延。
- 用户决定不做崩溃/终止窗口的真机测试即发布；该决定已写入票 015，正式发布不表示全部验收通过。
