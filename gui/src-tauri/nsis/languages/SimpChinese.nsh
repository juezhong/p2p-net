; p2p-net custom NSIS messages (Simplified Chinese), ticket 061.
;
; Derived from Tauri CLI v2.13.0:
;   crates/tauri-bundler/src/bundle/windows/nsis/languages/SimpChinese.nsh
; Tauri's `customLanguageFiles` replaces the built-in file, so every string
; below is kept and only `noPermissionToCloseApp` and `webview2AbortError` are
; adjusted for p2p-net (SPEC §18.8.2, §18.8.4). Re-check on Tauri upgrades.

LangString addOrReinstall ${LANG_SIMPCHINESE} "添加/重新安装组件"
LangString alreadyInstalled ${LANG_SIMPCHINESE} "已安装"
LangString alreadyInstalledLong ${LANG_SIMPCHINESE} "${PRODUCTNAME} ${VERSION} 已经安装了。选择你想要执行的操作后点击下一步以继续。"
LangString appRunning ${LANG_SIMPCHINESE} "{{product_name}} 正在运行！请关闭后再试。"
LangString noPermissionToCloseApp ${LANG_SIMPCHINESE} "p2p-net 的网络引擎（net-engine.exe）仍在运行。请先在 p2p-net 中停止网络，等待引擎退出后重试。"
LangString appRunningOkKill ${LANG_SIMPCHINESE} "{{product_name}} 正在运行！$\n点击确定以终止运行。"
LangString chooseMaintenanceOption ${LANG_SIMPCHINESE} "选择要执行的维护操作。"
LangString chooseHowToInstall ${LANG_SIMPCHINESE} "选择你想要安装 ${PRODUCTNAME} 的方式。"
LangString createDesktop ${LANG_SIMPCHINESE} "创建桌面快捷方式"
LangString dontUninstall ${LANG_SIMPCHINESE} "请勿卸载"
LangString dontUninstallDowngrade ${LANG_SIMPCHINESE} "请勿卸载（此安装程序禁止未卸载就进行版本降级的操作）"
LangString failedToKillApp ${LANG_SIMPCHINESE} "无法终止 {{product_name}}。请关闭后再试。"
LangString installingWebview2 ${LANG_SIMPCHINESE} "正在安装 WebView2..."
LangString newerVersionInstalled ${LANG_SIMPCHINESE} "有一个更新版本的 ${PRODUCTNAME} 已经安装了！不推荐你安装旧的版本。如果你真的想要安装这个旧的版本，推荐先卸载当前版本。选择你想要执行的操作后点击下一步以继续。"
LangString older ${LANG_SIMPCHINESE} "旧的"
LangString olderOrUnknownVersionInstalled ${LANG_SIMPCHINESE} "系统中已存在版本为 $ExistingVersionKind 的 ${PRODUCTNAME}。推荐先卸载当前版本后再进行安装。选择你想要执行的操作后点击下一步以继续。"
LangString silentDowngrades ${LANG_SIMPCHINESE} "降级操作在此安装程序上已禁用，无法进行安静安装，请使用图形操作界面。$\n"
LangString unableToUninstall ${LANG_SIMPCHINESE} "无法卸载！"
LangString uninstallApp ${LANG_SIMPCHINESE} "卸载 ${PRODUCTNAME}"
LangString uninstallBeforeInstalling ${LANG_SIMPCHINESE} "安装前卸载"
LangString unknown ${LANG_SIMPCHINESE} "未知"
LangString webview2AbortError ${LANG_SIMPCHINESE} "无法安装 WebView2，应用无法运行。请联网后重试，或从 https://developer.microsoft.com/microsoft-edge/webview2/ 手动安装 Microsoft Edge WebView2 Evergreen Runtime 后重新运行安装程序。"
LangString webview2DownloadError ${LANG_SIMPCHINESE} "错误：无法下载 WebView2 - $Webview2DownloadResult"
LangString webview2DownloadSuccess ${LANG_SIMPCHINESE} "WebView2 引导程序下载成功"
LangString webview2Downloading ${LANG_SIMPCHINESE} "正在下载 WebView2 引导程序..."
LangString webview2InstallError ${LANG_SIMPCHINESE} "错误：安装 WebView2 时失败，错误代码：$Webview2InstallExitCode"
LangString webview2InstallSuccess ${LANG_SIMPCHINESE} "成功安装 WebView2"
LangString deleteAppData ${LANG_SIMPCHINESE} "删除应用程序数据"

; p2p-net 卸载彻底清理（票 062，SPEC §18.8.5）。
LangString p2pnetThoroughCleanupPrompt ${LANG_SIMPCHINESE} "彻底清理（需要管理员）$\n$\n删除 p2p-net 的 Wintun 适配器；只有在没有其他产品（WireGuard、Tailscale 等）使用 Wintun 时才卸载共享驱动。此操作需要一次管理员授权。$\n$\n无论是否清理，都会删除应用文件；用户数据与数据目录指针会保留。"
LangString p2pnetCleanupFinished ${LANG_SIMPCHINESE} "引擎报告彻底清理成功。如果仍有其他产品使用 Wintun，共享驱动会按设计保留。$\n$\n如需手动清除残留，请打开设备管理器卸载“P2PNet Tunnel”网络适配器，或运行 pnputil /enum-drivers。"
LangString p2pnetCleanupIncomplete ${LANG_SIMPCHINESE} "引擎报告清理未完成（例如适配器被占用或驱动卸载失败），Wintun 适配器和/或共享驱动可能仍然存在。$\n$\n如需手动清理，请打开设备管理器卸载“P2PNet Tunnel”网络适配器，或运行 pnputil /enum-drivers 后删除 Wintun 驱动。"
LangString p2pnetCleanupNotRun ${LANG_SIMPCHINESE} "管理员授权被取消或启动失败，因此未删除 Wintun 适配器与共享驱动。应用文件仍会被删除。$\n$\n如需手动清理，请打开设备管理器卸载“P2PNet Tunnel”网络适配器，或运行 pnputil /enum-drivers 后删除 Wintun 驱动。"
LangString p2pnetCleanupSkipped ${LANG_SIMPCHINESE} "已跳过彻底清理，Wintun 适配器与共享驱动会保留。$\n$\n如需手动清理，请打开设备管理器卸载“P2PNet Tunnel”网络适配器，或运行 pnputil /enum-drivers 后删除 Wintun 驱动。"
