---
id: 029
title: v0.1.0-rc.5 构建与发布
status: closed
blocked_by: []
blocks: [015]
assignee: Claude Code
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

## Resolution

- `main` @ `5d2756f`；tag `v0.1.0-rc.5` 已推送；Release 工作流 run `46836404850` 成功（build gnu/musl + publish）。
- GitHub Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.5>。
- 资产已下载到 `binarys/net/rc.5/` 并 `sha256sum -c SHA256SUMS` 全部 OK；musl `--version` 输出 `p2p-net 0.1.0`、`--help` 正常。
- SHA256：musl `e645b22ca58323e07d72d8ed270fdd5e0ca71e1f5eff11172b933f3d3273c01a`，gnu `fbf40fbb55afc2d509f1127b643325908b59a47e30e27a375c5a5a8af65695a5`。
- 真实双机/三机、NAT、NoDirectPath、重连仍未验证，归票 015。
