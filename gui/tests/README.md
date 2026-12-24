# Windows GUI 交互回归

在 `gui/` 执行 `npm ci` 和 `npm test`。默认 Vitest 包含邀请请求未返回时取消、停止和忽略迟到失败的回归。

浏览器测试使用 Node 22+、已有的 `playwright-core` 和 Chromium，不由项目安装或下载浏览器。将 `NODE_PATH` 指向含 `playwright-core` 的 `node_modules`，`CHROMIUM_PATH` 指向可执行文件。已在 Node 24、playwright-core 1.66.1、Chromium 158 上运行：

```sh
NODE_PATH=/path/to/node_modules CHROMIUM_PATH=/path/to/chromium npm run test:windows-ux
```

脚本重新构建正式前端，在本机回环地址启动 Vite 预览。各页面独立运行正式 `main.ts` 与 `api.ts`，仅模拟 Tauri 命令、事件和剪贴板。回执和连接文本为测试数据；模拟授权取消、重载和关闭命令不代表真机授权、落盘或进程清理。

在 `gui/` 复核真实配置写入、配对服务与双工模拟引擎：

```sh
cargo test --locked -p p2p-net-gui-core --lib -- app::tests:: pairing::tests:: ipc_client::tests::
```

在产品仓根目录单独验证原址复用、并行尝试及本机双向通信：

```sh
cargo test --locked -p net-core --lib -- cancelling_a_stalled cancelling_while_connecting inviting_a_configured embedded_confirmation_releases
cargo test --locked -p net-core --test quic_loopback -- loopback_pairing_establishes_bidirectional_datagrams manual_invites_survive_hours
```

回环不验证真实 NAT、Wintun 或 Windows 双机通信。
