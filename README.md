# p2p-net

安全 P2P 虚拟网络（L3 TUN / 游戏）

> **状态：v0.1.0 正式发布，仅支持 Linux x86_64；同 commit 的 v0.1.0-rc.11 prerelease 同步。** v0.1.0 新增约 30 秒的崩溃断链检测与 60 秒重连终止窗口（对端引擎重启后需重新配对）；rc.10 已完成重复退出自动离线、丢包计数与日志降噪。Android/Windows/macOS 未发布；真实 NAT、三机介绍与崩溃/重连真机时延仍待票 015。Release：<https://github.com/juezhong/p2p-net/releases/tag/v0.1.0>。实现依据见 [docs/SPEC.md](docs/SPEC.md)，任务图见 [issues/](issues/)，验收细节与未验证项见 [docs/STATUS.md](docs/STATUS.md)。上手顺序：[AGENTS.md](AGENTS.md) → [docs/WORKFLOW.md](docs/WORKFLOW.md) → [docs/STATUS.md](docs/STATUS.md) → [docs/SPEC.md](docs/SPEC.md)。

## 产品目标

在 Linux x86_64 上提供两节点（目标 2–5 台、硬上限 8 个 peer 的 full mesh）的三层虚拟私有网络：每台机器一个 L3 TUN 接口，虚拟 IPv4 包经 `p2p-sdk` 的已认证 QUIC 直连，用 **QUIC DATAGRAM** 传输。无中继、无 TURN/HTTP 代理、无中心数据节点、无信令服务器、无公网自动发现。首次成员关系由用户手工两两建立；已连接成员可通过已认证控制流介绍新成员，介绍人只单跳转发配对信令，不转发任何数据。

