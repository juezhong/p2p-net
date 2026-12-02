---
id: 028
title: 本地验证配置与启动修复（不发布）
status: closed
blocked_by: [025, 026, 027]
blocks: [015]
assignee: Claude Code
---

# 本地验证配置与启动修复（不发布）

## 背景

用户要求：下一轮修复先在本地构建验证，不再重复“打 tag → GitHub Release → 下载资产”的流程；等本地流程和真实多机验收都通过后，再决定是否发布。用户已选择移除所有 pending，加入方在启动后重新粘贴 INVITE。

## 交付

1. **本地构建**
   - `cargo build --locked --release`，使用 `target/release/p2p-net` 验证 025–027，不下载 Release 资产。
2. **单机流程验证**
   - `config init --config DIR`：目录与文件两种写法都能工作；不再把目录报成“配置已存在”。
   - `config init` 后目录中**只有 `config.toml`**，没有 `pending-create`/`pending-join.txt`。
   - 加入方 `config init` 只输入创建方分配的地址，不粘贴 INVITE；`config init --address` 与 `config set-address` 可用。
   - 默认 `sudo p2p-net`：只启动引擎并进入菜单，不自动生成 INVITE、不分配地址。
   - 菜单 `invite`：分配 `.2` 并生成 INVITE；取消/失败后地址作废，再次 `invite` 仍分配 `.2`；配对成功后才写 peer 表并广播。
   - 菜单 `join`：只粘贴一次 INVITE；用两个独立 XDG 配置目录模拟创建方/加入方，完成 `.1`/`.2` 配对；成功后双方地址簿立即一致；地址不匹配时报 `config set-address` 提示。
   - 重启重组：全部进程退出后，只启动 2、3（1 不启动），用 `invite <已有IP>` + `join` 重新配对，地址不变；再启动 1，与任一成员重新配对后由介绍补齐 full mesh。
   - 用三个独立配置目录模拟 A `.1`、B `.2`、C `.3`，确认 B/C 互相记录、roster 合并与介绍流程；再验证由已同步的 B 邀请 C（或第四个节点）仍分到连续正确地址（只证明流程，不声称真实三机）。
   - 迁移：只把 `config.toml` 移到新目录，`--config DIR` 能继续使用。
   - `config path`/`config show`/启动头不再出现“待办”。
3. **文档与票据**
   - 把验证命令、日期、结果写入 `docs/STATUS.md`；明确标注“单机/loopback 模拟，不是真实双机”。
   - 更新票 015：阻塞依赖改为 028，验证命令改为本地 `target/release/p2p-net`（或修复后的 rc 产物），删除待办步骤，改为“启动后菜单 invite/join、加入方粘贴一次 INVITE”。
   - 不创建 tag、不发布 GitHub Release、不修改 Release 资产。
4. **自动化**
   - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 验收

- 本地构建与自动化测试通过。
- 配置目录、默认启动、地址回收三类问题在本地流程中不再复现。
- 仓库没有新 tag、没有新 Release 资产；真实多机证据仍等待票 015。

## 审查修复备注（rc.5）

- 附着的引擎在配对提示处 Ctrl+C 不会立即取消配对，临时预留最多保留到 120 s 超时；本地验证只覆盖正常取消/退出路径，不声称附着路径立即释放。
- 新 CLI 的裸 `invite` 使用 `CreateNewInvite`，不兼容已在运行的旧引擎；升级后必须先停止旧引擎再启动新引擎，不验证也不承诺跨版本互通。

## Resolution

- 分支：`feat/028-local-verify`；提交 `0b59069`；合入 `28dfcf8`；审查修复 `0c2bae9`/`c3d8f14`。
- 验证：`cargo build --locked --release` 通过；`target/release/p2p-net --version` 为 `p2p-net 0.1.0`；`cargo fmt/clippy/test` 全绿，最终 333 唯一用例。单机实测覆盖目录配置、`--address`/`set-address`、无 pending、三配置目录、迁移、非 root 与真实 sudo 启动头、userns 菜单、sudo 单机 invite/取消/quit 清理。
- 文档：`docs/STATUS.md` 记录 rc.5 本地验证与限制；票 015 更新为 rc.5 流程（`blocked_by: [028]`）；未创建 tag、未发布 Release、未下载资产。
- 未验证：真实双机/三机、LAN/NAT/CGNAT、`NoDirectPath`、重连、跨平台；全部归票 015，真实多机证据不得由本票替代。
