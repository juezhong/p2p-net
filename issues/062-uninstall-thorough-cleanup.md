---
id: 062
title: 卸载彻底清理与共享 Wintun 驱动保护
status: in-progress
blocked_by: [061]
blocks: [063]
assignee: Claude Code
---

# 卸载彻底清理与共享 Wintun 驱动保护

## 目标

为卸载器提供默认勾选、经一次 UAC 的“彻底清理”：删除 p2p-net 自己的 Wintun 适配器，只在系统没有其他 Wintun 适配器时卸载共享驱动；有 WireGuard/Tailscale 等用户时保留驱动并明确提示；取消 UAC 时诚实说明残留与手动清理方式。

## 交付

- `net-engine.exe --cleanup --tun-name <name>`：不建管道、不启动数据面；确认引擎未运行；只按名称 + 确定性 GUID/tunnel type 删除 p2p-net 自己的适配器。
- 检测其他 Wintun 适配器：没有其他用户才调用 `WintunDeleteDriver`；有则保留驱动并提示；绝不 force 删除他人驱动。
- 卸载器集成：默认勾选“彻底清理（需要管理员）”，触发 UAC 调用 `--cleanup`；取消 UAC 仍删除应用文件，保留驱动/适配器并给 `设备管理器`/`pnputil` 手动清理说明。
- 数据目录保留：不删除 `HKCU\Software\p2p-net\DataDir`；跳过安装目录内的 `data`；说明彻底删除数据的路径。
- 引擎运行时卸载被阻断；GUI 运行时可关闭或提示。
- CI：`--cleanup` 参数/互斥/错误路径单测；真实驱动清理只在真机。

## 验收

- [ ] 真实 Win10/11：只有 p2p-net 适配器时，彻底清理删除适配器并卸载 Wintun 驱动。
- [ ] 有其他 Wintun 适配器时，只删自己的适配器、保留共享驱动并明确提示。
- [ ] 取消 UAC 后应用文件删除、驱动/适配器保留，卸载器给出手动清理说明，不假装已清干净。
- [ ] 引擎运行时卸载被拒；数据目录/HKCU 指针保留；安装目录内 `data` 未被删除。
- [ ] 清理失败给出可操作错误，不删除他人设备。

## 验收命令

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
# 真实 Windows（管理员终端）
net-engine.exe --cleanup --tun-name p2pnet0
Get-NetAdapter | Where-Object InterfaceDescription -like '*Wintun*'
pnputil /enum-drivers | Select-String -Pattern 'wintun'
```

## 真机/CI 边界

- CI 只能测参数、互斥与错误路径；**驱动删除、共享驱动检测、UAC 取消、真实设备清理必须真机**。
- 不使用 CI/netns/loopback 冒充。
- 最终 21 项验收归 063。

## 备注

- 参考 Tailscale 的 `uninstallWinTun` 行为（BSD-3；如复制代码保留 notice）；不复制 GPL-3.0 代码。