使用 Rust + Tokio，共享 [p2p-sdk](https://github.com/juezhong/p2p-sdk) 的 ICE、NAT/IPv4/IPv6、身份认证、Quinn/QUIC、诊断能力。所有业务数据直连、端到端加密，不经信令服务器中继。界面按版本交付：v0.1 CLI，v0.2 Android 自有 VpnService App，v0.3 桌面 TUI/GUI；三种桌面界面共享同一 `net-core`。

- 实现规格：[docs/SPEC.md](docs/SPEC.md)
- 高层结构与不变量：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 当前进度：[docs/STATUS.md](docs/STATUS.md)

## 配置先行快速开始（rc.5，无需手写配置）

采用**配置先行、配置与连接分离**：普通用户先运行 `p2p-net config init`（唯一的角色选择点），再运行 `sudo p2p-net` 启动引擎。`config init` 只登记本机地址与已知地址簿，不连接、不配对、不分配其他节点的地址；启动后直接进入命令菜单，用 `invite` / `join` 显式建立连接。无需手写 `virtual_ip`、`prefix_len`、`mtu` 或 peer 表。

先运行 `p2p-net config init`，在唯一的角色选择点选择：

```text
1) 邀请方：创建网络并邀请其他机器（本机 10.77.0.1）
2) 加入方：接受邀请（粘贴邀请方给你的入网凭证）
```

1. **邀请方（A，`.1`）**先启动、预留地址并生成短入网凭证：

   ```bash
   p2p-net config init     # 选择 1，写入 virtual_ip = 10.77.0.1，peer 表为空
   sudo p2p-net            # 启动引擎，直接进入命令菜单
   p2p-net> reserve        # 分配下一个地址（.2）、写 reservations.toml（Offered）并广播
   ```

   菜单只打印 `p2pjoin1:...` 短凭证和加入方步骤（`config init` → 选 2 → 粘贴）。把该凭证通过带外渠道发给加入方；不要发送连接阶段的 INVITE，也不需要让加入方抄写 IP。加入方回传 `p2pack1:...` 回执后，A 执行 `p2p-net reserve ack` 粘贴回执（写入 `Acknowledged` 并广播）；**引擎模式下确认成功后会直接打印该预留地址的连接 INVITE**（用“连接阶段”标题与配置阶段分隔，不重新分配地址），把它发给加入方即可，A 无需再单独执行 `invite`。菜单里的 `wizard`（邀请新成员）向导可把 `reserve` → 回执 → `reserve ack` → 连接 INVITE 串起来；多个活跃预留时必须显式选择。

   **初始 `.1` 且尚无 peer 时**，也可以在启动引擎前用普通用户的配置管理模式直接 `reserve` / `reserve ack`：生成凭证与写盘不需要 root，只把预留标记为待广播；随后启动引擎会补播。离线 `reserve ack` 无法生成连接 INVITE，启动引擎后运行 `invite <IP>` 获取。**已有 peer 后**（包括 `.1` 已邀请过成员）必须启动引擎、完成 roster 与预留快照同步后再 `reserve`，不能离线分配。

2. **加入方（B）**在 `config init` 粘贴短入网凭证，不需要知道或输入 IP；随后把打印的 `p2pack1:` 回执发回邀请方：

   ```bash
   p2p-net config init     # 选择 2，粘贴 p2pjoin1:...；得到本机地址、peer 表与 p2pack1: 回执
   ```

   连接阶段再启动引擎并粘贴邀请方在 `reserve ack` 后给出的连接 INVITE：

   ```bash
   sudo p2p-net            # 启动引擎，直接进入命令菜单
   p2p-net> join           # 粘贴一次连接阶段的 INVITE
   ```

   引擎始终使用 `config init` 写入的本机地址，并校验 INVITE 的地址簿包含邀请方与本机；通过后显示 REPLY，随后自动确认并连接（不显示、也不要求 6 位比较码）；**只有连接成功后**才把 INVITE 的地址簿导入并提示“地址簿已从 INVITE 导入”。地址不匹配时提示请邀请方使用同一预留地址重新生成 INVITE，不会建议改本机地址。

3. 邀请方对加入方的 REPLY 执行 `pair <预留地址> --reply`（交互菜单会提示粘贴 REPLY），等待没有超时，可直接回车取消。连接前会打印一行安全提示。**只有配对成功才写入 peer 表并广播完整地址簿**；配对取消/失败/进程退出不写配置，也不自动释放预留。`status`/`peers` 把“已持久化 peer”“本机半预留/半确认”“远程半预留/半确认”分开展示，并标注未上线/未持久化。若稍后需要重新生成 INVITE，仍可用 `invite <预留地址>` 或裸 `invite`（优先列出地址未处于活动会话的活跃半确认预留；没有可用预留时列出可新连接的已配置成员，并始终要求显式选择），只复用地址，不重新分配。

4. 任意已完成一次地址簿同步的节点都可以继续邀请：例如 B 与 A 连通后，B 也可用 `reserve` 给 C 分配下一个地址（`.3`）。`.1` 只是最初的网络创建者，不是常驻中心，也不转发数据。

5. 菜单命令：`status`、`peers`（含 `peers rename`）、`invite`、`join`、`wizard`、`reserve`、`disconnect`、`doctor`、`config`、`help`、`quit`。菜单只在启动时打印一次，提示符为 `p2p-net> `。`invite`/`disconnect` 的目标可用虚拟 IP 或本机唯一显示名。

**地址预留（`reserve`）与连接阶段 `invite` 的区别**：`reserve` 是配置阶段的短凭证/回执流程，写入 0600 的 `reservations.toml`（与 `config.toml` 同目录），`Offered`/`Acknowledged` 都只让分配器跳过该地址，不创建成员；`invite`/`join` 是连接阶段的 SDK INVITE/REPLY。预留在 owner 重启/下线后仍保留：owner 重启会重新广播，成员重启从文件恢复；取消只通过显式 `reserve cancel <IP>`（owner，写 `Released` 后广播）、删除配置/预留文件，或成员显式 `reserve forget <邀请方> <IP>`（需确认，仅本机）。**没有自动过期、租约或 120 秒回收。** 预留文件损坏时会报错并阻止新地址分配，直到修复或删除。并发同址冲突按 `(inviter_ip, nonce, epoch)` 确定性裁决，败方释放并提示加入方重新配置；广播不能解决网络分区。

**离线 config 模式（无引擎、无 root）**：只有初始 `.1` 且 `peers` 为空时，`reserve`/`reserve ack` 可以在配置管理模式离线完成；写入 `Offered`/`Acknowledged` 并标记待广播，**不广播**，生成凭证/写盘不需要 root。引擎启动或控制流连接后会补播并清除标记。其余节点（B/C…）以及已有 peer 的 `.1` 必须启动引擎、完成 roster 与预留快照同步后在线分配，否则会被拒绝并提示。这是把新增成员串行化到在线控制面的取舍：离线推断地址在分区下无法保证唯一，所以不用于已有成员的网络。

地址规则：邀请方从“持久 peer + 本地预留 + 远程预留”中取最大末位 `+1`，从 `.2` 开始，`.254` 为最后可加入地址，已持久化地址单调递增且永不复用离线地址；加入方不得自行推导地址。地址簿 = 本机 + 全部已知 peer（含离线成员）。`.1` 固定且永不复用。目标 2–5 台、硬上限 8 个 peer，可加入地址用尽后明确报错。已有 peer 的节点必须先连接到一个 peer 并收到其 roster、完成预留快照交换，才能分配新地址；只有控制连接但尚未收到 roster 时会拒绝分配。初始 `.1` 无 peer 时可直接邀请第一个成员。预留跨进程持久化，配对取消/拒绝/失败/引擎退出不释放；只有显式 `reserve cancel`/`reserve forget` 或删除配置/预留文件才释放。介绍配对同样只在成功后持久化 roster。旧版 INVITE 仅做解码兼容；`join` 时本机已配置地址必须等于旧规则推导值，不匹配会报错，不会自动修改本机地址。

重新配对已有成员时可执行裸 `invite`：优先列出地址未处于活动会话的本机活跃半确认预留；没有可用预留时才列出会话状态为 `Idle`/`Closed`/`Failed` 的已配置成员。**始终**编号列出（序号 + IP + 显示名 + 类型/状态）并要求显式选择，即使只有一个候选也不自动复用、不设默认；空行取消且不建会话。`Pairing`/`Connecting`/`Connected`/`Reconnecting` 的活动会话不在候选内，须先用裸 `disconnect` 从活动会话列表显式清理。也可用 `invite <已有IP>` 显式复用已有配置 peer 或当前活动预留地址；目标已有活动会话时返回 `AlreadyConnected` 并提示精确的 `disconnect` 命令，但不会自动断开。两种方式都复用原地址，不分配新地址。对未配置的地址（如地址簿只有 `.1`–`.3` 时输入 `.9`）会报配置类错误并提示新成员改用配置阶段 `reserve`。全部节点退出后，2、3 可在没有 1 的情况下互相 `invite <已有IP>` + `join` 重组原网络；1 返回后可和任一成员重新配对。

加入方也可用 `p2p-net config init --address 10.77.0.3` 非交互登记地址（仅地址与空 peer 表）；在尚未加入（peer 表为空）时可用 `p2p-net config set-address 10.77.0.3` 纠正地址。已有 peer 时拒绝修改。使用短入网凭证写入 peer 表后，地址以凭证为准。

配置写在用户自己的 XDG 目录：`$XDG_CONFIG_HOME/p2p-net/config.toml`（未设置时为 `~/.config/p2p-net/config.toml`）；`sudo p2p-net` 通过 `SUDO_UID` 读取调用者配置，不写 `/etc` 或 root 配置。文件 0600、新建目录 0700、属主为调用者。路径优先级为 `P2P_NET_CONFIG` > 显式 `--config` > sudo 调用者 XDG > 当前用户 XDG。

需要把配置放到别的目录（例如迁移）时，配置命令和交互模式都支持全局 `--config PATH`。`PATH` 可以是配置文件，也可以是目录：

```bash
# 指向目录：写入 /data/p2p-net/config.toml（目录不存在时按尾随 / 创建）
p2p-net config init --config /data/p2p-net/
p2p-net config path --config /data/p2p-net/
sudo p2p-net --config /data/p2p-net/

# 指向文件：行为与 rc.4 相同
p2p-net config init --config /data/p2p-net/config.toml
sudo p2p-net --config /data/p2p-net/config.toml
```

目录判定规则：基准路径已存在且是目录，或以 `/` 结尾（即使目录尚不存在），解析为 `<路径>/config.toml`；已存在的普通文件，或不存在但未以 `/` 结尾的路径，视为配置文件本身。已存在但既不是普通文件也不是目录的路径（FIFO、socket、设备等）会明确报“路径类型不支持”，不会落到“配置已存在”。目录内已有 `config.toml` 时仍拒绝静默覆盖。`config init` 打印最终配置文件绝对路径；发生目录规范化时额外打印一行 `配置目录: … → 配置文件: …`。

配置目录迁移**只需移动 `config.toml`**；不再有 `pending-*` 文件。`P2P_NET_CONFIG` 仍可作为环境变量覆盖，但通过 `sudo` 时是否保留取决于 sudo 配置，推荐显式 `--config`。

`p2p-net config path` 分别打印配置目录与配置文件（含来源）；`p2p-net config show` 打印配置内容（不含 INVITE/REPLY）；`p2p-net config check` 复查。需要自定义参数时，仍可手写配置并用 `p2p-net run --config PATH` 启动（见下方「从源码构建」与 [docs/SPEC.md](docs/SPEC.md) §8.2）。

## 安装

需要 Linux x86_64、`/dev/net/tun` 与 `CAP_NET_ADMIN`。v0.1 只支持直连 QUIC DATAGRAM；配对由用户手工建立，已连接成员可介绍新成员，但不提供中继、TURN、信令服务器或公网自动发现。

### 下载预编译二进制（手工测试推荐）

从 GitHub Release 下载对应产物。`musl` 为静态链接，不依赖目标机 glibc：

```bash
VERSION=v0.1.0   # 最新正式版本（仅 Linux x86_64）
# 较新的发行版（glibc ≥ 2.38；旧发行版请用下面的 musl）
curl -LO "https://github.com/juezhong/p2p-net/releases/download/${VERSION}/p2p-net-${VERSION}-linux-x86_64-gnu"
# 任意 Linux x86_64（静态，推荐）
curl -LO "https://github.com/juezhong/p2p-net/releases/download/${VERSION}/p2p-net-${VERSION}-linux-x86_64-musl"
# 校验
curl -LO "https://github.com/juezhong/p2p-net/releases/download/${VERSION}/SHA256SUMS"
sha256sum -c SHA256SUMS

chmod +x "p2p-net-${VERSION}-linux-x86_64-musl"
sudo install -m 0755 "p2p-net-${VERSION}-linux-x86_64-musl" /usr/local/bin/p2p-net
```

发布产物命名与校验规则见 [docs/ARTIFACTS.md](docs/ARTIFACTS.md)。

升级提示：新 CLI 的裸 `invite` 使用只读控制命令 `QueryInviteCandidates` 获取候选，再以 `Pair { CreateInvite }` 启动配对；旧引擎不认识候选查询命令。升级后请先停止旧引擎再启动新引擎；附着中的引擎不会被 `quit` 停止，需另行结束其进程。不承诺新 CLI 与旧引擎跨版本互通。

### 从源码构建

需要 Rust 1.85+。

```bash
cargo build --release
sudo install -Dm0755 target/release/p2p-net /usr/bin/p2p-net
sudo install -Dm0644 README.md /usr/share/doc/p2p-net/README.md
```

不需要预先创建 `/etc/p2p-net`。首次使用时以普通用户运行 `p2p-net config init` 生成用户配置；`sudo` 只用于启动引擎与创建 TUN。

配置至少包含本节点的 `[network]`（`name`、`virtual_ip`、`prefix_len = 24`、`mtu`）、`[tun] name`，以及地址簿中的每个对端 `[[peers]] ip`；各节点配置互为对端。完整字段见 [docs/SPEC.md](docs/SPEC.md) §8.2。

```toml
[network]
name = "home"
virtual_ip = "10.77.0.1"
prefix_len = 24
mtu = 1160

[tun]
name = "p2pnet0"

[[peers]]
ip = "10.77.0.2"
label = "desktop"
```

`label` 是可选的本机显示名，可用 `p2p-net peers rename <IP|名称> <新名称>` 设置（`--clear` 清除），直接手写也可以。连接建立后引擎还会通过已认证控制面交换对端 OS hostname，并仅在 `label` 为空时写入该 peer；用户设置/手写的 `label` 不会被覆盖。显示名只用于本机 `peers`/`status` 展示与命令输入寻址（如 `10.77.0.2 (fedora-vm)`），允许重名，**不是身份**，不参与信任、路由、地址分配或成员判定。改名只写本机配置，不广播、不改变对端视图；`invite`/`disconnect`/`pair` 的目标可以写 IP，也可以写本机唯一显示名（如 `disconnect 老王`）；同名多个时必须改用 IP。

## 运行与配对

p2p-net 默认按需运行，不提供常驻服务，也不提供任何服务管理器 unit。TUN 设备、虚拟子网路由与控制 socket 只在进程运行期间存在；`q`、`SIGINT` 或 `SIGTERM` 退出时自动删除，不设 `TUNSETPERSIST`。

首次使用先以普通用户登记本机地址，再启动引擎：

```bash
p2p-net config init     # 唯一角色选择点：邀请方或加入方（只写 config.toml）
sudo p2p-net            # 启动引擎，直接进入命令菜单（不生成 INVITE、不分配地址）
```

之后在菜单用 `invite` 生成邀请（始终列出可新连接的候选并要求显式选择；活动会话先 `disconnect`，不分配新地址），或 `join` 粘贴一次 INVITE。交互式界面可完成配对、查看 peer 与状态；`quit`/`q` 退出时，若引擎由本次启动，会先让引擎走清理路径再退出。

优雅离开：引擎正常停止（`quit`/`SIGINT`/`SIGTERM`）或显式 `disconnect`/`disconnect --all` 时，会在关闭链路前向每个已连接 peer 的已认证控制流各发一条 `GoingAway`（原因 `shutdown`/`disconnect`）。发送是尽力而为，单条上限 500 ms、整体约 2 s，失败只记日志，绝不阻止退出；这不是配对/连接超时。写完后会保留最多 150 ms 的有界 flush 窗口，并在关闭 managed link 后再保留最多 100 ms，让 quinn 有机会真正发出通告和 CONNECTION_CLOSE；不会明显延长停止时间。对端收到后立即关闭该会话并停止重连（核心行为，不依赖 UI）。即使通告丢失，只要对端以应用关闭码 0 正常结束会话，本端也会自动关闭该会话并显示“对端已关闭本连接（未收到原因）”（自动化/loopback 已验证，真实双机待票 015）；关闭码无法区分正常退出与显式断开，quinn 的隐式关闭也用码 0。对端崩溃/断网没有关闭帧，仍按 `Reconnecting` 处理。前台 `run` 的事件流会立即打印 `PeerLeft` 文案；交互菜单不订阅事件流，在下一次 `status`/`peers`/空行刷新时显示“对端已离线，可 invite 重新配对”或“对端已断开本连接，可 invite 重新配对”，可裸 `invite` 并在候选列表中显式选择重新配对，无需先手动 `disconnect`。rc.8 及更早版本会忽略该消息，自动关闭只在双方均为票 040 之后版本时生效。

也可以前台运行引擎；其余子命令都通过本地控制 socket 控制这个进程：

```bash
sudo p2p-net run                 # 默认读取调用者（SUDO_UID）的 XDG 配置
# 或显式指定：sudo p2p-net run --config ~/.config/p2p-net/config.toml
p2p-net peers                  # 配置地址簿与当前会话；已配置但未连接会标注可用 invite 重新配对
                               # 已知显示名时显示为 10.77.0.2 (fedora-vm)，IP 始终保留
p2p-net peers rename 10.77.0.2 老王   # 设置本机显示名（仅本机、可持久化；不是身份）
p2p-net peers rename 老王 --clear      # 清除本机显示名，之后可能重新学回 hostname
p2p-net status                 # 人类可读状态
p2p-net status --json          # 稳定的 StatusSnapshot 字段，供脚本使用
p2p-net doctor                 # TUN、CapEff、同名接口、配置、控制 socket、DATAGRAM
p2p-net disconnect 10.77.0.2   # 只断开该 peer（也可用本机名称：disconnect 老王）
p2p-net disconnect --all       # 断开全部会话，TUN 与 run 保持运行
p2p-net reserve                # 配置阶段：分配地址、生成 p2pjoin1: 凭证、写盘并广播
                               # 初始 .1 且无 peer 时可在配置管理模式离线执行（标记待广播，无需 root）
p2p-net reserve ack '<p2pack1:...>'   # 粘贴加入方回执，推进到半确认
p2p-net reserve cancel 10.77.0.2      # owner 显式释放（写 Released 后广播）
p2p-net reserve forget 10.77.0.1 10.77.0.3  # 成员本机删除孤儿远程预留（需确认）
```

控制 socket 的目录按顺序解析：非空 `$XDG_RUNTIME_DIR` → root 的 `/run` → 已存在且属于当前用户的 `/run/user/<uid>` → `$TMPDIR`（未设置时为 `/tmp`）下的 `p2p-net-<uid>`；已存在的候选目录必须属于当前用户。socket 权限 0600、目录 0700，`run`/`pair`/`status`/`disconnect`/`doctor` 共用同一解析。管理命令需与引擎使用同一运行时目录；经 `sudo` 启动引擎时，管理命令也通过 `sudo` 执行。

手工配对（两台机器反向执行；配对文本不进入配置/日志，只通过用户选择的带外渠道交换）：

```bash
# A：为新成员分配地址用配置阶段的 reserve；reserve ack 成功后会自动打印连接 INVITE，
# 也可稍后用 invite <预留地址> 或裸 invite 重新生成（只复用地址，不重新分配）。
# 裸 invite 始终列出可新连接的候选并要求显式选择；活动会话先 disconnect。
# 脚本 `pair <PEER|本机名称> --create` 只用于已有配置 peer 的重新配对。
p2p-net pair 10.77.0.2 --create
# 也可以写本机唯一显示名：p2p-net pair 老王 --create
# B：把 A 的 INVITE 粘贴给 --join
p2p-net pair 10.77.0.1 --join '<INVITE>'
# A：把 B 的 REPLY 粘贴给 --reply
p2p-net pair 10.77.0.2 --reply '<REPLY>'
# 脚本显式确认（交互菜单会自动确认，不再要求人工比较码）
p2p-net pair 10.77.0.2 --confirm
```

`--join`/`--reply` 后接 `-` 可从 stdin 读取文本，避免进入 shell 历史。脚本可用 `--reject` 拒绝；交互菜单在拿到 REPLY 后自动确认。配对文本不落盘；只有配对成功后才会把 peer/地址簿写入配置。v0.1 不持久化身份或信任，进程重启后会话需重新建立；地址簿地址持久化在配置中，重启沿用原地址且不重新分配。

三台及以上时，A-B、A-C 手工配对后，B、C 会经 A 的介绍配对自动建立直连；A 只转发配对信令，不转发数据。介绍配对自动确认并**信任介绍人**，只应在自己控制的介绍人网络中使用；首次手工配对信任双方通过可信、私密渠道交换的 INVITE/REPLY。

## 日志与脱敏

日志是 `tracing` 结构化事件，字段包括 `peer`、`session_generation`、`event`、`category`、`duration_ms`。默认不打印公网 IP/端口，也不打印配对文本；`p2p-net run --verbose` 才显示地址与端口，且始终不打印密钥、配对文本或 IP 包内容。

## 常见问题

- **缺少 `CAP_NET_ADMIN` / 权限不足**：运行 `p2p-net doctor`；`CapEff` 必须包含 `CAP_NET_ADMIN`。以 root（`sudo p2p-net`）运行，或授予 `CAP_NET_ADMIN`；程序不会自行提权。配置不需要 root，先以普通用户运行 `p2p-net config init`。
- **`sudo p2p-net` 提示先运行 `p2p-net config init`**：调用者还没有配置。用普通用户完成 `config init`；程序不会代写 root 或 `/etc` 配置。
- **`/dev/net/tun` 不存在**：加载内核模块 `sudo modprobe tun`，再重新运行 `doctor`。
- **同名接口已存在**：`run` 不会接管他人接口。确认是遗留接口后再执行 `ip link del <NAME>`。
- **“先运行 p2p-net run”**：控制 socket 不可达。确认 `run` 正在运行，且客户端与守护进程使用相同的 `XDG_RUNTIME_DIR`。
- **`doctor` 提示“需已连接 peer 才能验证 DATAGRAM”**：这是提示而非失败；先完成配对，再运行 `doctor` 查看有效 MTU 与 DATAGRAM 支持。
- **无直连路径**：本版本明确禁止中继/TURN/HTTP 代理，会返回 `NoDirectPath`（退出码 4），不会静默回退。
- **对端正常退出后仍显示重连中**：故障/断网仍显示 `Reconnecting` 是预期行为；正常退出或显式断开会先发 `GoingAway`，并在通告丢失时由应用关闭码 0 兜底，收到的一端自动关闭会话，不会等满 QUIC idle timeout（SDK 默认 120 秒，本仓库调为 30 秒）。请确认双方均为票 040 之后版本（关闭码兜底属票 045；自动化/loopback 已验证，真实双机待票 015）；旧版本会忽略该消息。崩溃、进程被强杀或拔网没有关闭帧，仍会经历 `Reconnecting`，这是有意保留的语义。
- **路由冲突**：虚拟子网路由已存在但不指向本 TUN。先检查 `ip route show 10.77.0.0/24`，不要删除默认路由或修改 DNS。
- **日志中看不到地址**：这是默认脱敏；使用 `run --verbose`，但配对文本与密钥仍不会出现。

## 开发与测试

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

真实双机、真实 NAT 与 v0.1 验收状态以 [docs/STATUS.md](docs/STATUS.md) 为准；未实测项不会在本文声称已验证。
