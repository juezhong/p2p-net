---
id: 029
title: v0.1.0-rc.5 构建与发布
status: open
blocked_by: []
blocks: [015]
---

# v0.1.0-rc.5 构建与发布

## 交付

1. 将 `feat/rc5-config-address`（票 025–028 与审查修复）合入 `main`。
2. 打 tag `v0.1.0-rc.5` 并推送，触发 Release 工作流构建：
   - `p2p-net-v0.1.0-rc.5-linux-x86_64-musl`（静态，推荐）
   - `p2p-net-v0.1.0-rc.5-linux-x86_64-gnu`（需要目标机 glibc ≥ 构建机）
   - `SHA256SUMS`
3. 下载资产到 `binarys/net/`，执行 `sha256sum -c SHA256SUMS`，运行 musl 产物 `--version`。
4. 更新 README/STATUS 的版本、Release 链接与 SHA256；票 015 改用 rc.5 产物。
5. 不把单机/netns 验证写成真实双机成功。

## 验收

- `main` 与 tag 已推送；CI/Release 工作流成功。
- 三个资产可下载、校验匹配；musl 可启动。
- 真实双机/三机、NAT、NoDirectPath、重连仍归票 015。
