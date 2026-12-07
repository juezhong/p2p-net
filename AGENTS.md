# p2p-net：新会话 Agent 开发入口

**必读顺序：** `AGENTS.md` → `docs/WORKFLOW.md` → `docs/STATUS.md` → `docs/SPEC.md` → `docs/ARCHITECTURE.md`，随后查看 main、分支、未合并 PR 和 CI。

`docs/SPEC.md` 是唯一实现规格。`docs/ARCHITECTURE.md` 只保留高层结构与不变量；两者冲突时以 SPEC 为准。规格里标为【未验证】的能力，在实测并写入 STATUS 前不得声称完成。

## 不可违反

- 所有新业务代码使用 **Rust**，Tokio；桌面界面最终交付 CLI/TUI/GUI 三端，业务逻辑共享一个 `net-core`；v0.1 交付 Linux CLI；v0.2 交付 Windows 10/11 x64 GUI（SPEC §18，**已发布 `v0.2.0`**）；桌面 TUI 后置。
- Windows v0.2：普通权限 Tauri GUI + 按需 UAC 的 `net-engine.exe` 提权 sidecar + Wintun；不安装常驻服务、不做托盘/后台/开机自启；不接管默认路由/DNS。`v0.2.0` 已按 SPEC §18.11 在 Windows 10/11 真机验收；后续改动仍不得用 CI/netns/loopback/虚拟机冒充真机。
- STUN/ICE/IPv6/IPv4/NAT/端口映射/Quinn/身份加密/诊断由 `juezhong/p2p-sdk` 统一实现，本仓库不得自行复制。
- **禁止**业务数据中继；不允许自动退回 TURN、HTTP 代理或服务器转发；连接无直连可用路径时明确报 `NoDirectPath` 并失败。介绍配对只转发配对信令，不转发数据。
- 不引入信令/协调服务器；首次成员关系由用户手工两两建立，已认证连接上的介绍配对可补全其余边。
- 配置先行：普通用户先 `p2p-net config init`（唯一角色选择点），再 `sudo p2p-net`；root 无配置只打印引导，不写 `/etc` 或 root 配置。
- 只做 L3 TUN；不承诺 L2/TAP、以太网广播/组播、LAN 自动发现。
- 在独立 `feat/` 分支开发、通过测试后提交中文 PR；状态写入 `docs/STATUS.md`。
- 明确区分“文档规划”“有源码”“经过 CI/手工真实双机验证”，不虚报已完成功能。
- 不修改旧 Go `p2p-friend` 仓库；Go v0.16.4 仅为 Transfer 的只读参考。
- 跨仓库修改必须检查 SDK 当前真实代码、主分支与尚未合并的功能 PR；SDK 的规格/实现票落在 `p2p-sdk`，本仓库只保留依赖记录。

## 新会话用法

用户只需说：“读取 `p2p-net` 仓库状态并继续开发”，Agent 就应当按上面的顺序自主寻找任务、核实 CI、按 `docs/SPEC.md` 的里程碑推进，而不是等待用户重复整个历史。
