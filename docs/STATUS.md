# p2p-net 状态交接

> 本文件是版本状态的权威记录：v0.1 Linux CLI 已发布；v0.2 Windows GUI 已实现并随 `v0.2.0` 发布（Windows 10/11 x64 安装包 + Linux v0.1.0 资产同一 Release）。维护者于 2026-12-07 确认 Windows 10/11 均可正常使用；此前各轮真机证据与限制记录保留在下方，供追溯。Android 进度不在本分支跟踪。更新时间：**2026-12-26**。

## 2026-12-26：Windows 第二阶段候选 RC2【已预发布，待真机验收】

从 `feat/windows-ux-integration` 的 `d7fd0fc` 发布 [windows-v0.2.1-rc.2](https://github.com/juezhong/p2p-net/releases/tag/windows-v0.2.1-rc.2)。未合入 main，未替换正式版。安装器内部仍显示 `0.2.0`，以 [安装包校验值](ARTIFACTS.md#win-rc2) 区分。

- [GitHub Actions 51939374472](https://github.com/juezhong/p2p-net/actions/runs/51939374472) 四项通过：工作区、Windows 引擎、GUI 和 NSIS 安装卸载。本机 Linux：workspace 854 passed、GUI vitest 170、Chromium 28、gui-core 129。
- 本版为覆盖发布（tag 已移动）：相比首版 rc.2 新增票 44 修复（切换窗口按钮首次点击被吞 + 全部输入框在重渲染/切界面时丢焦点）。首版产物作废。
- 相对 rc.1 新增：票 39/40/41 GUI 反馈修复，票 14/15/18/22/23/24/42/43 前置链与身份/目录/连接意图/协调直连，及审查修复（目录授权合并、意图拦截、取消重试、可达性分类、目标身份校验、net-engine 目录接线）。
- 仍未验证：真实跨网双机、Windows 真机 UI（焦点/剪贴板/UAC/COM 重置）、真实剪贴板。`self_member_id` 未接（SDK 临时证书）；普通断开保留控制通道待改 SDK link；`self_member_id` 接线后 18/42/43 才在生产运行时完全生效。

## 2026-12-25：集成分支新增身份、目录、连接意图与协调直连（票 15/18/22/23/24/42/43）

在 `feat/windows-ux-integration`（未合入 main、未发布）上按票序实现第二轮：成员按 SDK 认证指纹登记（15）、认证后目录同步（18）、邀请权限/移除/退出（22）、断开三态与禁止（23）、共同在线成员协助直连（24）、邀请链共享可见性（42）、协调直连且重试不回退重邀（43），另有 GUI 侧 14/39/40/41。

- 本机 Linux 验证：`cargo fmt`/`clippy -D warnings`/`cargo test --workspace` 全绿，前端 vitest 通过；票内真机、真实 NAT、Windows GUI 与 GitHub Actions CI 项均未验收，不得据此宣称完成。
- 已知未接线：`EngineOptions.member_directory`/`self_member_id` 尚未在 `net-engine` 生产构造处填充，目录同步、共享过滤、协调直连在真实运行时可能退化为旧行为（待后续接线）。
- 复审记录：Spec/Standards 双轴审查已执行，第一批修复（目录授权合并、意图拦截、取消后重试）已合入；其余项见各票 Status。

## 2026-12-25：Windows 第一阶段 RC1【已预发布，待真机验收】

2026-12-24 从 `feat/windows-ux-integration` 的 `c5e1e11fbe337c6e7af6aed6d6b557b590eec01e` 发布 [windows-v0.2.1-rc.1](https://github.com/juezhong/p2p-net/releases/tag/windows-v0.2.1-rc.1)。未合入 main，未替换正式版。安装器内部仍显示 `0.2.0`，以 [安装包校验值](ARTIFACTS.md#win-rc1) 区分。

- [GitHub Actions 51565919290](https://github.com/juezhong/p2p-net/actions/runs/51565919290) 四项通过：工作区、Windows 引擎、GUI 和 NSIS 安装卸载。另有本地前端 134/134、GUI Core 116/116、正式前端配模拟引擎的 Chromium 15/15。双 SDK 回环验证了 GUI 自动确认后双方同时接受仍可连接，不等于穿越真实 NAT。
- 相比下方初版：设备和邀请管理分开，回执仅在加入结果和本次会话设置中可复制。新预留在允许范围内从低到高选址。对方输入在上、本机输出在下；主动粘贴只预览，核对回执和接受邀请均一步完成。已连接行显示质量，缺样不判差。
- 待 Windows 10/11 双机验证跨网通信、真实剪贴板与 UAC、断网取消和重连、停止后网卡及路由清理、重启后计数与批量撤销。长时运行和磁盘满仍未验证。第二阶段大部分仍暂停；本集成分支新增实现 15 设备身份、18 成员目录同步、22 邀请权限、23 连接意图、24 协助直连、42 共享授权、43 协调直连（见下方新增小节）。本版仍未提供按网络 ID 隔离网卡、跨重启恢复一次性文本或修改现有 IP。

## 2026-12-24：Windows 虚拟局域网集成【RC1 前的历史基线】

`feat/windows-ux-integration` 按 SPEC §18.13–18.14 分批集成。以下票号来自本地跟踪表，不代表整阶段验收。

- 01（`b6814b5`）：核心收到取消命令后可退出配对或连接，保留成员和地址预留。空闲时重复取消无副作用；迟到成功不覆盖重试，已连接时仍需显式断开。
- 02（`cd57fbe8`）：普通 IPC 请求保持串行，取消和停止可在原回复未到时送达，按发送顺序匹配回复。双工模拟覆盖迟到回复、断管、超时和恢复；未确认不等于已停止，未据此认定原用户故障是死锁。
- 03（`17e9e3e`）：按成员独立连接，处理重复提交、交叉邀请，隔离旧实例结果。
- 04：用户认可原型整体方向，未逐场景签收。原型留在产品仓外，未提交；05–10 是正式代码，独立实现和测试。
- 05（`2e73b43`）：启动前可见已保存成员，连接或重试指定成员不重新分配地址。
- 06（`3ad28b9`）：网络设置中管理邀请、指定地址、逐项撤销并反馈部分失败。邀请方按原邀请保留待核对回执，返回不取消；明确接收后再询问是否发连接邀请，重开不重复提交。
- 07（`b160b8ef`、`e211281`）：首次创建或预览加入，取消提权保留输入，停止后可编辑设置。创建默认 `.1`，可手选 `10.77.0.1–254`；创建者选 `.5` 后可在线或离线首次邀请 `.1`，加入者不因此取得创建者权限。已有成员同步限制仍在，未解决分区并发分配。
- 08（`48a9d06`）：连续识别入网凭证、回执、连接邀请和应答，提示错贴或重复，支持手动复制。加入方可在当前会话返回复制回执，刷新、切换目录或重启不保证恢复。新手动配对等人应答不限时，自动介绍仍限 1200 秒；旧邀请沿用原时效，认证、一次性状态和 I/O 超时不变。
- 09（`3457f4d`）：启停前后使用同一主控台，成员行提供重试、取消、断开和停止重连；支持本机备注。成功提示约 3 秒消失，不清除错误或行状态。
- 10（`bf4b292`）：核对状态，区分等待、无直连路径和引擎失联并提供恢复操作。
- 11（`2e534523`）：诊断集中显示路径、事件序号和包统计，序号缺口或实例变化时清除旧结果。计数采用饱和累加，日志限制轮转和重复错误，常规日志和导出共用敏感信息过滤。模拟写入失败不等于真机磁盘写满或长时间运行验收。
- 14（`92569fb`）：独立网络按稳定标识创建、枚举、加载和改名，不读取或更改旧配置。配置层已实现，独立身份界面已在集成分支接入（命令 create/rename/list 已注册），重新打开存储不等于真机重启验收。
- 26（`8a819ea`，仅实验）：[九项回环实验](INVITE-FEASIBILITY.md)表明一次邀请和一次应答仍需可信渠道核对比较码；旧文本可读不代表重启后能恢复临时状态。模拟时间和换网不等于真实长时或 NAT 验证。

**已完成的 CI**（Linux 工作区、Windows 引擎生命周期、GUI 构建与测试、NSIS 冒烟）：

- `9665c50` [Push](https://github.com/juezhong/p2p-net/actions/runs/51534363672) / [PR](https://github.com/juezhong/p2p-net/actions/runs/51534373024) 通过，覆盖 01、26 和旧版 14 草稿，不计入新版 14 验收。
- `6dc25ca` [Push 引擎冒烟](https://github.com/juezhong/p2p-net/actions/runs/51535414182/job/159271397582) 未收到 `JoinCredential`，[PR](https://github.com/juezhong/p2p-net/actions/runs/51535422502) 通过。02 修复凭证事件与回复顺序并避免持续事件阻塞取消、停止后，`265af44` [Push](https://github.com/juezhong/p2p-net/actions/runs/51538294537) / [PR](https://github.com/juezhong/p2p-net/actions/runs/51538305602) 均通过，含 11。
- 03 `17e9e3e` [Push](https://github.com/juezhong/p2p-net/actions/runs/51541350869) / [PR](https://github.com/juezhong/p2p-net/actions/runs/51541359022) 通过。
- 新版 14 `92569fb` [Push](https://github.com/juezhong/p2p-net/actions/runs/51544538816) / [PR](https://github.com/juezhong/p2p-net/actions/runs/51544547700) 通过，含独立身份测试 4/4。
- `3ad28b9` [Push](https://github.com/juezhong/p2p-net/actions/runs/51550942920) / [PR](https://github.com/juezhong/p2p-net/actions/runs/51550953760) 通过，前端 107/107、GUI Core 108/108。覆盖 05、06、07 初版和 10，不覆盖后续手选地址、08 或 09。

新增行为尚未在 Windows 10/11 真机或真实 NAT 下验收。`v0.2.0` 的结论不覆盖本轮，也不代表成员重连、邀请管理或跨重启恢复已交付。

## 2026-12-07：`v0.2.0` 发布

- 维护者确认：**Windows 10 x64 与 Windows 11 x64 均已在本机验证可安装、启动、配对和使用**；据此签收 063 并执行 064。
- 发布：tag `v0.2.0`（commit `9ebc809`），Release <https://github.com/juezhong/p2p-net/releases/tag/v0.2.0>；同一 Release 提供：
  - `p2p-net-v0.2.0-windows-x64-setup.exe`，SHA256 `6195ab7c0336d9df5b94f097ad005d14be672d775f91266ca5a80fed31d40aa4`（Windows CI run `47724974420`）；
  - Linux `p2p-net-v0.1.0-linux-x86_64-gnu`（`d7c8daaf…c138a`）、`-musl`（`8fab9b2f…d369`），与 v0.1.0 发布同一组二进制；
  - 合并的 `SHA256SUMS`。
- 版本：GUI `0.2.0`；`net-engine` 调整为 `0.2.0 (protocol 1)`；Linux CLI 保持 `0.1.0`，不随 Windows 版本改名。
- 范围与限制：仅 Windows 10/11 x64 与 Linux x86_64；安装包未签名（SmartScreen 提示未知发布者）；无自动更新；不常驻后台/无托盘/无开机自启。
- 证据说明：下方 2026-12-04 的“场景 A 证据包”是逐文件留存的真机记录；场景 B、NAT、崩溃、安装卸载等项由维护者真机签收，未逐项留存日志。早前小节中的“未验证/063 未通过”表述是当时状态，不代表 `v0.2.0` 的发布结论。

## 2026-12-04：Windows 11 真机首次启动测试（失败证据与修复，待复测）

- 环境：真实 Windows 11 x64；安装路径 `C:\...\Downloads\<新建目录>`（纯英文、含空格路径未测）；NSIS 安装成功；首次启动选择数据目录、创建 `10.77.0.1/24` 配置成功；点“启动网络”后 UAC 授权成功，Wintun 适配器短暂出现后消失。
- 现象：GUI 日志 `engine handshake ok` 后 5 s 报 `[ipc.timeout] 等待引擎响应超时`，引擎进程退出码 11；两次重试相同。引擎日志：`Engine::start failed ... code="tun.address_not_ready" error=TUN error: TUN address did not become preferred within 5 seconds`。
- 根因：`WintunProvider::open` 在 `start_session` **之前**配置地址；无 session 时 Wintun 链路处于断开状态，DAD 无法完成，地址一直 `Tentative`。同时 GUI 的请求超时为 5 s，短于驱动首次加载/启动所需时间，导致先把引擎启动误报成 IPC 超时。
- 修复：`open` 先 `start_session` 拉起链路，再 `configure_address`/`configure_mtu`/路由；`MIB_UNICASTIPADDRESS_ROW` 创建时显式 `DadState = IpDadStatePreferred`；地址超时日志记录最后的 `DadState`；GUI `REQUEST_TIMEOUT` 由 5 s 提高到 30 s（与引擎 30 s 接受窗口一致）。文档同步本记录。
- 未验证：上述修复**尚未在真机复测**；Wintun 驱动装载、地址/DAD、MTU 读回、路由与默认路由/DNS 不变、跨平台配对仍归 063。此条目只记录一次真实失败与对应代码修改，不构成通过证据。

## 2026-12-04：Windows 11 真机复测：启动与单次手工配对成功（部分证据；063 仍未通过）

- 环境/安装：真实 Windows 11 x64；使用 CI run `47279165186`（commit `be5e684`）的 `setup.exe` 覆盖安装；安装路径为 C 盘 `Downloads` 下新建纯英文目录（含空格/中文路径未覆盖）。
- 首次启动/配置：数据目录选择成功；创建 `10.77.0.1/24`、MTU 1160、TUN `p2pnet0`；`config.toml` 无 BOM。
- 启动：UAC 授权；GUI 日志 `engine handshake ok` → `engine running`；引擎日志 `engine_started`/`engine_running`（`event_seq=1`），**未再出现 `tun.address_not_ready`**；用户观察 Wintun 虚拟网络保持存在。
- 配对：08:26:54 `pairing_started`（Manual）→ 比较码自动确认 → 08:27:15 `peer connected`（`duration_ms=20788`，`session_generation=1`）；对端 `10.77.0.2` 写入 `config.toml`，`label=liyunfeng`（证明引擎以 GUI 调用者身份写用户文件成功）。
- 停止/清理：08:30:10 对端 `GoingAway(shutdown)` → peer closed；08:30:24 `stop` → `session_end Ok(Stop)` → `engine_stopping` → `engine_stopped`；GUI `engine process exited code=0 phase=stopped`。用户观察虚拟适配器/网络消失。
- 已知噪声（非失败）：停机关闭传输时 SDK 输出两条 `ERROR I/O error: UDP demultiplexer shut down`；进程退出码仍为 0，后续在日志层过滤/降级。
- **仍未验证（063 不得通过）**：真实 Windows 10 22H2/19045；LAN 与家庭 NAT 各至少一次；Windows 创建/Linux 加入与 Linux 创建/Windows 加入双向角色；TUN 上 ping/TCP/UDP；MTU 读回、默认路由/DNS 前后不变；`taskkill /F`/GUI 崩溃残留清理；单实例、60 s 重连窗口、`NoDirectPath`、诊断包脱敏、安装/卸载彻底清理、干净 Win10 WebView2 离线、SmartScreen/SHA256、Windows 防火墙。
- 用户补充（2026-12-04）：对端为 **Linux x86_64 的 rc.11**（发布记录中 rc.11 与 v0.1.0 指向同一 commit `2f4361e`；最终证据仍建议用正式 v0.1.0 资产）；网络为**同一局域网**，暂无 NAT 设备；TUN 上 `ping 10.77.0.2` 通（ICMP，已证明数据面双向可达），TCP/UDP 未测；停止后用户确认 Wintun 适配器与 `10.77.0.0/24` 路由消失；默认路由/DNS 尚未做前后对比，Win10 机器后续可测。

## 2026-12-04：场景 A 证据包（Windows 创建 / Linux 加入；部分通过，063 仍未通过）

- 来源：用户提交的 `p2p-evidence.zip`（Windows）与 `binarys/net/rc.11/p2p-evidence/`（Linux）；采集时间约 18:01–18:09。
- 版本：Windows GUI `0.2.0`，`net-engine 0.1.0 (protocol 1)`；Linux 对端仍为 rc.11 二进制（自报 `p2p-net 0.1.0`），内核 `5.4.0-150-generic`。证据未记录对应的 CI run/commit，不能据此认定构建身份。
- 环境记录：Windows `Get-ComputerInfo` 返回 `Windows 10 Home China / version 2009 / build 26200`；build 26200 实际属于 Windows 11 25H2，产品名串是系统自身返回值。Windows 默认路由为 `0.0.0.0/0 via 192.168.4.1`（ifIndex 17）。Linux `eth0` 为 `192.168.1.130/24`、默认网关 `192.168.1.1`，接口显示为 `eth0@if2`（veth 特征）。**两端不在同一 /24，且 Linux 接口呈容器网络特征**；这是否满足 063 的“同一 LAN、真实 Linux 主机”尚需用户确认，未确认前按未满足处理。
- 已验证（有文件）：
  - Windows：TUN `p2pnet0`（ifIndex 53）地址 `10.77.0.1/24`、`AddressState=Preferred`、MTU 1160；只有 `10.77.0.0/24` 直连路由与本地 /32，无默认路由；TUN 无 DNS。基线默认路由仍经物理网络 `192.168.4.1`。
  - Linux：`p2pnet0` 地址 `10.77.0.2/24`、MTU 1160、`10.77.0.0/24` 直连路由，带 `UP` 标志。
  - 数据面（ICMP）：Windows `ping 10.77.0.2 -f -l 1100 -n 3` 3/3 通过（约 2 ms）；`-l 1400` 返回“需要拆分数据包但是设置 DF”，与 MTU 1160 的预期一致。说明场景 A 的隧道已建立并能双向承载 IPv4 报文。
- 未取得证据（不得勾选）：
  - Linux 侧超 MTU 测试未成功：`ping -M do` 报 `invalid option -- 'M'`（该机 ping 不支持此参数），`mtu-1100.txt` 为空；属工具限制，不是产品结论。
  - 本证据包没有 ping/TCP/UDP 结果文件，没有停止后的适配器/路由清理与默认路由/DNS 前后对比，也没有配对日志。
  - 场景 B（Linux 创建 / Windows 加入）、NAT、Windows 10、崩溃/`taskkill`、单实例、关闭确认、30/60 s 重连、`NoDirectPath`、诊断脱敏、安装/卸载彻底清理、WebView2、SmartScreen/SHA256、Windows 防火墙均无本轮证据。
- 结论：场景 A 的 TUN/地址/MTU/路由基线与 ICMP 数据面在 LAN 上**部分通过**；063 **不通过**。用户决定本轮不做场景 B，因此“Windows 作为加入方（粘贴 `p2pjoin1:`/INVITE、生成 `p2pack1:`/REPLY）”这条真机路径仍完全未验证。

## 2026-12-03：首个 Windows CI 运行（47135037225）的测试/打包缺陷修复

- 事实：`feat/windows-v0.2`（tip `315533c`）首个 Windows CI 运行中 **MSVC 构建成功**，仅 3 个测试/打包缺陷失败；修复后尚未在 `windows-latest` 重跑，不得视为 Windows 已验证。
- `net-engine` 管道 ACL 与日志文件 ACL 单测：Windows 把当前用户 SID 缩写为 `LA` 并把 `GENERIC_*` 映射为具体权限（管道 `0x12019f`、文件 `FR`），原先的 `GA`/完整 SID 子串断言误报。测试改为直接从安全描述符读取 DACL，用具体 SID 与访问掩码断言：SYSTEM 全权、当前用户仅一条对应的读/读写 ACE、无 Everyone/Users；安全语义未放宽。
- `gui/core` reparse 单测：`/data/p2p-net` 在 Windows 是盘符相对路径，会在 reparse 检查前以 `data_dir.not_absolute` 失败；测试改用平台临时根下的绝对路径，并保留相对路径用例。
- NSIS：`${GetFullPathName}` 并非 NSIS 3.x 的宏或核心指令，生成的 `installer.nsi` 报 `Invalid command`；改为 `System::Call 'kernel32::GetFullPathNameW(...)'`，保留空/相对先行校验、规范化后的盘符根检查，并对失败/截断中止。`installer.test.ts` 增加静态回归断言。
- 本机门禁：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、GUI `npm ci && npm run build && npm test`、`cargo test -p p2p-net-gui-core`、Windows-GNU `cargo check/clippy --tests -p net-engine --features test-tun` 与 GUI core check/clippy 均通过（Windows-GNU 仅编译；本 Linux 主机不能运行 Windows 测试）。

## 2026-12-03：v0.2 双轴评审修复（源码/测试；真机未验证）

- SPEC §18.6.3 impersonation：引擎在握手时 `ImpersonateNamedPipeClient` → `OpenThreadToken` + `DuplicateTokenEx` → `RevertToSelf` 复制 GUI 调用者 token；运行时 peer/reservation 写统一经 `net-core::embedded::ConfigStore`（新增 `CallerIdentity` seam，`FileConfigStore::with_caller_identity`），每次同步原子写前 `SetThreadToken`、写后 `RevertToSelf`，期间不 `.await`。impersonation 失败/无法恢复身份时写失败（`config.persist`），绝不回退管理员身份。Linux CLI 路径（直接 `write_peers_atomic`/`ReservationBook::save` + `owner`）逐项不变。平台无关 seam 有 Linux 单测（失败不落盘）；真实令牌、ACL 与 over-the-shoulder 写盘仍必须在 Win10/11 真机验证（§18.11）。
- SPEC §18.8.5 卸载 TUN 名：`--cleanup` 现在接受且只接受 `--config <绝对 config.toml>`、`--data-dir <目录>`（读 `<dir>\config.toml`）或 `--tun-name` 之一；前两者从用户真实配置派生 `[tun] name`。NSIS hook 读取 `HKCU\Software\p2p-net\DataDir` 并传 `--config`，仅在 `config.toml` 不存在时退回 `p2pnet0`。
- SPEC §18.8.5 结果回报：`ExecShellWait` 不返回提权子进程退出码；`--cleanup --result-file <绝对路径>` 在退出前（含 12/16）写入首行 `ok` 或 `failed`，hook 读取该文件并只在 `ok` 时显示成功，否则显示“清理未完成”与设备管理器/`pnputil` 手动指引。语言文件新增 `p2pnetCleanupIncomplete`。
- SPEC §18.7.6 收敛：移除 v1 GUI 的成员 label 编辑（`rename_peer` Tauri command/前端输入）；成员 label 在 UI 只读，`RenamePeer` 仅保留在嵌入/引擎 API。
- SPEC §18.5.2 残留适配器：确认属于本机（名称 + 确定性 GUID + `P2PNet Tunnel` 描述、无活会话）的残留不再只关闭句柄，而是经与 `--cleanup` 相同的 `DIF_REMOVE` 删除设备实例后再 create；身份不明或会话占用仍保守返回 `tun.device_busy`，绝不触碰其他产品适配器。真实删除路径为真机-only。
- SPEC §18.3.2/§18.4.3：`CommandResult.event_seq` 只在命令实际产生 `outcome.events` 时返回；错误且无事件返回 `null`，不再借用全局最后序号。
- 错误/常量整理：`engine.not_running` 仅表示引擎未运行；新增 `engine.stop_required`（先停止网络）与 `engine.busy`（启动/停止过渡）并写入 §18.4.4。`NetError::EngineNotRunning` 替代 `"not running"` 字符串匹配；GUI 退出码改用 `exit_code` 常量；重复的 `QueryStatus + ipc.busy` 重试抽成单一 helper；`PIPE_NAME_PREFIX`、`wide`、`hex_lower` 去重；删除空的 `focus_requested()`。
- 文档：`docs/STATUS.md` 两处把 Wintun **ZIP** 哈希误写为运行时 **DLL** 哈希的问题已改为 `e5da8447…afce`，并明确 ZIP `07c25618…4ef51` 只用于下载校验。
- 门禁：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、GUI `npm ci && npm run build && npm test`、GUI core cargo 测试、Windows-GNU `clippy -p net-core`（lib）、`clippy -p net-engine --all-targets --features test-tun`、`clippy gui --workspace --all-targets` 均通过（Windows-GNU 仅编译）。真实 UAC/令牌/ACL/Wintun/NSIS 运行仍为真机-only（063）。

## 2026-12-03：票 062 卸载彻底清理与共享 Wintun 驱动保护（仅有源码；真机未验证）

- 有源码（`net-core::tun::wintun_policy`）：纯策略新增 `DriverCleanup`/`driver_cleanup_decision`（仅“其他 Wintun 适配器数量为 0”才允许卸载共享驱动）、“其他设备计数排除自己的确定性 GUID”、Wintun SWD/ROOT 实例 ID 的 GUID 解析，以及“确定性 GUID + `P2PNet Tunnel` 描述”双重身份判定；全部在 Linux 单测覆盖。
- 有源码（`net-core::tun::windows`）：`cleanup_installation(tun_name)` 先加载并校验 `wintun.dll`，再枚举 `SWD\Wintun` 设备（`SetupDiGetClassDevsExW`），只对 GUID 与 `P2PNet Tunnel` 描述都匹配的设备继续；随后用 `Adapter::open(tun_name)` 复核名称+确定性 GUID，探测无活会话，最后 `DIF_REMOVE` 删除设备实例并重新枚举确认消失。仅当其他 Wintun 设备数为 0 时调用 `WintunDeleteDriver`；其他产品（WireGuard/Tailscale 等）存在时保留驱动。绝不“枚举并删除所有 Wintun 适配器”，身份无法确认或删除失败返回可操作错误。
- 有源码（`net-engine --cleanup --tun-name <name>`）：新增独立模式，不建管道、不启动数据面、不读 `config.toml`；参数校验拒绝引擎模式开关与隐藏 self-test；先取 `Global\p2p-net-<tun_name>` 互斥量，引擎运行则退出码 **12**，其他清理失败退出码 **16**；非 Windows 明确退出 3。输出说明适配器是否删除、保留了多少其他 Wintun 适配器、共享驱动是否卸载，并声明未触碰用户数据与 `HKCU\Software\p2p-net\DataDir`。
- 有源码（安装器）：`installer-hooks.nsh` 在交互卸载中默认选中“彻底清理（需要管理员）”，用 `ExecShellWait "runas"` 触发**一次 UAC**运行 sidecar；取消 UAC/启动失败用 NSIS 错误标志识别，仍然删除应用文件，并弹出设备管理器/`pnputil` 手动清理说明，**不声称已清理成功**；静默、被动与 `/UPDATE` 卸载跳过该交互（升级/CI 不弹窗）。安装器不解析用户 `config.toml`，使用默认 `P2PNET_TUN_NAME "p2pnet0"`；改过 `[tun] name` 的用户需手动运行 `net-engine --cleanup --tun-name <name>`。`English.nsh`/`SimpChinese.nsh` 两个完整替换语言文件同步新增 4 条清理消息，静态测试校验键集合一致；数据目录、`<install>\data` 与 HKCU 指针仍保留。
- 测试：net-core 新增清理策略单测（驱动决定、计数、实例 GUID 解析、身份判定）；net-engine 新增 `--cleanup` 参数/互斥/非法 tun 名单测、Linux CLI 错误路径；Windows-only 集成测试断言互斥量被占用时 `--cleanup` 退出 12 且不触碰 Wintun；GUI vitest `installer.test.ts` 19 项（新增默认勾选/单次 UAC/取消不冒称成功/静默跳过/数据保留/语言键一致）。合入 `feat/windows-v0.2` 票 060 后：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo test --workspace` 全绿（net-core 470、net-engine 52+13 CLI、net-cli 既有；netns 约 111 s）；GUI `npm run build` 与 vitest 75 项（installer 19）；Windows-GNU `clippy -p net-core -p net-engine`、`clippy -p net-engine --all-targets --features test-tun`、`clippy gui --workspace --all-targets` 均通过（仅编译，未运行）。
- 未验证（真机/CI 边界）：真实 `SetupDiCallClassInstaller(DIF_REMOVE)` 删除、`WintunDeleteDriver`、其他 Wintun 适配器检测、WireGuard/Tailscale 共存时保留驱动、UAC 取消后安装器行为，全部必须在真实 Win10/11 管理员环境验证（归 063）。**本机无 MSVC/makensis/WebView2，未构建 setup.exe**。`ExecShellWait` 不传递 `--cleanup` 的退出码，安装器只能识别 UAC 取消/启动失败；驱动卸载失败的手动指引以引擎标准错误输出为准（真机验收时记录）。

## 2026-12-03：票 061 NSIS 安装包（配置/hook/CI；本机未产出 setup.exe）

- 有配置：`gui/src-tauri/tauri.conf.json` 启用 NSIS x64 `currentUser`，`SimpChinese` + `English`，`licenseFile` 指向仓库 GPL-2.0 `LICENSE`，`webviewInstallMode: downloadBootstrapper`，并用 `customLanguageFiles` 覆盖中英文消息（WebView2 离线失败给出手动安装 URL、引擎运行提示先停止网络）；sidecar（`externalBin: ["binaries/net-engine"]`）与 `wintun.dll`/`wintun-LICENSE.txt`/`NOTICE.txt` 放在 `tauri.bundle.conf.json` overlay 中，仅在 `tauri build --config` 时合并，安装到 `p2p-net.exe` 同目录。
- 有模板：`gui/src-tauri/nsis/installer.nsi` 基于 Tauri CLI v2.13.0 上游模板（未修改 SHA256 `c9de2fe1…b6a551`）小改，补丁均标 `p2p-net patch`：Wintun 许可证页、目录页 leave 校验（非空/非盘符根/非 UNC/非受保护系统目录/试写临时文件可写）、全新交互安装不预填而升级从 HKCU 预填。`gui/src-tauri/nsis/installer-hooks.nsh` 在 PREINSTALL/PREUNINSTALL 调 `CheckIfAppIsRunning "$INSTDIR\net-engine.exe"`（提权进程只提示中止、不强杀）；基础卸载删应用文件/`logs`、保留数据目录（含 `$INSTDIR\data`）。
- 有脚本/CI：`scripts/windows/vendor-wintun.ps1` 下载官方 `wintun-0.14.1.zip`，先校验 ZIP SHA256 `07c25618…4ef51` 再校验 AMD64 DLL SHA256 `e5da8447…afce`，输出不入库；`scripts/windows/bundle.ps1` 构建引擎 sidecar + Tauri NSIS 并生成 `p2p-net-v0.2.0-windows-x64-setup.exe`/`SHA256SUMS`；`ci.yml` 新增 `windows-nsis`（bundle、布局、未签名、静默安装/卸载、数据保留、SHA256），**尚未在 CI 运行过**。
- 顺带修复：票 054 的 `WINTUN_DLL_SHA256_HEX` 误填为官方 ZIP 的哈希；已拆成 `WINTUN_ZIP_SHA256_HEX`（打包校验）与 `WINTUN_DLL_SHA256_HEX`（运行时校验，`e5da…afce`），并同步 SPEC §18.5.1。未修复会导致运行时拒绝官方 DLL。
- 测试：前端 vitest 新增 `gui/src/installer.test.ts`（13 项）静态断言 bundle 配置、NSIS 模板/hook 与语言消息契约；`net-core` 新增 zip/dll 哈希区分单测。Linux 根门禁与 GUI 前端构建/测试通过。
- 未验证（真机/CI 边界）：**本 Linux 宿主机没有 MSVC/WebView2/makensis，未构建或运行 `setup.exe`**；空目录页、路径校验、WebView2 联网/离线兜底、引擎运行时阻断、SmartScreen 与真实安装/卸载必须按 SPEC §18.11.2 在 Win10/11 真机验收；彻底清理归 062，最终验收归 063。`windows-nsis` CI 任务尚未实际执行，不得声称已通过。

## 2026-12-03：票 060 GUI 边界状态、恢复、诊断导出与离线预留（仅有源码；真机未验证）

- 引擎错误页：崩溃/失联/UAC 后 preflight/IPC 失败均进入 `engine_error`，显示稳定 `UiError`（code/category/message/detail）与引擎进程退出码；主操作“查看详情”，次操作“重启引擎（再次 UAC）/退出/诊断”；不自动重拉。`EngineView` 新增 `exit_code`，崩溃/致命帧后仍保留具体错误并记录退出码，重启或干净停止清零。
- UAC：取消（`ERROR_CANCELLED` 1223）进入“需要管理员授权”，显示原因与错误码，主操作“重新请求授权”，次操作“查看原因/返回主控台”；其它 `ShellExecuteExW` 失败进入引擎错误并带 Win32 错误详情。两条路径都不改配置、不写管理员配置。
- 恢复：WebView 重建且引擎仍运行时，前端进入“恢复中”，用 `recover_session` 的 `QueryStatus`（snapshot + `event_seq`）对账；对账完成前禁用操作。事件缺口/Lagged 由同一 `SessionHandle` 重新取快照，不重放；`instance_id` 变化重置基线。恢复后一次性文本不还原，按类型给出且仅给出一个正确动作：丢失 `p2pjoin1:` →“取消预留并重新邀请”（引擎运行）；丢失连接 INVITE →“重新生成连接邀请”；丢失 REPLY →“重新粘贴连接邀请”；丢失回执输入 →“重新粘贴凭证”。未提交输入不恢复。
- 离线预留：`ConfigApi::reserve_offline/acknowledge_offline` 仅在**初始 `10.77.0.1` 且 peers 为空、引擎 `stopped`** 时由普通权限 GUI 调用，无 UAC，写 `Offered`/`Acknowledged` 且 `pending_broadcast=true`；`p2pjoin1:` 只经命令响应显示一次，不落盘。其它节点/已有成员/引擎未停止时返回 `pairing.engine_required` 或 `engine.not_running`，UI 同步禁用并给理由。启动引擎后由既有 core 启动路径补播 pending 预留（既有 actor 测试覆盖）。
- 删除/清理：删除配置仍只删 `config.toml`，保留 `reservations.toml`；诊断覆盖层新增“清理遗留预留文件…”（二次确认，仅引擎停止时可用），并显示本机预留摘要与损坏预留文件错误（fail-closed）。
- 诊断：覆盖层显示引擎阶段/退出码/PID/版本、`instance_id`、`event_seq`、peer 状态/收发/丢弃/有效 MTU、配置摘要、数据/日志路径与只读引擎日志尾部；新增“导出诊断包…”（用户选择绝对 zip 路径）。导出内容为 GUI+引擎日志、脱敏 `config.toml`、不含 nonce 的预留摘要、OS/架构与诊断摘要；再次脱敏 IPv4/端口、`p2pjoin1:`/`p2pack1:`/`p2pnet1:` 文本与长 hex（nonce/实例 id），不含 INVITE/REPLY、凭证、nonce、密钥或公网地址。
- 关闭/单实例边界沿用 017/058：UAC 弹窗中忽略应用内关闭；运行/启动/停止中二次确认后停止再退出；引擎错误二次确认并提示残留；已停止直接退出；单实例仅聚焦；无托盘/后台/开机自启。引擎尚在退出时再次启动继续返回“引擎正在退出，请稍候重试”。
- 测试：`p2p-net-gui-core` **93** 项（新增引擎退出码、离线预留/回执 gate 与损坏 fail-closed、清理预留、诊断包内容/脱敏/CRC、显式 `ReserveCancel`）；前端 vitest **69**（060 新增 10 项：恢复状态禁用、离线可用性、丢失文本四类动作、WebView 重建推断、连接阶段引擎门控、退出码/清理确认；另含 061 的 installer 13 项）。自动化全绿：根 workspace `fmt`/`clippy -D warnings`/`cargo test`（**692** 通过），GUI `core` Linux clippy/test、`npm run build`/`npm test`，Windows-GNU `clippy --workspace --all-targets`（core + src-tauri）通过。
- **真机未执行（不得勾选）**：真实 UAC 取消/其它 Win32 失败、引擎崩溃（`taskkill /F`）与 GUI 崩溃后重开、HKCU/文件 ACL、WebView 实际重载与 `recover_session`、诊断 zip 在真实 Windows 上的实际内容/可打开性、真实离线预留后启动补播、单实例/关闭确认均未验证；归 063。Linux 无法构建 Tauri 运行时，`tauri build`/NSIS 仍未执行。

## 2026-12-03：票 059 GUI 添加成员、配对与 peer 行（仅有源码；真机未验证）

- 有源码（`gui/core/src/pairing.rs` + `gui/src/model.ts`）：添加成员入口为“邀请新成员 / 粘贴连接邀请”显式二选一，无默认；“高级：手动配对”仅作逃生口。邀请方显式选择预留（只有一条也必须点选）或新建（`ReserveNew`）；`p2pjoin1:` 来自 `JoinCredential` 事件；粘贴 `p2pack1:` 时先解码并校验地址归属（回执地址必须等于所选预留，且邀请方必须是本机）再发 `ReserveAck`；连接 INVITE 来自 `PairingPrompt::Invite` 事件，可按同一预留重新生成；粘贴 REPLY 发 `Pair`/`SubmitReply` 后自动 `Confirm { accept: true }`。
- 加入方：粘贴 `p2pnet1:` 连接 INVITE，`gui/core` 用 `decode_envelope` 校验本机固定地址与地址簿，不匹配时提示邀请方用同一预留地址重新生成，不修改本机地址；`JoinInvite` 成功后自动 `Confirm`；无应用层超时，用户可取消。取消只发 `CancelPairing`，保留预留。
- peer 行：后端 `PeerRow` 提供 `idle/pairing/connecting/connected/reconnecting/failed/closed`、IP/显示名、RTT、收发包/字节、丢弃合计、有效 MTU、`last_failure`、`remote_left`、未持久化标记与行内动作（重新配对/取消配对/断开）；断开与断开全部均二次确认。`SessionOverview` 只细化运行面板标题，单个 peer 的 `Failed/Reconnecting` 不改变全局 `running` 阶段，也不进入“引擎错误”。
- 一次性文本：`p2pjoin1:`/`p2pack1:`/INVITE/REPLY 只经 `engine-event` 进入前端，不进入 `AppSnapshot`/`EngineStatusSummary`/落盘；`event_seq` 缺口或 `instance_id` 变化时清空并显示“一次性文本已丢失”，仅连接阶段提供“重新生成连接邀请”，凭证阶段明确无法恢复（完整动作归 060）。WebView 重建后若引擎仍有 `pairing/connecting` peer，如实提示文本已丢失。
- 后端命令（复用同一 `SessionHandle`，不新开管道）：`refresh_engine_status`、`reserve_member`、`ack_member_receipt`、`create_member_invite`、`join_member_invite`、`submit_member_reply`、`cancel_member_pairing`、`disconnect_peer`、`disconnect_all_peers`。`EngineStatusSummary` 新增 `peers/reservations/overview`；诊断与快照不出现一次性文本。
- 测试：`p2p-net-gui-core` 81 项（新增 19 项配对/peer 行 + `local_virtual_ip`；mock 后端覆盖 reserve/ack 归属校验/生成邀请/JoinInvite→Confirm/SubmitReply→Confirm/可重试错误/取消与断开）；前端 vitest 46 项（新增 19 项：显式选择、一次性事件、比较码不显示、丢失提示、peer 总览、确认框、字段校验）；`cargo fmt`、Linux `clippy`、Windows-GNU `clippy --workspace --all-targets` 通过。
- **真机未执行（不得勾选）**：真实 Windows↔Linux v0.1.0 的 `p2pjoin1:`→`p2pack1:`→`INVITE`→`REPLY` 双向链路、真实 SDK 打洞/UDP/QUIC、Wintun 数据面、TUN 上 ping/TCP/UDP、真实断线/重连/重新配对、UAC 后的实际 GUI 操作均未验证。归 063（最终 21 项）与 015。

## 2026-12-03：票 058 GUI 启动/停止、UAC 与运行面板（仅有源码；真机未验证）

- 有源码：`net-core::ipc` 成为 GUI↔引擎唯一的帧定义（`net-engine::protocol` 仅重导出），新增 GUI 侧 `gui/core` 模块：`engine`（启动参数/引号、UAC 前 preflight、全局状态机、退出码映射、关闭策略、进程与启动器 trait）、`ipc_client`（`hello`/`hello_ack`、串行请求、事件/缺口/`instance_id` 重置、`stop`）、`gui_log`（`gui-*.log`，5 MiB 轮转/保留 5 个，沿用 `Redaction`）、`platform`（Windows `ShellExecuteExW`/`CreateProcessW --version`/WebView2/BCryptGenRandom/命名管道客户端；非 Windows 明确 unsupported）。
- 启动：sidecar 绝对路径 `<install>\net-engine.exe`；UAC 前 preflight 依次校验配置 `validate()`、引擎文件、`--version` 的管道协议精确匹配 1、WebView2、数据/日志目录可写；失败留在“已配置”且不弹 UAC。通过后 `ShellExecuteExW(verb="runas", SEE_MASK_NOCLOSEPROCESS, SW_HIDE)`，保留进程句柄；**不用** `cmd.exe`/`std::process::Command` 启动提权引擎；握手后再校验 `hello_ack.engine_version` 与 UAC 前 `--version` 一致，防止 sidecar 在两次检查之间被替换。`--display-name` 为新增可选参数（HKCU 显示名在提权到另一管理员时不可读），引擎经 `sanitize_display_name` 作为 `EngineOptions.hostname`。
- 状态机（`EngineStateMachine`）：`stopped → waiting_uac → starting → running → stopping → stopped`；UAC 取消（`ERROR_CANCELLED` 1223）→`needs_admin`（配置不变）；启动/preflight/IPC 失败→`engine_error`；停止超时 15 s 只显示“引擎未退出”，保持 `stopping`，不假装成功；崩溃不自动重拉。退出码 2/10/11/12/13/14/15/16 映射到稳定 `UiError.code`，12 的文案含“正在退出，请稍候重试”。
- 运行面板：引擎状态、TUN/有效 MTU（配置值，引擎启动时已读回校验）、数据/日志路径、`instance_id`/`event_seq`、PID/版本与丢弃计数；主操作“添加成员”为占位（059），次操作“停止网络”（二次确认）+“诊断”。诊断覆盖层只读展示最新 `engine-*.log` 的尾部（16 KiB，导出归 060），不并发写引擎日志。关闭矩阵：运行/启动/停止中二次确认“停止网络并退出”；UAC 弹窗中忽略应用内关闭；引擎错误二次确认并提示残留；已停止直接退出；单实例仅聚焦。
- IPC 客户端：单连接、单在途请求、64 KiB 行；事件 `seq` 缺口上报并重新 `QueryStatus` 取基线（不重放）；`instance_id` 变化重置基线并发出事件；`fatal` 帧转成稳定错误；请求/停止均有超时。
- 测试：`p2p-net-gui-core` 61 项（mock 引擎驱动状态机、UAC 取消/关闭矩阵/退出码、preflight、参数与 Windows 引号、`--version` 解析、管道握手/请求/事件/缺口/实例变化/fatal/stop/断开、GUI 日志轮转/脱敏/引擎日志尾部）；前端 vitest 27 项（阶段映射、运行面板动作、确认框、推送更新）。`cargo clippy --target x86_64-pc-windows-gnu --workspace --all-targets`（core 与 src-tauri）通过。
- 未验证（真机/CI 边界）：真实 UAC 弹窗与 `ShellExecuteExW` 进程句柄/`ERROR_CANCELLED`、命名管道 DACL/Medium 标签下的实际连接、`CreateProcessW` 版本探测与 WebView2 注册表探测、`GetExitCodeProcess`/15 s 停止、关闭确认与单实例、MSVC `tauri build`/NSIS、真实 Wintun。归 063/056。UAC、管道与进程句柄行为在本机（Linux）不可执行，不得视为已通过。

## 2026-12-03：票 056 首个 Windows 端到端源码与 headless harness（真机未执行）

- 有源码（非发布）：`net-engine` 增加一个隐藏于 `test-tun` 的白盒 harness `headless-e2e`（`src/bin/headless_e2e.rs`，Cargo `required-features = ["test-tun"]`）。它复用真实命名管道协议、`net_core::embedded` 纯配置 API 与真实 `net-engine.exe`：创建/加入配置、离线或在线 `reserve`/`ReserveAck`、`QueryInviteCandidates`、`Pair(CreateInvite|JoinInvite|SubmitReply)`、打印一次性 `p2pjoin1:`/`p2pack1:`/`p2pnet1:` 文本与 peer 事件、`stop`。它**不是**用户界面，不进入发布资产。
- 复用边界：为让 harness 与进程级测试复用生产代码，`net-engine` 拆出 `lib.rs`（参数、协议、session、preflight），二进制只负责分发；`protocol` 新增客户端编码与 `ServerMessage` 解码（类型化 `hello_ack`/`response`/`event`/`fatal`），全部有 Linux 单测。
- UAC 后 preflight 扩展（SPEC §18.3.3/§18.5）：`WintunProvider::preflight` 现在校验 `wintun.dll` SHA256 后强制加载 DLL（触发 `verify_binary_signature` 的 Authenticode 检查）、探测残留适配器归属/活会话（名称+确定性 GUID，占用即 `tun.device_busy`）、并以当前有效令牌的 Administrators 成员资格作为路由权限的非破坏性代理；引擎 preflight 增加日志目录可写检查（数据/配置目录保留），失败仍以 `fatal` + 退出 11 上报。
- 顺带修复：日志目录此前不在 UAC 后 preflight 中；`headless-e2e --smoke` 可在无 Linux 对端时用 mock TUN 走到在线 `Reserve`→`ReserveAck`→`CreateInvite`，仅用于 Windows CI/冒烟，不作为配对证据。
- 自动化（Linux 本机真实执行）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿（0 failed；net-core 454 单测、net-engine 57 单元 + 9 CLI、net-cli 137 单元 + 集成；netns 等既有集成保持不变）。
- Windows 代理编译（仅编译，未运行）：`cargo clippy -p net-engine --target x86_64-pc-windows-gnu --features test-tun --all-targets -- -D warnings` 与 `cargo clippy -p net-core --target x86_64-pc-windows-gnu -- -D warnings` 通过。MSVC/真实运行仍由 `windows-check` CI 与真机覆盖；本机不能触发 UAC、Wintun 驱动或真实 socket。
- **真机未执行（不得勾选，CI/mock 不是验收）**：真实 Win10 22H2/19045 x64 与 Win11 x64、真实 UAC/over-the-shoulder、真实 Wintun 驱动/适配器/地址/DAD/MTU/路由、真实命名管道 ACL/Medium 标签、真实 `p2p-sdk` Windows UDP/QUIC、与真实 Linux v0.1.0 的双向配对与 ping/TCP/UDP、崩溃/`taskkill /F` 残留清理、默认路由/DNS 不变，全部未验证。最终 21 项归票 063。

### 票 056 真机证据模板（空模板；每次运行复制一份，结果只能填 通过/部分通过/未验证）

- 日期：
- Windows build（`winver` / `Get-ComputerInfo | Select WindowsProductName,WindowsVersion,OsBuildNumber`）：
- 硬件/网络类型：LAN 直连 / 家庭 NAT（至少各一次）；对端 Linux 主机与 v0.1.0 资产名/SHA256：
- 角色方向：Windows 创建 → Linux 加入；Linux 创建 → Windows 加入（各一次）
- 前提：Windows **管理员终端**（harness 继承提权令牌再拉起引擎；否则引擎按设计退出 10）；官方 AMD64 `wintun.dll` 0.14.1（运行时校验 SHA256 `e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce`；ZIP 包哈希是另一个值）必须与 `--engine` 指定的 `net-engine.exe` 同目录，否则 UAC 后 preflight 以 `tun.*` 失败。
- 命令（Windows 管理员终端，源码构建）：
  ```powershell
  cargo build -p net-engine --features test-tun
  # Windows 创建方（离线预留；harness 启动真实 net-engine.exe，默认走 Wintun）
  .\target\debug\headless-e2e.exe --role create `
    --config "C:\p2pnet\data\config.toml" `
    --data-dir "C:\p2pnet\data" --log-dir "C:\p2pnet\logs" `
    --engine "C:\p2pnet\net-engine.exe" --reserve offline --duration 300
  # Windows 加入方（先创建配置，再启动引擎；--invite 为 Linux 创建方的连接 INVITE）
  .\target\debug\headless-e2e.exe --role join `
    --config "C:\p2pnet\data\config.toml" `
    --data-dir "C:\p2pnet\data" --log-dir "C:\p2pnet\logs" `
    --engine "C:\p2pnet\net-engine.exe" --join-credential "p2pjoin1:..." `
    --invite "p2pnet1:..." --duration 300
  # 真实 UAC 路径：先运行 harness --no-spawn（打印 PID/pipe/nonce），
  # 再用 UAC（ShellExecute runas 或管理员终端）启动 net-engine.exe --gui-pid <该 PID>
  .\target\debug\headless-e2e.exe --role create --no-spawn `
    --config "C:\p2pnet\data\config.toml" --reserve offline `
    --pipe '\\.\pipe\p2p-net-<32 hex>' --nonce <32 hex> --duration 300
  # Linux 对端（已发布 v0.1.0）
  p2p-net config init
  sudo p2p-net
  ping 10.77.0.2
  nc -vz 10.77.0.2 12345
  # 清理复查
  Get-NetAdapter | Where-Object InterfaceDescription -like '*Wintun*'
  Get-NetRoute -AddressFamily IPv4 | Where-Object DestinationPrefix -eq '10.77.0.0/24'
  Get-DnsClientServerAddress
  ```
- 脱敏日志：`<log-dir>\engine-*.log`（复制前确认不含 INVITE/REPLY、`p2pjoin1:`/`p2pack1:`、nonce、密钥、公网 IP/端口）
- 结果：**未验证**（本模板为空；以下 §18.11.2 项均未勾选）

### §18.11.2 真机验收清单（本票不勾选；最终由票 063 签署）

- [ ] 1. 安装与首次启动
- [ ] 2. 配置互操作（双向创建/加入，`p2pjoin1:`→`p2pack1:`→INVITE→REPLY，ping/TCP/UDP）
- [ ] 3. 跨平台预留（双向 reserve → config init → 回执 → reserve ack → 连接）
- [ ] 4. 文件互通（config.toml / reservations.toml 可解析）
- [ ] 5. 编码与路径（空格/中文、hostname、BOM/CRLF）
- [ ] 6. 文件权限（提权写后中完整性 GUI 可读写，其他用户不可）
- [ ] 7. 初始 `.1` 离线预留与启动后补播
- [ ] 8. UAC 与 preflight（取消/失败文案、配置不变、不自动重试）
- [ ] 9. 停止/退出清理（适配器、`10.77.0.0/24` 路由、默认路由/DNS）
- [ ] 10. 崩溃与残留（`taskkill /F`、GUI 崩溃、下次启动限定清理）
- [ ] 11. MTU 与包路径（读回 1160、超 MTU 不黑洞、TCP/UDP）
- [ ] 12. 重连边界（约 30 s Reconnecting、60 s Failed、手动重配恢复）
- [ ] 13. 单实例（第二个 GUI 聚焦、退出期提示）
- [ ] 14. 无直连路径（明确 `NoDirectPath`，无中继/TURN/代理）
- [ ] 15. 关闭行为（二次确认、无托盘/自启/后台）
- [ ] 16. 诊断脱敏（诊断包不含一次性文本/凭证/nonce/公网地址）
- [ ] 17. 引擎运行时安装/卸载被拒并提示
- [ ] 18. 彻底清理（仅删自己的适配器；共享驱动保留；取消 UAC 说明）
- [ ] 19. 干净 Win10 的 WebView2 联网安装/离线失败提示
- [ ] 20. 未签名 SmartScreen 提示与 `SHA256SUMS` 校验
- [ ] 21. Windows 防火墙首次提示/规则行为

## 2026-12-03：票 057 Tauri GUI 首个垂直切片（仅有源码；真机未验证）

- 新增独立 `gui/` workspace（不加入根 workspace）：Tauri 2 + TypeScript + Vite，`gui/core` 为 Tauri 无关的配置/数据目录逻辑，`gui/src-tauri` 只做命令壳。
- 数据目录：默认 `<install>\data`；纯字符串路径校验（绝对、非盘符/文件系统根、非 UNC、非 reparse）与 `DataDirFs` 文件系统探测（创建、试写临时文件）分离；通过后写 `HKCU\Software\p2p-net\DataDir`（REG_SZ）。指针缺失/无效时进入选择页，**不静默回退**；`HKCU` 读写经 `GuiSettings` trait，Linux 测试用内存 fake。
- 配置向导：创建 `.1` 或粘贴 `p2pjoin1:` 加入，角色无默认；创建写 `config.toml`（网络名 + 可选显示名）；加入由 `ConfigApi::joiner` 写入本机地址/roster，并由 GUI 生成一次性 `p2pack1:` 回执（不落盘）。完成只写配置，不启动、不连接、不信任。
- 已配置 · 未启动：主操作“启动网络”显式禁用并提示“引擎尚未接入（由票 058 实现；058 已完成该主操作）”；次操作“修改配置”“删除配置”（二次确认，保留 `reservations.toml`）与只读诊断覆盖层。修改配置可改 GUI 本机显示名与 `[[peers]] label`。
- 关闭/单实例：`set_wizard_dirty` + 窗口 `CloseRequested` 只对未提交向导输入二次确认；其余已停止/未配置直接退出；单实例插件只聚焦已有窗口。同步文件 I/O 全部经 `spawn_blocking`。
- 规格差异：v0.1 `config.toml` 没有“本机显示名”字段（`[[peers]] label` 只描述对端）。因此 GUI 的本机显示名保存在 `HKCU\Software\p2p-net\DisplayName`，058 启动引擎时应作为 `EngineOptions.hostname` 传入；`config.toml` 只持久化对端 label。此差异未改 SPEC/共享 schema。
- 已验证：前端 `vitest` 18 项；`p2p-net-gui-core` 35 项（路径校验、数据目录指针、配置 API 临时目录集成、回执/删除/诊断）；`cargo check/clippy --target x86_64-pc-windows-gnu --workspace --all-targets` 通过（仅为 GNU 编译检查，未 MSVC 链接、未运行）。
- 未验证（真机/CI 边界）：HKCU 实际写入与重启记住、Windows 首次启动窗口、单实例/关闭行为、UNC/reparse/只读盘符的真实拒绝、带空格/中文路径、MSVC `cargo build`、`tauri build`/NSIS、UAC/Wintun（058/063）。Linux 宿主无法构建 Tauri（缺 dbus-1/webkit2gtk）。根 workspace 的 Linux 门禁不受影响。

## 2026-12-03：票 055 net-engine 进程与命名管道（仅有源码，未交付 Windows 功能）

- 有源码：`net-engine` 现在解析完整启动参数（`--pipe/--nonce/--gui-pid/--protocol-version/--config/--data-dir/--log-dir`）；`--version` 不检查提权。路径检查拒绝相对/UNC/reparse point/符号链接/错误文件类型（退出 2）。启动顺序：参数/路径 → 提权自检（10）→ 加载配置（互斥量名需要 `tun_name`，失败 2）→ `Global\p2p-net-<tun_name>`（12）→ 带 DACL/Medium 标签的命名管道（`PIPE_REJECT_REMOTE_CLIENTS`，单实例）→ 30 s 内单连接（15）→ 客户端 PID/SID/会话 + `hello` 校验（13）→ `hello_ack`（含 `instance_id`）→ UAC 后 preflight（失败发 `fatal`，11）→ `Engine::start` 即运行 → 服务。
- 协议（056/058 必须遵循）：UTF-8 JSON Lines，单行 64 KiB；客户端帧 `hello`、`{"command":…}`（复用 `ControlRequest` 形状）、`stop`；引擎帧 `hello_ack`、`response`、`event`、`fatal`。`response` 含 `ok/error/snapshot/invite_candidates/event_seq` 且**不携带 events**；`event.seq` 与 `event_seq` 均为十进制字符串；协议版本精确匹配 1。同一时刻一条在途请求；`stop` 由服务端拦截并回 `ok` 后走清理，不入 `Engine::send`。
- 生命周期：持 GUI 进程句柄（`SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION`）与唯一连接；`stop`、管道断开、GUI 退出均 `Engine::shutdown` 后退出 0；无自动重拉/托盘/服务。事件流意外关闭发 `fatal engine.runtime_fatal` 并以 14 退出。`hello_ack.instance_id` 是引擎进程 id（32 hex），`QueryStatus` 快照在 IPC 层归一化为同一 id。
- 安全边界：管道 DACL 仅 GUI 调用者 SID + SYSTEM，SACL 显式 Medium（`S:(ML;;NW;;;ME)`）；best-effort 启用 `SeCreateGlobalPrivilege`/`SeSecurityPrivilege`。日志写 `<log-dir>/engine-<ts>-<pid>.log`，5 MiB 轮转、保留 5 个、沿用 `Redaction`，并 best-effort 授予 GUI SID 读权限。
- 测试：`tokio::io::duplex` 覆盖帧/握手/超长行/断开/事件转发/stop/GUI 退出/运行时致命（45 个 net-engine 单元用例）；跨平台 CLI 参数与退出码 9 个集成用例。Windows 专属单测覆盖管道 DACL/Medium 标签、客户端身份、断连、互斥量冲突、日志 ACL；`tests/windows_engine.rs`（`--features test-tun`）用真实 `net-engine.exe` + mock TUN 走完握手、`QueryStatus`/`QueryInviteCandidates`、`stop`、断连、退出 10/12/15。
- 自动化（Linux）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；net-core 454、net-engine 45+9、net-cli 既有用例无回归。Windows 代理：`x86_64-pc-windows-gnu` 的 `cargo check -p net-engine` 与 `cargo clippy -p net-engine --all-targets --features test-tun -- -D warnings` 通过。CI `windows-check` 扩展为 MSVC check/clippy/test（带 `test-tun`）。
- Windows-CI-only（本机未运行）：真实命名管道创建/连接/DACL 查询、互斥量 `ERROR_ALREADY_EXISTS`、客户端 token SID/会话、`GetNamedPipeClientProcessId`、GUI 进程退出轮询、日志 `SetFileSecurityW`、MSVC 编译与进程级 mock-TUN 生命周期。真机-only：真实 UAC 拉起/over-the-shoulder、真实 Wintun、DACL 在跨用户场景的实际拒绝、安装目录受保护路径、GUI 实际读写引擎日志。归 056/063。

## 2026-12-03：票 054 Wintun provider 与 Windows TUN 自检（仅有源码，未交付 Windows 功能）

- 有源码：`net-core` 的 Windows 占位已替换为真实 `WintunProvider`（实现 `embedded::TunProvider`）；新增平台无关 `tun::wintun_policy`（UUIDv5 GUID、路由冲突判定、DLL SHA256 解码、适配器归属判定），因此纯策略可在 Linux/CI 单测。
- 依赖决策：`wintun-bindings` 精确锁定 `=0.7.40`，启用 `async`（`AsyncSession`）与 `verify_binary_signature`（Authenticode 签名者 WireGuard LLC）；`windows-sys` 增加 `Win32_NetworkManagement_IpHelper`、`Win32_NetworkManagement_Ndis`、`Win32_Networking_WinSock`、`Win32_System_LibraryLoader`。IP Helper 调用全部在 `cfg(windows)` 内。
- DLL：安装目录绝对路径加载 `<exe>\wintun.dll`；每次打开前校验 SHA256 `e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce`（运行时 DLL 哈希；`07c25618…4ef51` 只用于下载 ZIP 包校验，两者不可混用），`SetDefaultDllDirectories` 仅作加载失败兜底。Authenticode 状态：委托 `wintun-bindings` 在加载时验证签名者；本机（Linux）无法执行，未验证。
- 适配器：`open`-first；确定性 UUIDv5（固定 namespace，`tun_name` 派生，不依赖 `network.name`）+ tunnel type `P2PNet`；仅名称+GUID 均匹配才视为本产品残留，活跃会话/无法确认/创建后重命名一律 `tun.device_busy`；不枚举、不删除他人适配器。`wintun-bindings` 未暴露 tunnel type getter，归属判定实际为名称+GUID（已在代码注释说明）。
- 地址/MTU/路由：先置接口 `DadTransmits=0` 再 `CreateUnicastIpAddressEntry`，5 s 内轮询 `DadState=Preferred`；`SetIpInterfaceEntry(NlMtu)` 后 `GetIpInterfaceEntry` 精确读回（不等即 `tun.mtu_mismatch`）；只对固定 `10.77.0.0/24` 调 `CreateIpForwardEntry2`，NextHop `0.0.0.0`，`ERROR_OBJECT_ALREADY_EXISTS` 只在指向本适配器时为成功，否则 `route.conflict`。不建默认路由、不改 DNS、不调用 `netsh`。
- 数据面：`AsyncSession`（ring `0x400000`）适配 `PacketSource`/`PacketSink`；写失败返回错误，由既有数据面按致命错误停机。清理顺序：停数据面（最后一个句柄克隆）→ 删路由 → `WintunEndSession` → 关闭/删除适配器；不使用 `ForceCloseSessions`。
- `net-engine` 最小骨架：workspace 新成员，`--version` 输出 `net-engine 0.1.0 (protocol 1)` 且不检查提权；隐藏的 `--self-test-tun --config <绝对路径>`（非用户界面）在 Windows 创建设备并注入/接收一个 ICMP echo 完成往返，退出码 2/3/4/5 稳定；非 Windows 返回 3。命名管道、互斥量、UAC、`--pipe/--nonce/--gui-pid/--protocol-version/--data-dir/--log-dir/--cleanup` 留给票 055。
- 自动化（Linux）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；net-core 单元 454（含 7 个 Wintun 策略用例），net-engine 单元 7 + 进程级 CLI 5。
- Windows 代理编译：`cargo check -p net-core -p net-engine --target x86_64-pc-windows-gnu` 通过；同目标 `cargo clippy -p net-core -p net-engine -- -D warnings` 通过（`--all-targets` 会被既有未加 `cfg(unix)` 的 Linux 单测阻断，属票 052 遗留，不是本票代码）。MSVC 仍由 windows-latest CI 覆盖，本机未运行。
- 未验证（必须真机 Win10/11 x64）：驱动首次安装与提权行为、`DadTransmits=0` 到 `Preferred` 的实际耗时、MTU 1160 读回、默认路由/DNS/NLA 不变、崩溃/`taskkill /F` 残留清理、创建重命名冲突、ICMP 自检往返、Authenticode 实际执行。CI 只编译，不装驱动、不触发 UAC。端到端归 056，最终验收归 063。

## 2026-12-03：Windows v0.2 GUI 规格（仅规格，未实现）

- 新增 `docs/SPEC.md` §18：Windows 10/11 x86_64 GUI 的唯一实现规格；覆盖进程与引擎 IPC、可嵌入 `net-core` API、Wintun/地址/MTU/路由、配置与数据目录、UI 状态机、NSIS 打包/安装/卸载、验收门槛与未验证项。
- 版本路线：Windows GUI = **v0.2.0**；Android = **v0.3.0**；桌面 TUI 后置。README/SPEC/ARCHITECTURE/AGENTS/ARTIFACTS 的平台表已改为“v0.2 规格已定、未实现”，不提供 Windows 下载或安装指引。
- 017 决策：无托盘常驻；关闭窗口二次确认后停止并退出引擎；v0.2 不做开机自启/自动连接；不使用系统 toast 作为状态通道。
- 未实现：仓库中没有 `net-engine`/`gui` 业务代码，没有 Windows 构建产物，没有 UAC/Wintun/IPC/安装包的真机证据。所有 Windows 行为均为【未验证】。
- 实现票：052–064 已按 tracer-bullet 拆分并进入 `issues/`（052–056 平台/引擎/首个端到端，057–060 GUI，061–062 安装/卸载，063 真机验收，064 发布）；Android 未拆。
- 验收归属：SPEC §18.11；只接受真实 Windows 10/11 x64 与真实 Linux v0.1.0 的配对证据；CI/netns/loopback/虚拟机/WSL/mock 不替代。Android v0.3 不在本次范围。

## 2026-12-03：票 053 可嵌入 Engine facade、事件序号与快照（仅有源码，未交付 Windows 功能）

- 有源码：新增 `net_core::embedded`：`Engine/EngineHandle/EngineOptions/EngineSnapshot/SequencedEvent/CommandResult/TunProvider/TunHandle/ConfigStore/UiError`，以及纯配置面 `ConfigApi`（creator/joiner/load/validate/commit/rename/delete/reserve_offline/acknowledge_offline，全部使用平台提供的绝对路径）。
- 事件：actor 与数据面共用一个 `EventEmitter`；`Seq` 从 1 开始、0 为基线，在 actor 序列化点分配，`checked_add` 到顶发 `Internal("event sequence exhausted")` 并停引擎；线路编码为十进制字符串。`snapshot()` 在序号锁内生成状态，`subscribe()` 先注册再取快照；`Lagged` 不重放，重订阅即新基线。
- 兼容：Linux CLI 继续使用 `ActorHandle::subscribe()` 的裸 `Event` 通道；新增事件（凭证、预留状态、`Connected` 等仅存在于命令结果的事件）只进入序号通道，不改变 CLI 输出/退出码/配置格式。`send(Start/Stop)` 返回 `engine.lifecycle_command`；`CommandResult` 不含 events，仅 `QueryStatus` 返回快照。
- 错误：`UiError { code, category, message_zh, detail }` 与 `NetError::ui()`；`detail` 复用 `Redaction`，稳定码按 SPEC §18.4.4（如 `tun.permission`、`transport.no_direct_path`、`engine.runtime_fatal`）。
- 测试：新增 `MockTunProvider`（复用 `io_mock`）与 18 个 facade 用例，覆盖启动失败回滚、shutdown 幂等/顺序、序号连续与 `u64::MAX` 边界及耗尽停引擎、快照原子性、`Lagged` 重订阅、`instance_id` 重置、生命周期命令拒绝、离线预留前置条件、原子配置写；net-core 单元用例 447。自动化全绿：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。
- Windows 编译：`x86_64-pc-windows-gnu` 代理 `cargo check -p net-core` 通过（CARGO_TARGET_DIR 隔离）；MSVC 本机仍受 `ring`/`lib.exe` 限制，由 `windows-check` CI 覆盖。
- 未交付/未验证：本票不实现 Wintun、`net-engine`、命名管道、GUI 或 UAC；`EngineOptions.config_store` 目前为运行时提供绝对配置路径（文件写仍走既有原子写助手），自定义非文件存储的运行时接线留给 054/055；无任何 Windows 真机证据。

## 2026-12-03：票 052 net-core 平台面拆分（仅有源码，未交付 Windows 功能）

- 有源码：`sys` 按平台拆分（Windows hostname=`GetComputerNameExW`、随机数=`BCryptGenRandom`）；`tun` 拆为 `mod/linux/windows`，Windows 为明确失败的占位；`control` 改为 `cfg(unix)` + `control-socket` feature 双重门控，仅 `net-cli` 启用；`config_path` 仅 Unix；`libc`/`tun` 改为目标条件依赖。
- Linux 行为不变：配置格式、0600/0700 与 sudo 属主语义、CLI 命令/输出/退出码、control socket、TUN/路由清理均未改。自动化全绿：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`；**587** 唯一用例（net-core 单元 419、net-cli 单元 137，其余集成 31），0 failed / 0 ignored。
- Windows 编译：Linux 本机用 `x86_64-pc-windows-gnu` 代理 `cargo check -p net-core` 通过（CARGO_TARGET_DIR 隔离）。本机 `x86_64-pc-windows-msvc` 因 `ring v0.17.14` 构建脚本找不到 `lib.exe` 而无法执行，属环境限制；`.github/workflows/ci.yml` 新增 `windows-check`（windows-latest，MSVC）作为真实门禁。
- 未交付/未验证：Windows TUN 仍是占位（票 054）、`net-cli` 仍是 Unix-only（Windows 检查失败于 `std::os::unix`/`tokio::signal::unix` 与被门控的 `net_core::control`/`config_path`）；本票没有任何 Windows 真机、Wintun、UAC 或数据面证据。

## 2026-12-03：v0.1.0 正式发布（仅 Linux x86_64）

- `feat/v0.1-rc11` 已合并 `main`（merge `0b122b6`）；`v0.1.0-rc.11`（prerelease）与 `v0.1.0`（正式）指向同一 commit。正式版仅支持 Linux x86_64；Android/Windows/macOS 未发布。
- 用户决定不再等待崩溃检测/重连终止窗口的真机测试即发布 v0.1.0；该发布不表示票 015 的真实 NAT、三机、崩溃/重连时延等验收已全部通过。
- 票 049/050 已关闭；586 唯一用例、fmt/clippy 全绿；本地 rc.11 二进制在 `binarys/net/rc.11-local/`。
- tag `v0.1.0-rc.11` 与 `v0.1.0` → `2f4361e`；均已推送。Release run：`v0.1.0` = `47068715110`，`v0.1.0-rc.11` = `47068716454`，均成功。
- Release：正式 <https://github.com/juezhong/p2p-net/releases/tag/v0.1.0>（`isPrerelease=false`，页面标注仅 Linux x86_64）；prerelease <https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.11>。
- 资产已下载到 `binarys/net/v0.1.0/` 与 `binarys/net/rc.11/`，两个 tag 的 `sha256sum -c SHA256SUMS` 均 OK；musl 为 static-pie，`--version` 为 `p2p-net 0.1.0`。两个 tag 同一 commit，SHA256 相同：musl `8fab9b2febfa94e6a71543da5dbaa2943f4c48a1a4e7d71d8aa905c2a607d369`，gnu `d7c8daaf18b8d397a94529ea408f94888f5c3f2f531f53e70915d0f4b32c138a`。
- 正式 Release 页面明确：仅 Linux x86_64；Android/Windows/macOS 未发布；真实 NAT、三机与崩溃/重连真机时延仍由票 015 跟踪。
- 文档整理：README 改为项目描述；使用说明移至 `docs/USAGE.md`，构建/测试/发布移至 `docs/DEVELOPMENT.md`；清理已合并的本地/远程功能分支与陈旧 worktree，仓库只保留 `main`。

## 2026-12-03：rc.11 集成分支完成（`feat/v0.1-rc11`，已合并 `main`）

- 集成分支 tip `ab18345`：049 合并 `21219c1`、050 合并 `cf13ecd`、两轴评审修复合并 `9f745c2`、关闭提交 `ab18345`；已合并 `main` 为 `0b122b6`。
- 票 049/050 已关闭；586 唯一用例、fmt/clippy 全绿；`netns_actor` 实际 111.65s（SIGKILL 后 31.99s `Reconnecting`，再 66.06s `Failed(reconnect_exhausted)`；重启 B 不配对 4s 保持 Failed；重新配对后 Connected；两次 SIGTERM 约 2.1s 自动离线）。
- 未验证：真实双机的崩溃检测时延、重启/重新配对、NAT/三机仍归票 015；不以 netns/CI 替代。30s idle 让极差但仍在传输的链路更早进入 `Reconnecting`，属本地判定策略，不改变数据面语义。

## 2026-12-03：rc.11 两轴评审修复（`feat/rc11-review-fixes`，已合并 `9f745c2`）

- 终止窗口改为“永久记录 bootstrap 丢失 + 可重新布防 deadline”：丢失时若已 `Reconnecting` 立即布防 60s；更新的 `Connected` generation 只解除当前窗口；之后再次 `Reconnecting` 重新布防；到期时 `Connected` 防御性解除，其余阶段（`Connecting`/`Reconnecting`/`AuthenticationFailed`/`Stopped`）进入 `ReconnectExhausted`。修复旧实现可能在非 `Reconnecting` 阶段到期后永久失防的问题。
- `Event::PeerFailure` 只用于 `Transport(ReconnectExhausted)`；`LinkClosed`/`MtuTooSmall`/`DatagramUnsupported` 不再写 `last_failure`，仍只发 `PeerState(Failed)`/`Event::Error`。测试专用 `MockControls::exhaust` 重命名为 `exhaust_reconnect_window`。
- CLI 文案改为“可直接 invite 重新配对（必要时先 disconnect 清理）”，与 SPEC §8.1/§9.4 的 Failed 候选行为一致；SPEC §5.5/§6.2/§6.4/§6.5/§8.1/§9.4 已同步。
- `netns_actor` 新增：A 到达 `Failed(reconnect_exhausted)` 后重启 B 但不配对，A 保持 Failed 4s 且无 Connected/PeerLeft；随后重新 invite/join 恢复 Connected。
- 自动化（Linux x86_64）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **586**（net-core 单元 418、net-cli 单元 137、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 6、`netns_actor` 1），0 failed / 0 ignored。`netns_actor` 实际 **111.65s**：两次 SIGTERM 约 2.1s 离线；SIGKILL 后 **31.99s** 进入 Reconnecting，再 **66.06s** 进入 `Failed(reconnect_exhausted)`；重启不配对观察 4s；重新配对后 session 4 connected。
- 未声称：真实双机证据仍归票 015；票 050 未关闭。

## 2026-12-03：rc.11 票 050 重连终止窗口（`feat/050-reconnect-terminal`，已合并 `cf13ecd`）

- 规格先行：`docs/SPEC.md` §6.4/§9.4 明确 `Reconnecting` 只承诺**同一引擎会话内**的传输短暂恢复；对端引擎重启、重新配对或换端口不会自动恢复，需要手动重新配对。新增 60 秒本地终止窗口。
- 实现：`sdk_link` 的 monitor 在 **bootstrap QUIC 非优雅关闭**（非应用关闭码 0）时启动 `RECONNECT_TERMINAL_WINDOW = 60s`；窗口内出现新的 `Connected` generation 则取消；到期仍为 `Reconnecting` 时产生新的 `LinkState::ReconnectExhausted`，不伪造 `PeerLeft`。优雅关闭（码 0）仍立即 `RemoteLeft`。（评审修复后改为永久记录丢失 + 可重新布防 deadline，见上一条。）
- 终态映射：`LinkState::ReconnectExhausted` → `SessionState::Failed`，错误为新增的 `TransportError::ReconnectExhausted`（提示“对端不可达或可能已重启，需要重新配对”，退出码 6）。地址、预留、配置与信任不变，不自动重新配对。
- 可操作状态：`PeerStatus` 新增可选 `last_failure: Option<NetError>`（serde default，旧 JSON 可解码），由引擎新增的 `Event::PeerFailure` 写入（仅重连耗尽；其它终态失败不写），新配对/新 `Connected`/本地 `disconnect` 清除；`status`/`peers` 对携带 `ReconnectExhausted` 的 `Failed` peer 显示“重连已终止：对端不可达或可能已重启，可直接 invite 重新配对（必要时先 disconnect 清理）”。`Failed` peer 仍是裸 `invite` 候选。
- 测试：窗口判定纯函数（含 Connected 取消、非 Reconnecting 不终止）、`LinkState` serde、`ReconnectExhausted` → `Failed` + 特定错误、`PeerFailure`/不产生 `PeerLeft`、status JSON 缺失字段兼容、CLI 文案；`netns_actor` 扩展为 SIGKILL 后等待 `Reconnecting`（票 049 的 30s 检测）再断言 60s 内进入 `Failed(reconnect_exhausted)`、无 `PeerLeft`、仍为 `invite` 候选。评审修复后补充“重启不配对不虚假恢复 + 重新配对成功”。
- 自动化（Linux x86_64，`feat/v0.1-rc11` @ `cf13ecd`，含票 049/050）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **586**，0 failed / 0 ignored；`netns_actor` 真实执行 **111.65s**：两次 `SIGTERM` 约 2.1s 自动离线且不 Reconnecting，`SIGKILL` 后 **31.99s** 进入 `Reconnecting`，再经 **66.06s** 进入 `Failed(reconnect_exhausted)`（60s 窗口 + 轮询/状态传播），期间无 `PeerLeft`、地址/预留不变、peer 重新出现在裸 `invite` 候选；重启 B 不配对保持 Failed 4s，重新 `invite`/`join` 后恢复 Connected。
- 未声称：真实双机重启/重新配对证据仍归票 015；票 050 未关闭。

## 2026-12-03：rc.11 票 049 崩溃检测加速（`feat/049-crash-detection`，已合并 `21219c1`）

- 基线：集成分支 `feat/v0.1-rc11` @ `4f1ac5d`；实现分支 `feat/049-crash-detection`，core 提交 `4a2baa8` 及本分支后续提交。未推送、未合并、未发布；票 049 由编排方在合并后关闭。
- 变更：`transport_tuning()` 在既有 DATAGRAM 缓冲之外设置 `keep_alive_interval = 10 s`、`max_idle_timeout = 30 s`（SDK 校验要求 idle ≥ 30 s 且 ≥ 3×keepalive）。该函数由 `Pairing::connect` 用于 bootstrap QUIC 与 managed link，因此两侧共享同一传输判定。未修改/复制 `p2p-sdk`，未新增应用层心跳或配对/连接超时。优雅退出仍由 `GoingAway` 或应用关闭码 0 在秒级处理，不等 idle timeout。
- 测试：`sdk_link` 单测断言精确值 10 s/30 s 并调用 SDK `validate()` 验证边界；`netns_actor` 第 3 个会话扩展为在 `SIGKILL` 后于 40 s 预算内实际观察到 `Reconnecting`（本次 32.0 s），期间及之后未出现 `PeerLeft`/`Closed`/`remote_left`，保留“前 3 s 不误判”的保证；两次优雅 `SIGTERM` 仍在约 2.1 s 自动离线且不进入 `Reconnecting`。
- 自动化（Linux x86_64）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **569**（net-core 单元 402、net-cli 单元 136、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`netns_actor` 1（实际运行约 41 s）、`quic_loopback` 6），0 failed / 0 ignored。两个 netns 测试均真实执行，未跳过。
- 文档：SPEC §9.4 记录检测上限（QUIC idle timeout 30 s + 10 s keepalive，非应用层超时；优雅退出不受影响）与 §12.2 第 4 项；README 同步该边界。
- 未验证/残余：本轮只有自动化与 netns 证据，**没有新的真实双机测量**；真机时延与跨网络抖动取舍仍归票 015。更短的 idle 会让“链路很卡但仍在传输”的连接更早进入 `Reconnecting`（本地判定策略，不改变数据面语义）。对端引擎重启后的自动恢复仍属票 050。

## 2026-12-03：v0.1.0-rc.10 发布（已合并 `main`）

- tag `v0.1.0-rc.10` → `778b9ed`（merge `feat/v0.1-rc10`，父提交 `ef06fb9`）；`main`、`feat/v0.1-rc10` 与 tag 均已推送。Release run `47060255293` 成功（gnu/musl build + publish）。
- Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.10>。
- 资产已下载到 `binarys/net/rc.10/`，`sha256sum -c SHA256SUMS` 全部 OK；musl 为 static-pie，`--version` 为 `p2p-net 0.1.0`。SHA256：musl `b0dd3ee0eb7c63dfc10670ad439181f0ab445b4e5a81870182b5d83c7cd9c36e`，gnu `6ec307dc792a016859c2bf603c06d27de06e45e511023eaa0e44c3d5365f87ca`。
- 用户真机双机验证（2026-12-03，Ubuntu ↔ Fedora，LAN）：重复 `quit` 后对端秒级自动离线（含第二次会话）、A 主动 `disconnect` 后 B 自动关闭、`invite`/`join` 重建会话、名称与显式候选选择均正常；首次连接日志未再出现预留自地址 WARN，正常连接/停止未再出现 UDP demux ERROR；已配置 peer 离线期间的 ping 计入“对端离线”，`未知地址` 不再随已配置 peer 增长。
- 同一轮真机验证暴露两项待办，转 rc.11：票 049（对端引擎被 SIGKILL 后，A 在观察窗口内始终显示“已连接”，按 SDK 默认 120 秒 idle timeout 才可能转 `Reconnecting`）与票 050（`Reconnecting` 只覆盖同一引擎会话内的传输恢复；对端引擎重启后无法自动恢复，却会无限退避、长期显示“重连中”）。票 015 继续跟踪真实多机/三机、NAT、NoDirectPath 与崩溃/重连。
- 票 044–048 与票 047 已关闭。本次按用户授权先合并、再打 tag 发布，与票 047 原写的“先 prerelease 后合并”顺序不同。

## 2026-12-03：rc.10 修复实现与两轴评审（`feat/v0.1-rc10`，已随 rc.10 发布）

- 集成分支 `feat/v0.1-rc10`：票 044 合并 `ca84b3a`、票 046 合并 `d309406`、票 048 合并 `7770dc6`、票 045 合并 `342f9d9`、两轴评审修复合并 `59080d1`、actor/CLI 级 netns 用例合并 `f2f69c2`、短临时目录修复合并 `1c3daa3`、关闭提交 `745ba4d`（此后还有文档 SHA 引用修正）。已随 rc.10 发布（见上一条）；真实多机验收归票 015。
- 票 044（控制消息 ID 跨实例唯一）：`msg_id` 改为 `{virtual_ip}/{128bit 实例}-{counter}`；`ControlDedup::clear_peer` 在新已认证通道建立时清理该 peer 旧记录；重放拒绝可观测（`status`/`doctor` 显示 `introduction.replays`）。修复“B 重启后第二次 GoingAway/Roster 被当作重放丢弃”。
- 票 045（退出可靠投递与快速离线）：发送端在既有退出预算内加有界 flush（最多 150 ms + 100 ms）；接收端用 bootstrap QUIC 的 `ApplicationClosed(code 0)` 兜底为 `LinkState::RemoteLeft`，并新增仅本地使用的 `GoingAwayReason::RemoteClosed`（显示“对端已关闭本连接（未收到原因）”），崩溃/拔网仍 `Reconnecting`。新增 `crates/net-cli/tests/netns_actor.rs`（userns/netns + veth + 真实 `p2p-net run` + 控制 socket，约 10s）：两次正常退出均在约 2.1s 内自动离线且不 Reconnecting，重连后第二次退出同样生效，SIGKILL 3s 内不误判为 PeerLeft；SIGKILL→Reconnecting 的 120s 转换由 engine 单测覆盖，真实双机归票 015。
- 票 046（丢包计数拆分）：`drop_unknown_address` 与 `drop_peer_offline` 取代单一 `drop_unknown_destination`（serde default，旧 JSON 可解码）；CLI 分开展示并注明累计口径，重连缓冲丢弃不再暗示链路质量，“发送”标注为交给链路而非对端收到。
- 票 048（日志噪声）：预留快照跳过 `assigned == peer`；UDP demux 正常拆除的 ERROR 被过滤，评审后收紧为“级别 + 可选时间戳 + 精确消息”匹配，真实 TUN/传输错误不被吞。
- 两轴评审修复：`status_report` 重放计数进入返回字符串（不再 `println!` 绕过缓冲）；`peers_report` 补离线丢包说明；README 标注关闭码兜底仅自动化/loopback 验证、真实双机待 015；`random_instance_id` 与 `JoinNonce` 共享受控的 `/dev/urandom` helper。
- 自动化（Linux x86_64，先 `source env.sh`）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **568**，0 failed / 0 ignored；`netns_e2e` 实际跑通 SDK 配对/TCP/UDP/ICMP，`netns_actor` 真实执行（两次 SIGTERM 约 2.1s 离线、SIGKILL 不误判，约 10s）。
- 票 044–046、048 已关闭；票 047（rc.10 发布）仍待推送/tag/Release 与用户真机确认；票 015 继续跟踪真实双机/三机、NAT、NoDirectPath、重连与重复退出。不把本轮自动化写成真机成功。

## 2026-12-03：票 048 日志噪声清理（`feat/048-log-noise`，未发布）

- 预留快照过滤：`send_reservation_snapshot(peer)` 跳过 `assigned == peer` 的条目（该地址即将/已经成为对端持久化 peer，对端必然拒绝）；其余条目照常发送。预留状态机、文件内容与生命周期语义不变，不新增释放/过期/租约。首次连接不再出现 `reservation_rejected ... reservation assigns this node's own address`。
- UDP demux 降噪：CLI 日志层（`RedactingFormat`）只过滤 `ERROR I/O error: UDP demultiplexer shut down` 这一条已知正常拆除消息；同一文本出现在其他级别，或任何真实 TUN/传输错误，仍按原级别输出。未修改、未复制 `p2p-sdk`。
- 测试：core 新增“快照排除收件人自身地址、其余条目完整、预留文件不变”；CLI 新增“目标消息被过滤、真实 TUN/传输错误与其他级别不被误吞”。
- 自动化（Linux x86_64，已合并 `feat/v0.1-rc10` @ `d309406`，含票 044/046）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **557**（net-core 单元 395、net-cli 单元 133、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored。
- 未验证：真实双机首次连接与正常停止路径的日志效果归票 015。

## 2026-12-03：票 046 丢包计数拆分与展示（`feat/046-drop-counters`，未发布）

- 基线：`feat/v0.1-rc10` @ `5400baa`；实现分支 `feat/046-drop-counters`。未推送、未发布；真实双机/三机验收仍归票 015。
- 计数拆分：`StatusSnapshot` 用 `drop_unknown_address`（目的地址不在地址簿）和 `drop_peer_offline`（已配置/已知地址但当前无活动会话）取代原来的单一 `drop_unknown_destination`；两者均 `serde(default)`，旧状态 JSON/快照仍可解码。地址簿 = 配置 peer + 活跃预留 + 已验证 roster + 曾进入数据面的地址；全局计数自引擎启动以来累计，不随会话结束清零。
- `LinkStats` 移除从未使用的每 peer `drop_unknown_destination`，保留每 peer `drop_reconnecting`（重连超过 50 ms 缓冲后的本地丢弃）。未改变数据面转发、队列容量、MTU、重连或发送策略。
- CLI/文档：`status` 分开打印“未知地址（不在地址簿）”“对端离线（已配置/已知地址，当前无活动会话）”“非法 IPv4 包”，并注明为引擎启动以来累计；每 peer 的队列满/过大/非法与“重连缓冲丢弃（重连超过 50 ms，本地策略，不代表链路质量）”分行展示；离线 peer 说明发往它的包计入“对端离线”累计；明确“发送”只表示已交给本地链路、不代表对端已收到。SPEC §5.2/§5.3/§6.2/§9.4、`--help` 与交互菜单文案同步。
- 测试：engine 覆盖未知地址、已配置但无会话、已移除 peer 三类计数；健康双向转发时未知地址/对端离线均为 0；重连缓冲丢弃不混入两者。CLI 渲染测试覆盖三类文案、离线原因与旧快照解码；core 增加旧（合并计数）快照解码回归。
- 自动化（Linux x86_64）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；票 046 单分支唯一用例 546，合入 `feat/v0.1-rc10`（含票 044）后为 **554**（net-core 单元 394、net-cli 单元 131、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored。
- 未验证：真实双机上的计数语义与展示、重连后再退出的组合场景仍归票 015；本分支不发布。

## 2026-12-03：v0.1.0-rc.9 发布（`feat/v0.1-rc9`）

- tag `v0.1.0-rc.9` → `f4712e7`；`feat/v0.1-rc9` 已推送。Release run `47032241887` 成功（gnu/musl build + publish）。
- Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.9>。
- 资产已下载到 `binarys/net/rc.9/`，`sha256sum -c SHA256SUMS` 全部 OK；musl 为 static-pie，`--version` 为 `p2p-net 0.1.0`、`--help` 正常。SHA256：musl `2263fa1563ef5c4d27fbc06c7b9a7db2de5fe4a1fdae8464bd9f8045680f0be4`，gnu `a328f0fc11febbd3080a90edef8860a48a99553304d0714ec6f1b78c16a95eb7`。
- gnu 资产在 Ubuntu latest 构建，要求 GLIBC 2.38+；本机 glibc 2.31 无法运行（预期），跨机优先 musl。
- 票 040–042 已关闭；票 043 已关闭。rc.9 经用户真机确认后已合并 `main`（merge `bc6336f`）；真实双机/三机验收归票 015。
- 自动化：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 540，0 failed / 0 ignored。

## 2026-12-03：票 040–042 完成（`feat/v0.1-rc9`，rc.9 已发布）

- 集成分支 `feat/v0.1-rc9` tip `9c0b053`（评审修复合并）：040 合并 `5eaeb5d`、041 合并 `aa00bde`、042 合并 `015c09c`、评审修复合并 `9c0b053`，随后以 `f4712e7` 发布 rc.9（见上）；真实双机/三机验收归票 015。
- 票 040（优雅退出自动离线）：`ControlBody::GoingAway { reason }`（`shutdown`/`disconnect`，不可转发、协议版本仍为 1）；`Stop`/SIGINT/SIGTERM 与 `disconnect`/`disconnect --all` 向每个已连接 peer 逐一通告；接收端自动关闭 link/控制通道并停止重连，`PeerStatus.remote_left`/`Event::PeerLeft` 接入状态与前台事件流；之后可直接裸 `invite`。best-effort 发送单条 500 ms、整体约 2 s。
- 票 041（本机名称）：`peers rename <IP|名称> <新名称>`/`--clear`（交互 + 非交互），持久化 `[[peers]] label`；`invite`/`disconnect`/`pair` 接受唯一显示名，重名报歧义并列出 IP，解析使用实时 `QueryStatus` 快照；名称仅为本地显示/输入别名，不广播、不参与信任/路由/地址/成员判定。`Roster.names` 只通告本机 hostname，本地别名不再转发。
- 票 042（显式候选选择，修订票 038）：裸 `invite` 始终列出候选（序号 + IP + 名称 + 状态/类型），单个也需选择，活动会话不是候选；裸 `disconnect` 只列活动会话（含已连接但未持久化）并要求显式选择；删除单候选自动复用与“已连接候选二次确认”。显式 `invite <IP|名称>` 指向活动会话仍返回 `AlreadyConnected`，只提示精确 `disconnect` 命令，不自动断开；全 `Pairing` 时提示显式 `invite <IP>` 或等待。
- 评审修复：抽取共享 `resolve_target`/改名文案；`SessionState` 的 active/invite/legacy-invite/disconnectable 分类集中到 `net-core::domain`；裸 `disconnect` 补入 `unpersisted_peers`；全 `Pairing` 邀请错误不再指向裸 `disconnect`；文档同步票 039/040/041。
- 自动化（Linux x86_64，先 `source ../env.sh`）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **540**（net-core 单元 384、net-cli 单元 127、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored。票 040–042 已关闭。
- 残余：交互菜单不订阅事件流，`PeerLeft`/离线状态在下一次 `status`/`peers`/空行刷新时显示；rc.8 及更早对端会忽略 `GoingAway`；真实双机/三机、跨重启改名、活动会话清理仍归票 015。

## 2026-12-03：rc.9 评审修复（已合并 `9c0b053`）

- 基线：集成分支 `feat/v0.1-rc9` @ `015c09c`（票 040/041/042 已合入）；修复分支已合并为 `9c0b053`，随后随 rc.9 发布；真实双机验收仍归票 015，不把本轮自动化算作双机验证。
- 规格修复：
  - 全部可邀请目标都在 `Pairing` 时，裸 `invite`/`QueryInviteCandidates` 不再提示裸 `disconnect`（该列表不含 `Pairing`）。错误改为提示用显式 `invite <IP>` 重新发起（actor 允许替换进行中的配对）或等待配对结束；混合状态同时保留断开活动会话与配对说明。`Pairing` 仍不是候选、也不进裸 `disconnect` 列表。
  - 裸 `disconnect` 在活动会话之外补入 `StatusSnapshot::unpersisted_peers`（已连接但地址簿写盘失败）。快照只携带其地址、不携带会话状态，故明确标注“已连接但未持久化”；仍要求显式编号选择，不自动断开。
- 标准修复：`resolve_target`（IP 优先 + 实时 `QueryStatus` + `names::resolve_peer_target`）与 rename 成功文案各收敛为单一共享实现；`GoingAwayReason` 中文文案由同一原因短语派生；`SessionState` 的 active / invite / legacy-invite / disconnectable 分类集中到 `net-core::domain`，actor 与交互菜单复用同一谓词；保留 `Command::CreateNewInvite` 旧客户端兼容路径（新 CLI 不使用）。
- 文档：票 041 测试项改为“超长按 64 字符截断（与 039 一致）”；票 039 增补说明自票 041 起 `Roster.names` 只通告本机 hostname、第三方不再经 roster 学到其他 peer 名称；票 040/SPEC/README 明确自动关闭是核心行为，前台 `run` 事件流立即打印，交互菜单在下一次刷新时反映。
- 自动化（Linux x86_64，先 `source ../env.sh`）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **540**（net-core 单元 384、net-cli 单元 127、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored。
- 残余风险：交互菜单不订阅引擎事件流，`PeerLeft` 与自动关闭后的离线状态要等到下一次 `status`/`peers`/空行刷新才显示；这不影响会话已关闭并停止重连的核心行为，也无需为此引入新的流式/轮询架构。真实双机/三机验收仍未执行。

## 2026-12-03：票 042 断开/邀请显式候选选择（`feat/042-explicit-selection`，未发布）

- 基线：集成分支 `feat/v0.1-rc9` @ `aa00bde`（含票 040/041）；实现分支 `feat/042-explicit-selection`，提交 `526c4ae`（core）、`aa04736`（CLI）。未推送、未创建 tag/Release；真实双机验收归票 015。
- 裸 `invite`（票 042 修订票 038）：`QueryInviteCandidates`/CLI 始终编号列出候选（序号 + IP + 名称 + 类型/状态），即使只有一个也要求显式序号；空行取消且不建会话，非法序号不选任何项。候选只含可新连接项：未处于活动会话的本机 `Acknowledged` 预留优先，其次 `Idle`/`Closed`/`Failed` 的已配置成员；`Pairing`/`Connecting`/`Connected`/`Reconnecting` 与同址活动预留均排除。所有目标都在活动会话时返回可操作错误，提示先裸 `disconnect`；真正零候选仍提示 `reserve`/`reserve ack` 或写入配置。选择后打印“已选择 IP (名称)，复用该地址（类型）”。
- 裸 `disconnect`：改用引擎实时 `QueryStatus`，只列 `Connecting`/`Connected`/`Reconnecting`/`Failed` 的活动会话，统一“序号 + IP + 名称 + 状态”；单个也需显式序号，空行取消、非法序号不断开，零活动会话提示“当前没有可断开的活动会话”且不再提示 `config init`。`disconnect <IP|名称>` 与 `--all` 不变。
- 删除票 038 的 `confirm_connected_candidate`/`confirm_reconnect` 二次确认与单候选自动复用测试/文案。显式 `invite <IP|名称>` 指向活动会话仍由 actor 返回 `AlreadyConnected`；CLI 追加精确的 `disconnect <IP>`（有名称时含 `disconnect <名称>`）提示，但不自动断开、不建新会话。`Command::CreateNewInvite` 兼容路径保留覆盖进行中 `Pairing` 的旧语义，新 CLI 不使用。
- 自动化（Linux x86_64，先 `source ../env.sh`；使用独立 `CARGO_TARGET_DIR`）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **534**（net-core 单元 381、net-cli 单元 124、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored。
- 文档：SPEC §6.2/§8.1/§9.1/§9.5/§9.7/§11/§11.4/§12.1 与 README 重连/断开示例同步；菜单帮助说明 `invite`/`disconnect` 均为列表选择、不设默认。票 038 的单候选自动复用与已连接二次确认段落由本票明确取代。
- 未验证：真实双机/三机上的活动会话清理、`Reconnecting` 后显式断开、候选过滤与显式选择交互归票 015；本分支不发布（发布归票 043）。

## 2026-12-03：票 041 本机 peer 名称与名称寻址（`feat/041-peer-names`，未发布）

- 基线：`feat/v0.1-rc9` @ `ffab7c7`；实现分支 `feat/041-peer-names`，提交 `40de0a8`（core）、`87e7f2c`（CLI），并合入 `feat/v0.1-rc9` @ `5eaeb5d`（含票 040）。未推送、未创建 tag/Release；真实双机验收归票 015。
- 本机名称：新增 `Command::RenamePeer { peer, label }` 与 `peers rename <IP|名称> <新名称>` / `--clear`（交互菜单 + 非交互 CLI）。仅允许已配置 peer；`sys::sanitize_display_name` 去首尾空白、拒绝空/控制字符、截断 64 字符，并额外拒绝 IP 形名称；经 `write_peers_atomic` 原子写回 `[[peers]] label`（0600、属主规则沿用），写盘失败报错且内存不变。名称只在本机显示/输入寻址，允许重名，不是身份；改名不广播、不改变对端视图、不进入凭证/INVITE/REPLY。
- 名称寻址：`invite`/`disconnect`/`pair` 目标先按 `VirtualIp`、再按引擎实时 `QueryStatus` 快照的 `display_name` 精确解析；零匹配提示用 `peers`，重名列出全部匹配 IP，绝不静默选第一个；发给 actor 的仍是虚拟 IP。裸 `disconnect` 改为从实时快照选择，不再依赖 CLI 启动配置；候选/选择统一显示 `10.77.0.2 (老王)`，IP 始终保留。`reserve cancel`/`reserve forget` 仍只接受 IP。
- Roster：只通告本机 hostname，不再转发本地 peer 别名（改名不改变对端视图）；接收方仍只在 `label` 为空时学习 hostname。
- 自动化（Linux x86_64，先 `source env.sh`；使用独立 `CARGO_TARGET_DIR` 避免与并发 worktree 共享目标目录；已合入含票 040 的 rc.9 集成分支）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **524**（net-core 单元 377、net-cli 单元 118、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored。
- 未验证：真实双机上的改名持久化、跨重启、重名歧义与名称寻址归票 015；`reserve cancel`/`reserve forget` 不支持名称；裸 `invite`/`disconnect` 的候选过滤与显式选择语义仍归票 042。

## 2026-12-03：票 040 优雅退出通告完成（`feat/040-going-away`，未发布）

- 基线：集成分支 `feat/v0.1-rc9` @ `ffab7c7`；实现分支 `feat/040-going-away`。未推送、未创建 tag/Release；真实双机/三机验收仍归票 015。
- 控制面：新增 `ControlBody::GoingAway { reason }`，`GoingAwayReason` = `shutdown` / `disconnect`（`snake_case`，缺省 `shutdown`）；`is_forwardable() == false`、`session_id() == None`，只走已认证直连控制流，不中继、不承载业务数据。旧版本收到新变体走既有 malformed 丢弃并计数，不崩溃；协议版本保持 1。
- 发送：`Command::Stop`（含 SIGINT/SIGTERM 停止路径）在关闭链路前向每个已认证控制流各发 `shutdown`；`disconnect <peer>` 发 `disconnect`；`disconnect --all` 对每个活动 peer 各发一条。best-effort，单条 500 ms、整体约 2 s，失败只记日志，不阻止退出，也不引入连接/配对超时。
- 接收：仅接受 `channel_from == from`、`to == 本机`、发送方为已配置 peer/已知会话的 `GoingAway`；接受后立即关闭数据面 link、移除控制通道/队列、清理介绍状态并置 `Closed`，记录 `remote_left`，后续 SDK `Reconnecting` 不会恢复；不写配置/预留、不改地址簿/信任。之后裸 `invite` 可直接重新配对。
- UI/事件：新增 `Event::PeerLeft { peer, reason }`；`PeerStatus.remote_left`（serde default，旧快照兼容）。`peers`/`status` 按原因显示“对端已离线/已断开本连接，可 invite 重新配对”，始终保留 `peer <IP> (<显示名>)`；本地 `disconnect`、新配对、重连成功清除标记。
- 自动化（Linux x86_64，先 `source ../env.sh`）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿（用例数见验证记录），真实双机未验证。
- 边界：对端崩溃/断网仍是 `Reconnecting`；混合版本时 rc.8 及更早对端忽略该消息，自动关闭只在双方均为本票之后版本生效。

## 2026-12-03：v0.1.0-rc.8 发布（`feat/v0.1-rc6`）

- tag `v0.1.0-rc.8` → `286db11`；`feat/v0.1-rc6` 已推送。Release run `47023160241` 成功（gnu/musl build + publish）。
- Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.8>。
- 资产已下载到 `binarys/net/rc.8/`，`sha256sum -c SHA256SUMS` 全部 OK；musl 为 static-pie，`--version` 为 `p2p-net 0.1.0`、`--help` 正常。
- SHA256：musl `e5d8c99b6de2e32ddfafbe9e3adec4d74ae48989d90aa7e85653ca992ebbb4c0`，gnu `2edae4b0b7f34512c97e22aeaf6cae152cefa1f030f228a918d52d3e54db9f55`。
- gnu 资产在 Ubuntu latest 构建，要求 GLIBC 2.38/2.39；本机 glibc 2.31 无法运行，需较新发行版；跨机优先用 musl。
- rc.7 已合并到 `main`（merge `8655d0e`）。rc.8 经用户真机确认后已合并 `main`（merge `d4843ee`）；真实双机/三机验收仍归票 015。

## 2026-12-03：票 038–039 完成（裸 invite 候选 + peer hostname，`feat/v0.1-rc6`，未发布）

- 基线：`feat/v0.1-rc6` @ `f964576`；票 039 实现分支 `feat/039-peer-hostname`（`2b39864`、`aaf1040`），合并 `4d33361`；票 038 实现分支 `feat/038-invite-candidates`（`d4b130d`、`c93e074`），合并 `b7fe2a6`；两轴评审修复 `371d75f`，合并 `3ef80ab`（当前 tip）。未推送、未创建 tag/Release；票 038/039 已关闭，验收仍归票 015 真机。
- 038：裸 `invite` 由 actor 两级解析候选——先本机 owner 的活跃 `Acknowledged` 预留（存在时绝不混入已配置成员），无此类预留时才用 `config.peers`；单候选自动复用，多候选列出地址/显示名/状态并要求显式选择，空行取消，已连接 peer 需二次确认；新增只读 `QueryInviteCandidates`，选择阶段不写预留/配置、不建会话、不分配地址，最终由 `Pair { peer, CreateInvite }` 复核。`invite <IP>` 行为不变；`peers` 未连接文案改为“已配置、当前未连接（可 invite 重新配对）”。
- 039：启动读取 `/proc/sys/kernel/hostname`（trim、拒绝空/控制字符、截断 64 字符）；`ControlBody::Roster` 新增可选 `names` 映射（serde default，旧消息兼容），广播本机 hostname 与已知 peer 显示名，第三方可经 roster 学到；收到后仅在该 peer `label` 为空时持久化，绝不覆盖手写 label，写盘失败只告警；`PeerStatus.display_name`（serde default，旧快照兼容）；`peers`/`status`/invite 候选显示 `10.77.0.2 (fedora-vm)` 并始终保留 IP。名称仅显示，允许重名，不参与信任、路由、地址分配或成员判定；短凭证/回执/INVITE/REPLY 不含名称。
- 评审修复：候选显示名统一走 `sys::sanitize_display_name`（与 peers/status 一致，拒绝控制字符/超长）；`peer_line`/`print_status` 共用状态行；删除重复零候选文案与不可达分支；移除冗余 `InviteCandidate.connected`（由 session 推导）；旧引擎不支持的提示不再被通用错误挡住；补取消/拒绝不建会话的决策测试。
- 自动化（Linux x86_64，先 `source env.sh`）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **492**（net-core 单元 354、net-cli 单元 109、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored。
- 未验证：真实双机/三机上的 hostname 展示与“断开后裸 invite 重连”、跨平台（Windows 主机名）与分区/重连场景，归票 015；本分支不发布。

## 2026-12-02：票 034–037 完成（`feat/v0.1-rc6`，未发布）

- 集成分支 `feat/v0.1-rc6` tip `8739420`；票 034（合并 `e798a9f`）、035（合并 `8e8771a`）、036（合并 `c95d920`）、037（合并 `a2d8b50`）已全部关闭；两轴评审修复 `323f9d7`/`7956969`（合并 `8739420`）。
- 结果：连接阶段 `invite` 不再分配/推荐配置地址，新 INVITE 信封不含 `assigned_ip`（旧信封仅解码兼容），`join` 使用本机配置地址；config 模式仅初始 `.1` 且无 peer 时可离线 `reserve`/`reserve ack`（`pending_broadcast`，启动重播、冲突失败关闭）；`reserve` 子命令/帮助/未知命令提示与严格分阶段文案统一；`reserve ack` 成功后直接生成并打印连接 INVITE，推荐流程简化为 4 步，新增“邀请新成员”向导。
- 审查修复：统一在线/离线分配与拒绝文案、预留列表渲染与解析；冲突检测覆盖已同步 roster；已提交 peer 的 pending 预留启动对账；邀请方一致性绑定收紧；`is_sensitive_input` 恢复前缀脱敏。
- 自动化：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 **460**（net-core 单元 330、net-cli 单元 101、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored（Linux x86_64，`source env.sh`）。
- 未推送、未创建 tag/Release；真实双机/三机、LAN/NAT、分区验收仍归票 015。

## 2026-12-02：票 030–033 完成（`feat/v0.1-rc6`，未发布）

- 集成分支 `feat/v0.1-rc6` tip `e06ea03`；票 030（合并 `46f10f5`）、031（`b3aeafc`）、032（`0b27a82`）、033（`f7a8322`）已全部合并并关闭；审查修复 `9315391`（合并 `e06ea03`）。
- 结果：配置阶段短入网凭证/回执；手工配对无应用层超时、无 6 位码；先持久化再报成功与控制面独占；地址预留持久化/回执/广播，无自动过期或租约。
- 自动化：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；唯一用例 414，0 failed / 0 ignored（Linux x86_64，`source env.sh`）。
- 未推送、未创建 tag/Release；真实双机/三机、LAN/NAT、分区验收仍归票 015。

## 2026-12-02：rc.6 审查修复（`fix/rc6-review`，不发布）

- 基线：`feat/v0.1-rc6` @ `f7a8322`；修复合并 `e06ea03`；票 030–033 已关闭；未推送、未创建 tag、未发布 Release。
- 配对：删除 net-core 内复制的 SDK v2 REPLY 预检（前缀/摘要校验）与 `sha2` 依赖；信封/对端错误仍保留 `AwaitingReply` 可重试。SDK 拒绝 REPLY 时 `PendingCreator` 已消耗：清空会话并返回 `PairingError::FreshInviteRequired`（退出码 5），要求重新生成 INVITE；不再落到 `pairing is not ready`。`pair --reply` 不再显示 6 位比较码（仅 DEBUG 日志）。
- 预留：`merge()` 以状态秩为主单调，更高 epoch 不得把 `Acknowledged` 退回 `Offered`；`Released` 终态；同秩仅新 epoch 刷新。`find_remote` 以 `(inviter, assigned, nonce)` 为键，`reserve forget` 删除活动远程项而不被旧墓碑遮蔽。`commit_owner_entry` 在写后回读失败时从磁盘重新加载并采用磁盘状态，避免内存/磁盘分叉与重复分配。新增写盘/回读失败注入测试。
- 共享/清理：新增 `net-core::address` 统一 `10.77.0/24`、nonce、可加入地址与 roster 校验；`JoinNonce` 用于 `Reservation`/`ControlBody` 内部（控制面 JSON 仍为字节数组、`reservations.toml` 仍为 base64url 字符串）；删除未使用 API；CLI 预留/凭证文案与事件渲染去重。
- 文档：SPEC §9.1、票 031/033 明确 SDK 拒绝后必须新 INVITE；ARCHITECTURE 控制面不变量改为 roster/配对信令/地址预留，`ttl` 为跳数。
- 自动化（Linux x86_64，先 `source env.sh`）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全部通过；唯一用例 **414**（net-core 单元 299、net-cli 单元 86、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 5），0 failed / 0 ignored。
- 已知限制：真实双机/三机与 NAT 仍未验证，归票 015；本分支不发布。

## 2026-12-02：票 033 地址预留回执、持久化与广播（`ticket/033-reservation-persistence`，不发布）

- 基线：`feat/v0.1-rc6` @ `0b27a82`（票 032 已合入）；实现分支 `ticket/033-reservation-persistence`。未推送、未创建 tag、未发布 Release、未关闭票 033；真实多机/三机验收仍归票 015。
- 新模块 `net-core::reservation`：
  - `ReservationState` = `Offered`/`Acknowledged`/`Released`（`Offered < Acknowledged < Released`，`Committed` 由持久化 peer/roster 表示）。
  - `Reservation{inviter, assigned, nonce, state, owner, epoch, updated_at}`；**无过期时间、无租约**。同一 `(inviter, assigned, nonce)` 按 epoch/状态单调合并；`Released` 为墓碑，旧广播不能复活；owner 权威；全量快照只合并、不因缺失静默删除远程预留；同址不同 key 按 `(inviter_ip, nonce, epoch)` 确定性裁决。
  - `reservations.toml` 位于 `config.toml` 同目录，0600、父目录 0700、复用原子写与回读校验；读取/解析/校验失败返回错误，调用方失败关闭。
- actor/allocator：
  - 启动加载预留文件；分配输入 = 持久 peer + 本地预留 + 远程预留；`.254` 后仍报 `AddressExhausted`。
  - 已有 peer 的节点只有“已连接控制流 + 至少一次 roster + 预留快照已交换”后才允许新分配；未同步拒绝。预留文件损坏时 `reserve`/`invite` 均返回 `ConfigError::ReservationStore`。
  - `reserve`（及裸 `invite` 的新临时预留）先原子写盘，再提交内存/广播；owner 写失败不广播、不打印可用凭证；成员写失败仍在内存跳过、报错并在状态标“未持久化”。
  - 连接成功仍按票 032 先持久化 peer/roster 再报成功；随后删除该地址的本地/远程预留并落盘。成员收到包含该地址的 roster 时删除远程预留。配对取消/拒绝/连接失败/引擎退出/进程退出均不释放预留；只有显式 cancel/forget、删除配置/预留文件才释放。
- 控制面：
  - 新增 `AddressReservation{state, inviter, assigned, nonce, roster, epoch, origin, ttl}`，仅接受已认证控制流；校验地址/roster/ttl，按 key 去重、忽略旧 epoch；不写 peer/roster、不广播 roster。
  - owner 先落盘后向所有已连接成员 full-mesh 广播；接收方落盘后按 `origin/ttl` 单跳/多跳转发；控制流/roster 同步时交换全量预留快照并幂等合并。
  - 同址冲突按确定性规则释放败方；本地败方写 `Released` 并广播，同时发出冲突事件/错误提示加入方重新配置。明确不声称分区强一致。
- CLI/文档：
  - 新增 `reserve`、`reserve ack <RECEIPT>`、`reserve cancel <IP>`、`reserve forget <INVITER> <IP> [--yes]` 子命令与菜单形式；`reserve` 只打印短 `p2pjoin1:` 凭证和加入方 `config init` 步骤，不打印 IP；`reserve forget` 需确认且只改本机。
  - `status`/`peers` 分区显示已持久化成员 / 本机半预留 / 本机半确认 / 远程半预留/半确认，标注未上线/未持久化，并显示预留文件错误。
  - SPEC 术语、§8.1、§9.1、§9.6.2、§9.7、§11、§16 与 README 更新，明确 `reserve` 是配置阶段地址预留，连接阶段仍用 SDK `invite`/`join`。
- 自动化（Linux x86_64，先 `source env.sh`）：
  - `cargo fmt --all -- --check` → 退出码 0。
  - `cargo clippy --workspace --all-targets -- -D warnings` → 退出码 0。
  - `cargo test --workspace` → 退出码 0；唯一用例 **404**（net-core 单元 290、net-cli 单元 86、`config_check` 4、`config_commands` 16、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 4），0 failed / 0 ignored。新增覆盖：写盘后重启重新广播快照；成员落盘并重启仍跳过；取消后地址可复用且旧 nonce/epoch 不复用；远程 `Released` 释放地址且旧 `Offered` 不复活；本地冲突败方释放并报事件；损坏文件阻止分配；未完成预留快照同步前不分配；`reserve`/`reserve ack` 凭证回执往返；`reserve forget` 只删目标远程项；广播可观察时文件已含 `Offered`。
- 已知限制（本轮不伪造验证）：
  - 真实双机/三机、LAN/NAT、分区、拔网/切网仍未验证，归票 015。
  - 预留广播不是分布式共识：分区期间新建预留的其他节点在收到广播/快照前仍可能不知道；成员可能在收到败方广播前短暂保留败方预留（地址仍被跳过，不重复分配）。
  - 冲突的本地败方通过引擎事件/日志提示；附着的交互 CLI 不订阅引擎事件流，需通过 `status`/`reserve cancel` 或引擎日志确认。

## 2026-12-02：v0.1.0-rc.5 发布

- `main` @ `5d2756f`；tag `v0.1.0-rc.5`；Release run `46836404850` 成功（gnu/musl build + publish）。
- Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.5>。
- 资产已下载到 `binarys/net/rc.5/`，`sha256sum -c SHA256SUMS` 全部 OK；musl `--version` 为 `p2p-net 0.1.0`、`--help` 正常。
- SHA256：musl `e645b22ca58323e07d72d8ed270fdd5e0ca71e1f5eff11172b933f3d3273c01a`，gnu `fbf40fbb55afc2d509f1127b643325908b59a47e30e27a375c5a5a8af65695a5`。
- 验收边界：本轮发布只证明可构建/可下载/可启动；真实双机/三机、LAN/NAT、NoDirectPath、重连仍由票 015 手工执行，未验证。

## 2026-12-02：rc.5 审查修复（`fix/rc5-review`，不发布）

- 基线与范围：`fix/rc5-review`，基于 `feat/rc5-config-address` @ `28dfcf8`（票 025–028）。按两轴审查修复实现与文档，不改变票状态、不创建 tag、不发布 Release。
- 集成结果：分支 `feat/rc5-config-address`（审查合并 `c3d8f14`，票 025–028 已关闭）；015 仍开放等待真实多机验收；未推送、未发布。
- 硬性/规格修复：
  - 删除 SPEC §8.2“待办文件始终与最终配置文件同目录”的过期表述。
  - SPEC §6.2 补 `Command::CreateNewInvite` 及对应 serde JSON 形态（`{"type":"create_new_invite"}`）。
  - 新地址分配要求“已连接控制流 + 至少收到并合并一次 roster”；只有控制连接、尚未收到 roster 时拒绝分配；初始 `.1` 无 peer 仍可直接邀请第一个成员。
  - peer 上限改用 `ConfigError::TooManyPeers(occupied)`（稳定配置类，退出码 2），不再报 internal。
  - `invite <IP>` 只接受已有配置 peer 或当前会话预留地址；未配置的显式地址返回 `ConfigError::PeerNotConfigured`（退出码 2），新成员必须用裸 `invite`，不能静默预占任意同子网地址。
  - legacy INVITE 仅解码兼容；`join` 要求本机配置地址等于旧的“对方 IP `+1`（`.254` 时 `-1`）”推导值，匹配才继续，不匹配返回可操作错误，不自动改地址。
- CLI 修复：
  - 比较码确认结果显式化；只有接受且连接成功才打印“地址簿已从 INVITE 导入”，拒绝不再误报。
  - 地址不匹配提示改为“退出正在运行的引擎 → `config set-address` → 重新启动”，并说明运行中的引擎不热加载配置；actor 与 CLI 共用同一文案。
  - 移除 `pair_create` 未使用参数；末段地址格式化与不匹配文案集中到 `net-core::pairing`，并移除 `WireAddress` 的薄包装。
- 文档/票据：SPEC §8.1/§9.1/§11/§12.1/§16、README、票 028（一次粘贴、`blocks: [015]`）同步；票 027/028 增补审查备注，票状态未变。
- 自动化（Linux x86_64，先 `source env.sh`）：
  - `cargo fmt --all -- --check` → 退出码 0，无输出。
  - `cargo clippy --workspace --all-targets -- -D warnings` → 退出码 0。
  - `cargo test --workspace` → 退出码 0，唯一用例 **333**（net-core 单元 239、net-cli 单元 71、`config_check` 4、`config_commands` 12、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 3），0 failed / 0 ignored。`cleanup`/`run_dry_run`/`netns_e2e` 经 `unshare -Urn` 重入，日志中同一用例出现外层/内层两行 `test result`，不是额外用例。新增覆盖：控制流无 roster 拒绝且收到 roster 后可分配；显式未配置地址拒绝；peer 上限为配置类错误；legacy join 匹配/不匹配；集中文案与确认结果。
- 已知限制（本轮不伪造修复）：
  - 附着引擎（非本次交互进程拉起）在配对提示处 Ctrl+C 时，CLI 直接退出且不发送 `CancelPairing`；临时预留最多保留到 120 s 步骤超时，不是立即释放。由本次交互拉起的引擎仍走 SIGTERM 正常清理。
  - 新 CLI 的裸 `invite` 使用 `CreateNewInvite`，旧引擎不认识；升级后必须先停止旧引擎再启动新引擎，不承诺跨版本互通。
- 真实双机/三机与真实 NAT 仍未验证，归票 015；本轮不创建 tag、不发布 Release。

## 2026-12-02：票 028 本地验证（rc.5 分支，不发布）

- 基线：`feat/rc5-config-address` @ `4fe4cf8`（含票 025/026/027）；验证分支 `feat/028-local-verify`。未创建 tag、未发布 GitHub Release、未下载或修改 Release 资产。
- 本地构建（先 `source /home/jrlc/workspace/github_projects/P2P-Proj/env.sh`）：
  - `cargo build --locked --release` → 退出码 0，`Finished release profile [optimized] target(s) in 12.15s`。
  - 产物为共享 `CARGO_TARGET_DIR` 下的 `release/p2p-net`（本机 `CARGO_TARGET_DIR=<workspace>/.tmp/cargo-target`）；`--version` 输出 `p2p-net 0.1.0`。
- 自动化（同一工作树）：
  - `cargo fmt --all -- --check` → 退出码 0，无输出。
  - `cargo clippy --workspace --all-targets -- -D warnings` → 退出码 0，`Finished dev profile ... in 4.16s`。
  - `cargo test --workspace` → 退出码 0，**328 个唯一用例，0 failed / 0 ignored**：net-core 单元 234、net-cli 单元 71、`config_check` 4、`config_commands` 12、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 3、doc-tests 0。`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 会经 `unshare -Urn` 重入，日志中同一用例出现外层/内层两行 `test result`，不是额外用例。
  - `netns_e2e` 的超大包子断言仍按既有原因 SKIP（内核分片/拒绝，由 003 组件测试覆盖），不计为通过。
- 手工单机验证（同一台 Linux 5.4 x86_64，使用上述本地 release 产物）：
  - `config init --config DIR`：已存在目录（有/无尾斜杠）均写入 `DIR/config.toml`，打印 `配置目录: … → 配置文件: …`；配置文件 0600、新建目录 0700；目录内只有 `config.toml`，没有 `pending-*`。
  - 目录内已有 `config.toml` 时 `config init` 退出码 2 并拒绝覆盖，原内容不变。
  - `config init --address 10.77.0.2` 写入加入方 `.2` 与空 peer 表；`--address 10.77.0.1`、`10.77.0.0`、`10.77.0.255`、`10.88.0.2`、`10.77.1.2` 全部退出码 2 且不写文件。
  - `config set-address` 在 peer 表为空时修改成功；非法地址退出码 2；手工加入一个 `[[peers]]` 后拒绝修改（退出码 2）。
  - 三个独立 XDG 配置目录：A `.1`（角色 1）、B `.2`（`config init --address`）、C `.3`（交互角色 2）；各自 `config path/show/check` 正常，目录内仅 `config.toml`，无 `pending-*`；C 在空 peer 表时 `config set-address 10.77.0.4` 成功。
  - 迁移：只复制 `config.toml` 到新目录，`config path/check/show --config NEWDIR/` 均正常，无需其他文件。
  - `config path`、`config show`、非 root 交互启动头与真实 `sudo` 启动头均不再出现“待办”。
  - 用户命名空间模拟（`unshare -Urn --map-root-user`，非真实 sudo）：启动直接进入菜单、不自动生成 INVITE；`invite` 分配 `.2`，回车取消后再次 `invite` 仍分配 `.2`；`peers` 显示“没有已持久化 peer”，`config.toml` 无 `[[peers]]`，退出后引擎停止。
  - 真实 `sudo`（单机、显式临时 `--config`）：无运行中引擎时启动并直接进入菜单；`invite` 分配 `.2`，取消后不写 peer；`quit` 停止本次引擎；退出后 `p2pnet0`、`10.77.0.0/24` 路由、控制 socket 与进程均无残留。
  - 真实 `sudo` 且无调用者配置：只打印“未找到调用者配置。请先以普通用户运行 `p2p-net config init`…”并退出码 0；未创建 `~/.config/p2p-net/config.toml`、`/etc/p2p-net` 或 root 配置，未启动引擎。
- **结论边界**：以上全部是**单机、单进程 namespace/loopback 或本机真实 sudo**证据，不证明真实多机。真实两台/三台独立 Linux、真实 LAN/NAT/CGNAT/对称 NAT、防火墙 `NoDirectPath`、拔网/切网重连与跨平台仍未验证，归票 015 手工执行；不得用本节或 CI/netns 结果替代。票 027 的取消/超时/并发回收与介绍配对延迟提交仍由自动化测试覆盖，本轮未改代码；介绍配对“信任介绍人”的既有安全边界不变。
- 发布：本轮不创建 tag、不发布 GitHub Release、不修改或下载 Release 资产。下方 §1–§7 仍为 rc.4 发布时的基线与证据快照。

## 2026-12-02：票 027 邀请地址生命周期（rc.5 分支）

- 背景：票 026 已把配对成功作为持久化提交点，但地址分配仍由 CLI 基于状态快照执行，两个并发裸 `invite` 可能都拿到 `.2`；也没有会话级预留表。票 027 收紧地址生命周期与并发行为。
- 实现：
  - actor 新增仅在内存中的临时预留表；邀请创建时预留地址，INVITE roster 携带该地址，但不写配置。
  - 裸 `invite` 改为 `Command::CreateNewInvite`，由 actor 在单写路径内同时基于配置地址簿与活动预留分配；CLI 不再自行分配。两个并发邀请得到不同地址（如 `.2`/`.3`）。
  - 取消、拒绝、超时、Ctrl+C/引擎停止与进程退出都会释放预留；只有配对确认并成功写回配置后才转为持久化 peer 并广播 roster。写回失败会保留占用以免地址被重复分配。
  - `status`/`peers` 新增“待确认邀请占用地址（未持久化）”分区，与已持久化 peer 分开。
  - 同一 peer 的重复邀请复用同一预留；`invite <IP>` 对已有 peer 使用原地址，不新增分配。
  - 介绍配对改为：`PairOffer` 通过时只做只读合并校验，连接成功后才合并/持久化 roster 并广播；失败/超时/拒绝不留下孤儿 peer 或预留。目标端在成功前允许来自在途介绍创建方的控制消息。
  - 地址耗尽与 peer 上限仍显式报错。
- 文档：更新 SPEC §8.1/§9.6.3/§9.7/§11.4/§12.1/§16 与 README；移除 STATUS 中“迁移时连同 `pending-*` 一起移动”的旧表述。
- 自动化证据（本分支，Linux x86_64）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全部通过；唯一用例 **328**（net-core 单元 234、net-cli 单元 71、`config_check` 4、`config_commands` 12、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 3），0 failed / 0 ignored。新增覆盖：并发裸邀请分配 `.2/.3`、取消/超时/重启回收、确认后持久化并分配 `.3`、重复邀请复用一个预留、地址耗尽与 peer 上限、roster 合并清除已持久化预留、介绍失败无孤儿、介绍成功后才持久化未知 roster 成员。
- 状态：实现位于 `feat/027-address-lifetime` 分支，尚未推送/合并；`netns_e2e` 超大包子断言仍按既有原因 SKIP。真实双机/三机与真实 NAT 仍归票 015。

## 2026-12-02：v0.1.0-rc.4 发布准备

- 背景：rc.3 实测时加入方在尚未取得 INVITE 时看到粘贴提示，误以为流程卡死；同时需要把配置迁移到非 XDG 目录。
- 变更（票 023）：
  - 全局 `--config PATH`：无子命令交互、`config init/path/show/check`、`run`、`doctor` 均可显式指定配置；`sudo p2p-net --config PATH` 可用。
  - `config init` 加入前提示“创建方先运行 `sudo p2p-net` 生成 INVITE，未取得按 Ctrl+C”；创建方成功后提示生成 INVITE；`config path` 提示迁移时只需移动 `config.toml`。
  - 默认仍为 `$XDG_CONFIG_HOME/p2p-net/config.toml`（未设置时 `~/.config/p2p-net/`）；不恢复 `/etc`。
- 本地验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（302 唯一用例）、`cargo build --locked --release --workspace` 通过；手工验证 `--config` 前置/后置、`config init/path/show/check`、待办同目录。
- 发布结果：`main` @ `782422a`，tag `v0.1.0-rc.4`；GitHub Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.4>。资产已下载并 `sha256sum -c SHA256SUMS` 全部 OK；musl 直接运行 `--version` 输出 `p2p-net 0.1.0`、`--help` 正常；gnu 在本地旧 glibc 上按预期报 `GLIBC_2.38` 缺失。SHA256：musl `7f5ce818f289c71b39e5f90977a8e67d5eaf706056cbddbe033008c4a1ec6bf6`，gnu `a9dc23b107bdd0dad5fc17cef213d917531f5b4689ceaf05ed4b54bbbae8a725`。
- 真实双机/三机与真实 NAT 仍未验证，归票 015。

## 2026-12-02：v0.1.0-rc.3 发布

- 发布基线：`main` @ `d4b52d8`（tag `v0.1.0-rc.3`）。票 017–021 与 rc.3 审查修复均已合入。
- 已合入能力：
  - **配置先行**：普通用户先运行 `p2p-net config init`（唯一角色选择点），再运行 `sudo p2p-net` 启动引擎；无调用者配置的 `sudo p2p-net` 只打印引导，不写 root 或 `/etc` 配置；创建/加入待办只在引擎可达且首次动作成功后消费一次。
  - **单层交互**：`config init` 选择创建/加入后直接生成配置与一次性待办；`sudo p2p-net` 首次启动直接进入 INVITE 或 REPLY/比较码流程，不再二次选择；命令式菜单启动时打印一次。
  - **配置免 root / XDG**：`config init/path/show` 写 `$XDG_CONFIG_HOME/p2p-net/`（默认 `~/.config/p2p-net/`）；`sudo` 通过 `SUDO_UID` 读取调用者 home 的 `~/.config/p2p-net/config.toml`；不存在 `/etc/p2p-net` 默认路径；root 只用于启动引擎/创建 TUN。
  - **顺序地址**：邀请方从持久地址簿分配 `.2/.3/.4…`，离线保留、永不复用，INVITE 携带 `assigned_ip` 与 `roster`；`.1` 固定为创建方，`.2`–`.254` 共 253 个可加入地址，地址簿含自身最多 254 个；目标 2–5 台，硬上限 8 个 peer；INVITE v2 与 legacy 兼容。
  - **peer 介绍**：A-B、A-C 直连后，A 通过已认证 QUIC 控制流把 C 介绍给 B，B-C 自动直连；A 只单跳转发配对信令，不转发数据。介绍配对自动确认、信任介绍人；首次手工配对仍须人工核对比较码。
  - **rc.3 审查修复**（`5378543`/`1bd6c66`/`c4238f7`/`75d04bc`/`ef1448f`/`baa980e`）：待办成功后才清理；配置写回只替换 `[[peers]]` 并保留文件段；介绍步骤超时清理与重试、roster 合并、控制通道有界/并发/读超时；介绍事件补 `session_id`；删除恒 0 的 `data_relayed`。
- 自动化证据（2026-12-02，Linux 5.4 x86_64，先 `source env.sh`）：
  - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --locked --release --workspace` 均通过。
  - 唯一用例 299 个（net-core 单元 215、net-cli 单元 65、`config_check` 4、`config_commands` 8、`cleanup`/`run_dry_run`/`netns_e2e`/`tun_kernel` 各 1、`quic_loopback` 3），0 failed / 0 ignored。
  - 三节点 actor 模拟：A-B、A-C 手工配对后 B 经 A 自动介绍与 C 直连；A 的数据面收发计数为 0，断开 A 后 B-C 仍直连。
  - 真实 SDK 三节点 QUIC loopback：已认证控制流与 DATAGRAM 数据面共存，B-C 独立直连。
- `netns_e2e` 的超大包子断言仍按既有原因 SKIP（内核分片/拒绝，由 003 组件测试覆盖），不计为通过。
- 已知风险：
  - **信任介绍人**：介绍配对可被介绍人冒充或替换成员；只应在自己控制的介绍人网络中使用。
  - `send_control` 在 actor 内等待发送，慢链路或对端不读时可能阻塞该 actor 的其他事件。
  - 控制通道的压力/洪泛尚无基准测试，仅有队列上限与并发上限的组件测试。
  - 真实 NAT、真实三机介绍建链、断开介绍人后的数据可用性仍未验证，归票 015。
- 发布结果（2026-12-02）：
  - tag `v0.1.0-rc.3` 指向 `d4b52d8`，已推送；GitHub Release（prerelease）：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.3>
  - CI main run `46810508343`、tag CI run `46810535525`、Release run `46810535528` 均成功。
  - 资产已下载并 `sha256sum -c SHA256SUMS` 全部 OK；musl 产物直接运行 `--version` 输出 `p2p-net 0.1.0`，`--help` 正常；gnu 在本地旧 glibc 上按预期报 `GLIBC_2.38` 缺失，旧主机请用 musl。SHA256：musl `38169ff3622401f6b96f3a350fe291c9efbbdd7bd66163d799f72627e8291a8f`，gnu `4db65550c35609ba94b2404f0456dafacef05c6e6bae72f78c38917e4830b372`。
  - 票 022 已关闭；真实双机/三机与真实 NAT 仍由票 015 手工验收，本文不把自动化证据扩写为真实 Gate。

## 2026-12-02：v0.1.0-rc.2 发布准备

- 交互式 UX（票 010–013）：无子命令 `p2p-net` 进入中文交互菜单；已可达引擎则附着，否则在 root 下启动 `p2p-net run --config` 子进程；菜单动作失败打印 `错误: …` 并继续，不再因一次无效 INVITE/REPLY 退出会话或停止引擎；`q`/SIGINT/SIGTERM 只对本次拉起的引擎发送 SIGTERM 并走清理路径。
- 零手写配置（票 013）：`net-core::config_init` 提供 `InitRole`、创建方默认配置与从 INVITE 推导加入方地址；`net-cli` 只负责映射输入与落盘（文件 0600、新建目录 0700、保存后重新校验）。加入方 INVITE 只在本次运行内存中保留，不落盘（SPEC §9.1）。
- 运行时目录回退（票 010/012）：非空 `$XDG_RUNTIME_DIR` → root 的 `/run` → 已存在且属于当前用户的 `/run/user/<uid>` → `$TMPDIR`（或 `/tmp`）下的 `p2p-net-<uid>`；已存在目录须属于当前 euid；socket 0600、目录 0700；`run`/`pair`/`status`/`disconnect`/`doctor` 共用。
- 中文人类输出（票 011）：状态中文名集中在 `net-cli/src/labels.rs`，`net-core` 只保留 `as_str()` 与稳定的 serde 字段。
- 服务管理器 unit 已由票 016 完全移除，v0.1 默认按需运行；README/docs/crates 中不再保留相关文档或打包内容。
- 发布 tag：`v0.1.0-rc.2`（prerelease）；Release 工作流成功，资产为 `p2p-net-v0.1.0-rc.2-linux-x86_64-{musl,gnu}` + `SHA256SUMS`。发布页：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0-rc.2>
- 发布资产已下载复验：`sha256sum -c SHA256SUMS` 全部 OK；musl 静态产物直接运行 `--version` 输出 `p2p-net 0.1.0`；gnu 在本地旧 glibc 上按预期报 `GLIBC_2.38` 缺失，旧主机请用 musl。
- 本地复验（`main` `d7b54a5`）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（**187 唯一用例通过**）、`cargo build --locked --release --workspace` 全部通过。GitHub CI run `46794682072`、Release run `46794828613` 均成功。
- 仍未验证：真实两台 Linux 的 v0.1 Gate（SPEC §12.2）未执行；交互式两机创建/加入端到端流程归票 015，仍为未验证项。

## 2026-12-02：v0.1.0-rc.1 发布准备（SDK 已发布，CI/Release 接入）

- `p2p-sdk` 依赖从本地 `file://` URL 切换为 `https://github.com/juezhong/p2p-sdk` + `rev = e2f5cfb…`，`Cargo.lock` 已同步；干净 checkout 不再需要本地 SDK 检出。SDK 的 ADR-0004 已合入其 `main`，GitHub CI 全绿。
- 新增 `.github/workflows/build-binaries.yml`（Linux x86_64 gnu + musl）和 `.github/workflows/release.yml`（`v*` tag 发布、生成 SHA256SUMS）；`ci.yml` 继续跑 fmt/clippy/test。产物命名见 `docs/ARTIFACTS.md`。
- 发布 tag：`v0.1.0-rc.1`，GitHub Release 标记为 prerelease。
- 发布资产已下载复验：SHA256 全部匹配；`linux-x86_64-musl` 在旧 glibc 主机上可直接运行 `--version`。`linux-x86_64-gnu` 在 Ubuntu 24.04 构建，要求 `glibc ≥ 2.38`，旧主机请用 musl。
- 本地复验（2026-12-02，Linux x86_64，从 GitHub rev 构建）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（**150 passed / 0 failed / 0 ignored**）、`cargo build --locked --release --workspace` 全部通过。`netns_e2e` 真实执行；超大包子断言仍按原记录 SKIP。
- **仍未验证**：真实两台 Linux（LAN/NAT/CGNAT/对称 NAT）、真实防火墙下的 `NoDirectPath`、拔网/切网重连。Release 产物只证明可构建、可启动，不证明真实网络可用。

## 1. 基线与结论

| 项 | 值 |
| --- | --- |
| 分支 | `main` @ `5d2756f`（rc.5 已发布；发布后文档提交在其后） |
| 验收基线 tip | tag `v0.1.0-rc.5`（指向 `5d2756f`）；上一发布 tag `v0.1.0-rc.4`（指向 `782422a`） |
| 阶段 | **rc.5 预编译产物已发布（prerelease）；真实多机 Gate 未执行。** |
| 验证环境 | Linux 5.4.0-150-generic x86_64；rustc 1.100.0；cargo 1.100.0；GitHub Actions `ubuntu-latest`（CI/Release） |
| SDK | `p2p-sdk` **0.2.0** @ `e2f5cfb`，GitHub（`https://github.com/juezhong/p2p-sdk`） |

`Cargo.toml` 现使用 `https://github.com/juezhong/p2p-sdk` + 固定 `rev`（`e2f5cfb30d79e61e9d18c188b45fa699529bf6da`），`Cargo.lock` 锁定同一 rev，干净 checkout 可直接构建。之所以不用 `path` 依赖：`cargo fmt --all` 会格式化本地 path 依赖并改写 SDK 检出，而 git 源与发布形态一致（该问题在验收时发现并修复，见 `3dbae44`；URL 切换见 2026-12-02 记录）。

**结论边界**：自动化测试只在单机 namespace/loopback 内证明数据面与生命周期；它不证明真实双机、真实 NAT、跨平台或生产权限模型。本文件未把任何 skip 或 namespace 结果写成真实双机成功。

## 2. 已实现能力

- **TUN 生命周期**（`crates/net-core/src/tun.rs`）：Linux `tun` 0.7，创建/地址/MTU/子网路由校验，`into_split` 读写半边；Drop 与进程退出清理，路由冲突显式报错；`preflight` 与 `CAP_NET_ADMIN` 检测。
- **QUIC DATAGRAM 链路**（`crates/net-core/src/sdk_link.rs`）：基于 `p2p-sdk` 0.2.0 的已认证连接，`max_datagram_size()` 契约检查，`TransportTuning` 仅覆盖 DATAGRAM 缓冲；SDK 状态映射到 `LinkState`。
- **手工配对**（`crates/net-core/src/pairing.rs`）：INVITE/REPLY 信封编解码、比较码、虚拟 IP 与 peer 匹配校验、稳定错误分类；v0.1 不持久化身份/信任。
- **数据面**（`crates/net-core/src/engine.rs`、`packet.rs`）：每 peer 任务、IPv4 解析与目的路由、每 peer 256 包队列（第 257 包丢最旧）、链式 MTU = min(配置 MTU, DATAGRAM 上限) 且不低于 576、DF 包超 MTU 时回送 ICMPv4 frag-needed、坏包/超限统计；票 046 起未知地址、已知但离线 peer 与入口畸形包分别计数。
- **失败语义与重连缓冲**：50 ms 重连窗口、截止后丢弃并计入每 peer `drop_reconnecting`、generation 变化重置统计；`drop_reconnecting` 是本地重连策略而非链路质量，`sent_*` 只表示交给链路；`MtuTooSmall`/`DatagramUnsupported` 将 peer 置 `Failed`；TUN 读写致命错误退出 `run`。
- **CLI 与控制 socket**（`crates/net-cli/src/`、`crates/net-core/src/control.rs`）：子命令 `run/pair/peers/status/disconnect/doctor/config`；无子命令时进入交互模式。前台 `run` 提供本地控制 socket（0600），JSON Lines 协议、64 KiB 上限、坏 JSON 不致命、陈旧 socket 替换。
- **交互模式（票 012）**：中文菜单驱动同一 `run` + 控制 socket 流程；引擎可达则附着，否则在 root 下启动 `p2p-net run --config` 子进程，并把其 stdout/stderr 追加到 `<runtime>/p2p-net/interactive.log`（0600）；菜单动作失败打印 `错误: …` 后继续，只有启动失败或 stdin 失败才退出；`q`/SIGINT/SIGTERM 只停止本次拉起的引擎。
- **零手写配置（票 013）**：`net-core::config_init` 提供 `InitRole`、创建方默认配置、从 INVITE 推导加入方地址与创建方/加入方配置生成；`net-cli` 只负责角色映射与落盘。生成文件 0600、新建目录 0700，保存后重新校验；加入方 INVITE 仅驻留内存，不落盘（SPEC §9.1）。
- **运行时目录回退（票 010/012）**：非空 `$XDG_RUNTIME_DIR` → root 的 `/run` → 已存在且属于当前用户的 `/run/user/<uid>` → `$TMPDIR`（或 `/tmp`）下的 `p2p-net-<uid>`；已存在候选目录须属于当前 euid；socket 0600、目录 0700；`run`/`pair`/`status`/`disconnect`/`doctor` 共用。
- **中文人类输出（票 011）**：状态中文名集中在 `net-cli/src/labels.rs`；`net-core` 只暴露 `as_str()` 与稳定 serde 字段，JSON 输出未改变。
- **按需生命周期（票 016）**：服务管理器 unit 已完全移除；TUN、路由与控制 socket 只在进程运行期间存在，退出时走同一清理路径。
- **doctor 与日志**：`doctor` 检查 TUN、`CapEff`、同名接口、配置、控制 socket 与 DATAGRAM；tracing 结构化日志默认脱敏 IPv4/端口/配对文本。正常 UDP demux 拆除产生的已知 `ERROR I/O error: UDP demultiplexer shut down` 在日志层被过滤（票 048）；真实 TUN/传输错误仍按原级别输出。

## 3. 自动化证据（本次真实执行）

所有命令均在本仓库工作树、上述基线 tip 上执行。

### 3.1 静态检查与构建

| 命令 | 退出码 | 输出要点 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | 0 | 无输出 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | `Finished dev profile ... in 0.11s`（缓存命中）；无 rustc/clippy 警告。仅有 `p2p-sdk` 清单的 cargo lint `missing [lints] to inherit [workspace.lints]`（依赖包 manifest 警告，非本 workspace 代码警告） |
| `cargo test --workspace` | 0 | 共 **187 passed / 0 failed / 0 ignored**（按唯一用例计，逐二进制见下表） |
| `cargo build --locked --release --workspace` | 0 | `Finished release profile [optimized] ... in 49.90s`；产物 `target/release/p2p-net` |

### 3.2 测试逐二进制计数

| 测试二进制 | passed | 说明 |
| --- | --- | --- |
| `net-cli` 单元（`src/main.rs`） | 41 | CLI 解析、交互菜单/配置路径与权限、错误继续、doctor、脱敏、状态 JSON 稳定性 |
| `tests/cleanup.rs` | 1 | userns 内启动真实二进制；SIGINT 与 SIGKILL 清理 |
| `tests/config_check.rs` | 4 | 缺文件/坏配置/合法配置/XDG 默认路径 |
| `tests/run_dry_run.rs` | 1 | userns 内 `run --dry-run` |
| `net-core` 单元（`src/lib.rs`） | 137 | 配置与首次运行生成、状态机、队列、MTU/ICMP、重连、控制 socket、配对、脱敏 |
| `tests/netns_e2e.rs` | 1 | 双 netns + veth + 双 TUN + 真实 SDK |
| `tests/quic_loopback.rs` | 1 | 真实 SDK loopback 配对 + 双向 DATAGRAM |
| `tests/tun_kernel.rs` | 1 | userns 内真实 TUN 生命周期 |
| doc-tests `net-core` | 0 | 无文档测试 |
| **合计** | **187** | **0 failed / 0 ignored** |

说明：`cleanup`、`run_dry_run`、`netns_e2e`、`tun_kernel` 会通过 `unshare -Urn --map-root-user` 重入自身，因此日志中同一用例的 `test result` 行会出现“外层 + 内层”两次；这是同一测试的重入，不是额外测试，上表按唯一用例计数。

### 3.3 集成测试证明了什么

- `netns_e2e`（真实执行，未 skip）：两个 PID 保活的 netns 经 veth 连接；节点 A/B 创建真实 TUN，交换 `p2pnet1` 配对信封，**真实 SDK 握手/认证**后经 DATAGRAM 传输。日志证据：`real SDK pairing over veth ok; comparison codes match (678572); TCP echo ok; UDP reply ok`，`ICMP ping 10.77.0.2 across the tunnel: ok`。节点退出后父进程断言两个 netns 内 TUN 与 `10.77.0.0/24` 路由均消失。
- `quic_loopback`（真实执行）：真实 `p2p-sdk` 在 `127.0.0.1:0` + 空 STUN 完成 INVITE/REPLY、比较码一致、确认、双端并发建链；两个 `QuicDatagramLink` 双向收发 DATAGRAM，并断言 `max_packet_size() >= 576`。
- `tun_kernel`（真实执行）：userns 内创建真实 TUN，断言名称/MTU/地址/直连路由与 UDP↔TUN 双向收发，Drop 后接口与路由消失。
- `cleanup`（真实执行）：userns 内启动真实 `p2p-net run`；`SIGINT` 走 RAII 清理（路由/socket/接口），`SIGKILL` 后内核回收接口与路由。两者均断言无残留。
- `run_dry_run`、`config_check`：真实执行；`run --dry-run` 只做配置与 preflight，不创建 TUN/socket。

## 4. 显式 SKIP（不得当作通过）

本次测试运行中 **没有测试被 ignore**；唯一 skip 是 `netns_e2e` 的一个子断言：

```text
netns e2e: oversize sub-assertion SKIPPED: skipped:not reproducible through the kernel; covered by the 003 component test
netns e2e: oversize observation A[... server_received=2000B] B[... client_sent=2000B]
```

原因：内核会在数据面之前分片或拒绝超大包，netns 路径无法稳定观测本项目的超大包处理；该行为由 003 的组件测试（DF/非 DF、超有效 MTU、ICMP frag-needed、无黑洞）覆盖。该子断言**不是 pass**。

环境驱动的 skip（`unshare`/`ip`/`nsenter`/`/dev/net/tun` 缺失或禁止非特权 user namespace）在测试中会打印 `SKIP ...` 并说明原因；本次环境全部满足，未触发。若在 CI 或受限宿主机运行，请以 `--nocapture` 检查这些 SKIP。

## 5. 未验证项

以下项目**没有**被本次自动化或任何单机测试证明：

- 真实两台独立 Linux x86_64 机器经真实网络配对（LAN）。
- 至少一种真实 NAT（家用路由）场景；CGNAT、对称 NAT 的可达性。
- 防火墙阻断直连时 `NoDirectPath` 的真实触发形态（API 行为有测试覆盖，真实网络未实测）。
- 跨平台 CI；GitHub Actions 上的 userns/netns 可用性。
- 路径 MTU 与 `max_datagram_size()` 的真实分布（MTU 1160 对 DATAGRAM 上限余量很小）。
- SDK `UdpOwner` 单收包循环的吞吐/CPU/pps；大流量 TCP 表现。
- 3–8 节点 full mesh 的配对成本、并发稳定性与体验。
- 交互式两机首次配置、菜单 `invite`/`join`（加入方粘贴一次 INVITE）与比较码确认的端到端流程（票 015）。
- Android/macOS/Windows 平台；真实宿主 `rp_filter`、默认路由/DNS 不受影响的行为。
- 真实双机拔网/切网后的重连与失败分类（单机状态机与缓冲有测试，真实网络未实测）。

## 6. 发布阻塞

1. ~~SDK 未发布~~：已推送并合入 `p2p-sdk` `main`（`e2f5cfb`），其 GitHub CI 全绿。
2. ~~CI 无法运行~~：依赖已改为 GitHub URL + 固定 `rev`，干净 checkout 可构建。
3. ~~代码分支未推送~~：`feat/v0.1-implementation` 已合并到 `main`，tag `v0.1.0-rc.1` 通过 GitHub Actions 发布；rc.2 已在 `main` `d7b54a5` 上以 tag `v0.1.0-rc.2` 发布并通过 CI/Release。
4. **v0.1 Gate 未闭环**：SPEC §1.2/§12.2 的真实双机手工项尚未执行（见下节）。

## 7. 手工验收清单（SPEC §12.2，均未勾选）

两台独立 Linux x86_64。先各自运行 `p2p-net config init`（邀请方选 1；加入方选 2 并输入邀请方分配的地址；也可手写 `config.toml`），再以 `sudo p2p-net` 启动菜单。以下命令在 `p2p-net` 已安装、`run`（以 root/`sudo` 启动）正在运行的前提下执行；TUN、路由与控制 socket 在退出后自动清理。

- [ ] **1. LAN 直连**：在 A/B 上 `p2p-net doctor`；在菜单用 `invite` 生成 INVITE、`join` 粘贴一次 INVITE、邀请方粘贴 REPLY 并核对比较码（脚本可用 `pair --create/--join/--reply/--confirm`）；`ping -c 4 10.77.0.2`；`iperf3 -s` / `iperf3 -c 10.77.0.2`；UDP：`iperf3 -s -u` / `iperf3 -c 10.77.0.2 -u -b 50M`；记录 `p2p-net status --json`。
- [ ] **2. NAT**：两台机器分别位于家用路由 NAT 后，重复第 1 步；记录脱敏日志与 `doctor` 输出。
- [ ] **3. 无直连路径**：在路由/主机防火墙临时丢弃两端之间全部 UDP（例如 `nft add rule inet filter output udp drop`）；重新配对/连接，确认 `p2p-net status --json` 或 `peers` 显示失败类别 `NoDirectPath`（退出码 4），且无任何中继回退；测试后删除规则。
- [ ] **4. 拔网/切网重连**：连接成功后 `sudo ip link set <physical> down`，确认进入 `Reconnecting`；恢复后确认回到 `Connected` 且 `session_generation` 递增；无法恢复时确认 `Failed` 而非静默黑洞。
- [ ] **5. 超大包**：`ping -c 1 -s 1400 -M do 10.77.0.2`（有效 MTU 1160），确认不崩溃、不黑洞；本机子网内 DF 包应得到 ICMP frag-needed，并核对 `status` 的丢包/错误计数。
- [ ] **6. 路由/DNS 与残留**：验收前后对比 `ip route`、`ip -6 route`、`cat /etc/resolv.conf`；确认默认路由与 DNS 未变；正常退出、`SIGINT`、`SIGKILL` 三种方式结束后，`ip link show p2pnet0` 与 `ip route show 10.77.0.0/24` 均无残留，控制 socket 已删除。
- [ ] **7. 3 节点 full mesh（建议）**：三台机器两两配对成功后互相 `ping` 与 TCP/UDP 测试；记录配对成本与稳定性。

记录格式：日期、内核版本、网络类型、命令、脱敏日志、结果；完成后写回本节并勾选。

## 8. 实现票

| 票 | 里程碑 | 范围 | 状态 |
| --- | --- | --- | --- |
| [001](../issues/001-workspace-skeleton.md) | M0 | workspace、配置/错误模型、SDK path 依赖 | closed |
| [002](../issues/002-linux-tun.md) | M1 | Linux TUN 生命周期 | closed |
| [003](../issues/003-packet-link-engine.md) | M1 | MockLink、IPv4、数据面引擎 | closed |
| [004](../issues/004-netns-e2e.md) | M2 | 双 netns + veth + 双 TUN 端到端 | closed |
| [005](../issues/005-quic-link-pairing.md) | M2 | QUIC DATAGRAM 链路与手工配对 | closed |
| [006](../issues/006-cli-run-pair-status.md) | M2 | `run/pair/status` 与控制 socket | closed |
| [007](../issues/007-failure-mtu-reconnect.md) | M3 | 失败语义、MTU/ICMP、重连缓冲、清理 | closed |
| [008](../issues/008-cli-complete-packaging.md) | M4 | CLI 补全、doctor/日志脱敏 | closed |
| [009](../issues/009-acceptance-status.md) | Gate | 验收、状态与交接 | closed |
| [010](../issues/010-runtime-dir-fallback.md) | UX | 运行时目录回退 | closed |
| [011](../issues/011-chinese-cli-help.md) | UX | CLI 中文帮助与输出 | closed |
| [012](../issues/012-interactive-cli.md) | UX | 无子命令交互式 CLI | closed |
| [013](../issues/013-zero-handwritten-config.md) | UX | 零手写配置与自动虚拟 IP | closed |
| [014](../issues/014-release-rc2.md) | 发布 | rc.2 构建与发布 | closed |
| [015](../issues/015-real-two-machine-acceptance.md) | Gate | 真实多机手工验收（rc.5） | open（用户执行，blocked_by 029） |
| 016 | UX | 完全移除服务管理器交付 | closed |
| [017](../issues/017-spec-v01-introduction.md) | 规格 | 单层交互、XDG、顺序地址、介绍 | closed（`2d1bd69`） |
| [018](../issues/018-config-path-privilege.md) | UX | 配置路径与免 root | closed（`e4d402a`） |
| [019](../issues/019-interactive-single-layer.md) | UX | 单层交互与命令菜单 | closed（`451d650`） |
| [020](../issues/020-sequential-address-roster.md) | 多节点 | 顺序地址与地址簿 | closed（`1b29cd7`） |
| [021](../issues/021-peer-introduction.md) | 多节点 | 介绍与自动建链 | closed（`3408340`，审查修复 `c4238f7`/`75d04bc`） |
| [022](../issues/022-release-rc3.md) | 发布 | rc.3 构建与发布 | closed（tag `v0.1.0-rc.3`，Release run `46810535528`） |
| [023](../issues/023-explicit-config-path-and-join-guidance.md) | UX | 显式配置路径与加入提示 | closed（`000fc90`） |
| [024](../issues/024-release-rc4.md) | 发布 | rc.4 构建与发布 | closed（tag `v0.1.0-rc.4`） |
| 025 | 配置 | 配置路径支持目录 | closed（`02fcaf6`） |
| 026 | 多节点 | 移除 pending、邀请方连续分配、配对成功才持久化 | closed（`7679966`，审查修复 `c3d8f14`） |
| [027](../issues/027-invite-address-lifetime.md) | 地址生命周期 | 邀请地址临时预留、确认后持久化、介绍配对延迟提交 | closed（`4fe4cf8`，审查修复 `c3d8f14`） |
| [028](../issues/028-verify-local-no-release.md) | 验证 | 本地构建与单机流程验证（不发布） | closed（`28dfcf8`，审查修复 `c3d8f14`）；真实多机待 015 |
| [029](../issues/029-release-rc5.md) | 发布 | rc.5 构建与发布 | closed（tag `v0.1.0-rc.5`，run `46836404850`） |
| [030](../issues/030-config-init-input-and-guidance.md) | UX | 配置阶段短凭证与引导 | closed（`46f10f5`，审查修复 `e06ea03`） |
| [031](../issues/031-manual-pairing-timeout-and-reply.md) | 配对 | 取消应用层超时与 6 位码 | closed（`b3aeafc`，审查修复 `e06ea03`） |
| [032](../issues/032-pairing-persistence-and-control-consistency.md) | 一致性 | 持久化与控制面一致性 | closed（`0b27a82`，审查修复 `e06ea03`） |
| [033](../issues/033-address-reservation-ack-and-broadcast.md) | 地址 | 预留持久化、回执与广播 | closed（`f7a8322`，审查修复 `e06ea03`） |
| [034](../issues/034-invite-reuses-reservation-address.md) | 地址 | 连接阶段 invite 不再分配/推荐地址 | closed（`e798a9f`，审查修复 `8739420`） |
| [035](../issues/035-config-mode-reserve.md) | UX | config 模式离线预留与待广播 | closed（`8e8771a`，审查修复 `8739420`） |
| [036](../issues/036-reserve-cli-syntax-and-help.md) | UX | reserve 语法、帮助与严格分阶段文案 | closed（`c95d920`，审查修复 `8739420`） |
| [037](../issues/037-simplify-pairing-flow.md) | UX | 简化配对流程（4 步 + 向导） | closed（`a2d8b50`，审查修复 `8739420`） |
| [040](../issues/040-graceful-offline-notice.md) | 会话 | 优雅退出通告与对端自动关闭 | open（实现完成，待评审/合并；真实双机归 015） |

> 票 008 曾交付 `packaging/p2p-net.service`；该 unit 已按用户 2026-12-02 的决定由票 016 整体移除，v0.1 默认按需运行。

提交 SHA 见各票的 `## Resolution` 与 wayfinder tracker；本文件不编造 PR 链接。

## 9. 历史状态

- 2026-12-01 之前：规范完成、实现未开始；仓库只有文档与 LICENSE。该状态已被本文件取代。
- 2026-12-01：001–008 实现完成并合并；本文件记录 009 的验收结果。真实双机 Gate 仍待人工执行。
