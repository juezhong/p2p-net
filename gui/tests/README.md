# Windows GUI 交互回归

在 `gui/` 执行 `npm ci` 和 `npm test`。默认 Vitest 包含邀请请求未返回时取消、停止和忽略迟到失败的回归。

浏览器测试使用 Node 22+、已有的 `playwright-core` 和 Chromium，不由项目安装或下载浏览器。将 `NODE_PATH` 指向含 `playwright-core` 的 `node_modules`，`CHROMIUM_PATH` 指向可执行文件。已在 Node 24、playwright-core 1.66.1、Chromium 158 上运行：

```sh
NODE_PATH=/path/to/node_modules CHROMIUM_PATH=/path/to/chromium npm run test:windows-ux
```

脚本重新构建正式前端，在本机回环地址启动 Vite 预览。各页面独立运行正式 `main.ts` 与 `api.ts`，仅模拟 Tauri 命令、事件和剪贴板。回执和连接文本为测试数据；模拟授权取消、重载和关闭命令不代表真机授权、落盘或进程清理。

第一阶段走查覆盖主控台三个入口、设置内复制回执、邀请与设备隔离、最低地址预览和冲突改选。双端交换用浏览器布局坐标检查输入在输出上方，分别核对粘贴时零提交、点击一次核对回执或生成应答、主动复制及剪贴板拒绝后的手工输入。链路质量用模拟 `LinkStats` 验证三档、缺样、过期和重连后的重新采样，不用于认定实际网络质量或校准阈值。焦点回归覆盖引擎事件重绘不打断输入框焦点与选区、恢复可见后重新聚焦，以及切回窗口时指针按下期间到达重绘或焦点事件不吞掉按钮的一次点击；并逐个覆盖全部 `data-field` 输入框在引擎事件/状态刷新并发到达时保持焦点、已输入内容与选区（含「新建邀请 → 新建预留 → 指定 IP」、IME 组合期间延迟重建、跨界面切换不把旧界面字段恢复到新界面，票 44）。

在 `gui/` 复核真实配置写入、配对服务与双工模拟引擎：

```sh
cargo test --locked -p p2p-net-gui-core --lib -- app::tests:: pairing::tests:: ipc_client::tests::
```

在产品仓根目录单独验证原址复用、并行尝试及本机双向通信：

```sh
cargo test --locked -p net-core --lib -- cancelling_a_stalled cancelling_while_connecting inviting_a_configured embedded_confirmation_releases
cargo test --locked -p net-core --lib -- creator_five_allocates online_creator_five_gets_one allocation_fills_a_hole allocation_reports_exhaustion online_reserve_fills_holes members_must_receive_a_pending_release
cargo test --locked -p net-core --test quic_loopback -- loopback_pairing_establishes_bidirectional_datagrams manual_invites_survive_hours
```

回环不验证真实 NAT、Wintun 或 Windows 双机通信。
