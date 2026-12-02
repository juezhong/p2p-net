---
id: 022
title: v0.1.0-rc.3 构建与发布
status: in-progress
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

- 日期：2026-12-02
- 分支：`feat/022-release`，基于集成分支 `feat/v0.1-rc3-intro` @ `baa980e`；提交前已 `git merge feat/v0.1-rc3-intro` 确认 up to date。
- 本票只改文档/票面，未改 `crates/` 业务代码。
- 本地验证（Linux 5.4 x86_64，先 `source env.sh`）：
  - `cargo fmt --all -- --check`：通过。
  - `cargo clippy --workspace --all-targets -- -D warnings`：通过，无警告。
  - `cargo test --workspace`：通过。唯一用例 **299** 个：net-core 单元 215、net-cli 单元 65、`config_check` 4、`config_commands` 8、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 3；0 failed / 0 ignored。
  - `cargo build --locked --release --workspace`：通过。
  - SKIP：`netns_e2e` 的超大包子断言仍按既有原因 SKIP（内核分片/拒绝，由 003 组件测试覆盖），不计为通过。
- 文档一致性检查：
  - 统一地址措辞为“`.1` 固定创建方；`.2`–`.254` 共 253 个可加入地址；地址簿含自身最多 254 个；目标 2–5 台，硬上限 8 个 peer”，覆盖 README、SPEC §1.3/§3.1/§8.1/§12.1/§16、STATUS 与票 017/020/022。
  - `rg -n "/etc/p2p-net|可用地址为 .*\.1.*\.254.*253|开发中|票 021 已实现于" docs README.md issues` 逐条核对：剩余命中均为对 `/etc` 默认路径的明确否定、历史票面或运行时目录回退说明，无矛盾表述。
  - README 顶部标为“v0.1.0-rc.3 发布准备；rc.2 双机通过；rc.3 三机介绍/真实 NAT 未验证”，未写成已发布；核对配置先行、`sudo` 只启动引擎、无 `/etc` 默认、介绍人信任边界、无数据中继、3 节点流程与 musl 推荐。
  - SPEC 确认 §6.3 已列 `PacketLink::control()`，§8.2 `sudo` 使用调用者 home，§11.3 待办在引擎可达且首次动作成功后才删除。
  - `docs/ARTIFACTS.md` 无需改动：现有 `<binary>-<tag>-<platform>` 规则在 tag `v0.1.0-rc.3` 下生成 `p2p-net-v0.1.0-rc.3-linux-x86_64-{musl,gnu}` + `SHA256SUMS`。
  - `git diff --check`：通过。
- 票状态：017–021 标 closed（合并 SHA 见 STATUS 票表与各自 Resolution）；本票保持 in-progress。
- **尚未执行**：打 tag `v0.1.0-rc.3`、push、创建 GitHub Release、下载资产并校验 SHA256/`--version`/`--help`。上述发布动作失败或未完成前，不得把 rc.3 写成已发布。
