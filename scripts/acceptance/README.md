# 真机验收脚本（Windows v0.2 ↔ Linux v0.1.0）

配合 `issues/063-windows-acceptance.md` 使用。脚本只做“采集与判定”，配对本身仍在 GUI/CLI 里完成。

## 文件

- `acceptance-windows.ps1`：Windows 11/10 端，先修改文件顶部 `$Install` / `$Data`。
- `acceptance-linux.sh`：Linux 端，默认 `P2P=p2p-net`，证据写到 `~/p2p-evidence`。

两端都不要用虚拟机、WSL、netns 或 loopback。

## 先搞清楚角色和地址

| 角色 | 地址 | 怎么产生 |
| --- | --- | --- |
| 创建网络（`config init` 选“创建网络”） | 固定 `10.77.0.1`，永不复用 | 邀请方自己写入 |
| 加入网络（`config init` 选“加入网络”） | 由 `p2pjoin1:` 凭证分配，第一个是 `10.77.0.2` | 加入方按凭证写入 |

- 角色由 `config init` 的选择决定，写进各自的 `config.toml`；**不能在线互换**。
- 要测“双向角色”，就是两组互相独立的测试：做完场景 A 后停引擎、清配置，再重新做场景 B。
- 场景 A：**Windows 创建（`.1`）→ Linux 加入（`.2`）**。
- 场景 B：**Linux 创建（`.1`）→ Windows 加入（`.2`）**。
- 两端脚本的默认地址**都是场景 A**：
  - Windows 默认 `ExpectedIp/Peer = 10.77.0.2`、`Bind = 10.77.0.1`；
  - Linux 默认 `PEER = 10.77.0.1`、`BIND = 10.77.0.2`。
- 场景 B 下两端所有命令都要显式覆盖地址，见下文。

## 取得脚本

Windows：

```powershell
# 从 Linux 机器拷（推荐）
scp -r 50server:/home/jrlc/workspace/github_projects/P2P-Proj/p2p-net/scripts/acceptance C:\p2p-test\
```

或从 GitHub 分支压缩包解压：

```powershell
Invoke-WebRequest https://github.com/juezhong/p2p-net/archive/refs/heads/feat/windows-v0.2.zip -OutFile "$env:TEMP\p2p-net.zip" -UseBasicParsing
Expand-Archive "$env:TEMP\p2p-net.zip" "$env:TEMP\p2p-net-src" -Force
```

Linux（已有仓库则直接用）：

```bash
cd ~/workspace/github_projects/P2P-Proj/p2p-net/scripts/acceptance
chmod +x acceptance-linux.sh
```

> 开始前先确认没有旧引擎在跑（`pgrep -a -x p2p-net`）。如果有，先优雅停止；`baseline` 必须在引擎停止、没有 `p2pnet0` 的状态下采集，否则 `after-stop` 会把正常清理误判成差异。
> 如果旧引擎是用 `--config <路径>` 启动的（例如仓库里的 rc.11），它的配置不在 `~/.config/p2p-net`；`reset-config` 不会动它，请手动停止该进程。

---

# 场景 A：Windows 创建网络（`.1`），Linux 加入（`.2`）

两端默认值都适用于本场景，命令不用加地址参数。

## A1 连接前

| 顺序 | 机器 | 命令 | 前提 |
| --- | --- | --- | --- |
| 1 | Windows | 编辑脚本顶部 `$Install`（安装目录）、`$Data`（数据目录） | 已安装 setup |
| 2 | Windows | `.\acceptance-windows.ps1 baseline` | 引擎未启动 |
| 3 | Linux | `./acceptance-linux.sh install` | 能访问 GitHub；装官方 v0.1.0 |
| 4 | Linux | `./acceptance-linux.sh baseline` | 引擎未启动 |
| 5 | Windows | GUI 开始配置 → **创建网络** → 启动网络 → UAC 允许 | 本机显示 `10.77.0.1` |
| 6 | Windows | `.\acceptance-windows.ps1 verify-tun` | 第 5 步完成，全部 PASS |

## A2 配对

1. Windows：添加成员 → 邀请新成员 → 新建预留，得到 `p2pjoin1:`，发给 Linux。
2. Linux：`p2p-net config init` → 选 **2) 加入方** → 粘贴 `p2pjoin1:`。
   - 本机变成 `10.77.0.2`；打印 `p2pack1:`，发回 Windows。
3. Windows：粘贴回执 → 得到连接 INVITE，发给 Linux。
4. Linux：`sudo p2p-net` → `join` → 粘贴 INVITE → 打印 REPLY，发回 Windows。
5. Windows：粘贴 REPLY → peer 行进入 Connected。
6. Linux：`./acceptance-linux.sh verify-tun` → 全部 PASS（默认 `BIND=10.77.0.2`、`PEER=10.77.0.1`）。

## A3 数据面

接收端先启动，发送端后启动。

| 测试 | 先在 Linux 运行 | 再在 Windows 运行 | 期望 |
| --- | --- | --- | --- |
| ping | — | `.\acceptance-windows.ps1 ping` | 10/10 |
| TCP W→L | `./acceptance-linux.sh http-server` | `.\acceptance-windows.ps1 tcp-client` | TCP True + HTTP 200 |
| TCP L→W | — | `.\acceptance-windows.ps1 tcp-listen` | Linux 发送后 Windows 打印 `hello-tcp-from-linux` |
| | 再运行 `./acceptance-linux.sh tcp-send` | | |
| UDP W→L | `./acceptance-linux.sh udp-recv` | `.\acceptance-windows.ps1 udp-send` | Linux 打印收到的报文 |
| UDP L→W | — | `.\acceptance-windows.ps1 udp-recv` | Windows 打印 `hello-udp-from-linux` |
| | 再运行 `./acceptance-linux.sh udp-send` | | |
| MTU | `./acceptance-linux.sh mtu` | `.\acceptance-windows.ps1 mtu` | 1160；1100 PASS；1400 期望失败 |

