---
id: 022
title: v0.1.0-rc.3 构建与发布
status: open
blocked_by: [017, 018, 019, 020, 021]
blocks: [015]
assignee: Claude Code
---

# v0.1.0-rc.3 构建与发布

## 交付

1. 合并 017–021 到 `main` 前跑：
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --locked --release --workspace`
2. 文档一致性：
   - `docs/SPEC.md`、`README.md`、`docs/STATUS.md`、`docs/ARTIFACTS.md` 同步新交互、XDG 配置、顺序地址、介绍与信任模型。
   - README 写清“普通用户先 config init，再 sudo 启动引擎”、`config path/show`、3 节点介绍流程；明确介绍人信任边界、“无数据中继”、`.1` 固定创建方、`.2`–`.254` 共 253 个可加入地址（地址簿含自身最多 254 个）与目标 2–5 台。
   - STATUS 记录 rc.2 真实双机结果、rc.3 自动化证据、仍未验证项。
3. 打 tag `v0.1.0-rc.3`，由 Release 工作流构建：
   - `p2p-net-v0.1.0-rc.3-linux-x86_64-musl`（推荐）
   - `p2p-net-v0.1.0-rc.3-linux-x86_64-gnu`
   - `SHA256SUMS`
4. 下载资产、校验 SHA256、运行 `--version`/`--help`；Release 说明写明新增能力、信任介绍人风险、musl 推荐与未验证的真实网络项。
5. 更新票 015 的验收清单（3 节点介绍、顺序地址、免 root 配置、路径可见）。

## 验收

- CI 与 Release 全绿；资产可下载、校验匹配、musl 可启动。
- 不把 loopback/netns/模拟介绍写成真实三机成功；真实三机由票 015 执行。

## Resolution

（实现后填写：合并提交、tag、CI/Release run、资产校验。）