## A4 停止与清理

| 顺序 | 机器 | 命令 | 期望 |
| --- | --- | --- | --- |
| 1 | Linux | 菜单 `quit` | 优雅离开 |
| 2 | Windows | GUI 停止网络 | 引擎退出码 0 |
| 3 | Windows | `.\acceptance-windows.ps1 after-stop` | 适配器/路由消失，默认路由/DNS 不变 |
| 4 | Linux | `./acceptance-linux.sh after-stop` | TUN/地址消失，与基线一致 |

---

# 场景 A → 场景 B 之间：必须完全重置

不能在线改角色。两台都停止并清空后，再按场景 B 重新建网。

## 重置 Windows

```powershell
# GUI 已停止网络并退出
.\acceptance-windows.ps1 reset-config
# 归档场景 A 的证据，重新采集场景 B 的基线
Rename-Item C:\p2p-evidence C:\p2p-evidence-scenarioA -ErrorAction SilentlyContinue
.\acceptance-windows.ps1 baseline
```

## 重置 Linux

```bash
# 场景 A 的引擎已在菜单 quit 退出
./acceptance-linux.sh reset-config          # 把 ~/.config/p2p-net 移走
mv ~/p2p-evidence ~/p2p-evidence-scenarioA
./acceptance-linux.sh baseline
```

---

# 场景 B：Linux 创建网络（`.1`），Windows 加入（`.2`）

从这一步开始，两端命令都要显式覆盖地址。Linux 统一加前缀：

```bash
export BIND=10.77.0.1 PEER=10.77.0.2
```

## B1 连接前

| 顺序 | 机器 | 命令 | 前提 |
| --- | --- | --- | --- |
| 1 | Linux | `p2p-net config init` → 选 **1) 邀请方** | 本机 `10.77.0.1` |
| 2 | Linux | `sudo p2p-net` → 菜单 `reserve` | 得到 `p2pjoin1:` |
| 3 | Windows | GUI 开始配置 → **加入网络** → 粘贴 `p2pjoin1:` | 本机 `10.77.0.2`；得到 `p2pack1:` |
| 4 | Linux | `reserve ack '<p2pack1>'` | 得到连接 INVITE |
| 5 | Windows | 启动网络 → UAC 允许 | 适配器出现 |
| 6 | Windows | `.\acceptance-windows.ps1 verify-tun -ExpectedIp 10.77.0.2` | 全部 PASS |
| 7 | Linux | `./acceptance-linux.sh verify-tun`（已 export 地址） | 全部 PASS |

## B2 配对

1. Windows：添加成员 → 粘贴连接邀请 → 粘贴 INVITE → 打印 REPLY，发回 Linux。
2. Linux：`p2p-net> pair 10.77.0.2 --reply` → 粘贴 REPLY → 自动确认。
3. 双方进入 Connected。

## B3 数据面（Linux 已 export 上述变量）

| 测试 | Linux | Windows |
| --- | --- | --- |
| ping | `./acceptance-linux.sh ping` | `.\acceptance-windows.ps1 ping -Peer 10.77.0.1` |
| TCP W→L | `./acceptance-linux.sh http-server` | `.\acceptance-windows.ps1 tcp-client -Peer 10.77.0.1` |
| TCP L→W | `./acceptance-linux.sh tcp-send` | `.\acceptance-windows.ps1 tcp-listen -Bind 10.77.0.2` |
| UDP W→L | `./acceptance-linux.sh udp-recv` | `.\acceptance-windows.ps1 udp-send -Peer 10.77.0.1` |
| UDP L→W | `./acceptance-linux.sh udp-send` | `.\acceptance-windows.ps1 udp-recv -Bind 10.77.0.2` |
| MTU | `./acceptance-linux.sh mtu` | `.\acceptance-windows.ps1 mtu -Peer 10.77.0.1` |

## B4 停止与清理

同 A4：Linux `quit` → Windows 停止网络 → 两端 `after-stop`。

---

# 阶段三：边界项（两个场景各做一次）

| 顺序 | 机器 | 命令 | 前提 | 说明 |
| --- | --- | --- | --- | --- |
| 1 | Windows | `.\acceptance-windows.ps1 crash-engine` | 已连接 | 手动看 GUI 是否报“引擎错误” |
| 2 | Windows | `.\acceptance-windows.ps1 crash-gui` | 重启并启动后 | 引擎自动退出、适配器消失 |
| 3 | Linux | `./acceptance-linux.sh kill-engine` | 已连接 | Windows 30 s Reconnecting / 60 s Failed |
| 4 | Windows | 诊断导出后 `.\acceptance-windows.ps1 diag -Zip <zip>` | 已导出诊断包 | 无凭证、无意外 IPv4 |
| 5 | Windows | 管理员：`.\acceptance-windows.ps1 fw-block`，测完 `fw-unblock` | — | 记录 NoDirectPath/失败行为 |

安装/卸载（第 17–20 项）没有脚本，按 `issues/063` 的命令手工走：引擎运行时卸载被拒；停止后彻底清理；检查 `Get-PnpDevice` / `pnputil`；确认数据目录保留；再测一次取消 UAC 的卸载。

## 结束

把两端的证据目录一起归档：

- Windows：`C:\p2p-evidence-scenarioA\`、`C:\p2p-evidence\`（场景 B）
- Linux：`~/p2p-evidence-scenarioA/`、`~/p2p-evidence/`（场景 B）

凭证、INVITE/REPLY 不要放进证据包；若命令行历史里出现过，打码后再发。
