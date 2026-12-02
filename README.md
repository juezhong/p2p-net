# p2p-net

安全 P2P 虚拟网络（L3 TUN / 游戏）

> **状态：v0.1 代码完成，自动化测试通过；真实双机手工 Gate 未执行。** 实现依据见 [docs/SPEC.md](docs/SPEC.md)，任务图见 [issues/](issues/)，验收细节与未验证项见 [docs/STATUS.md](docs/STATUS.md)。上手顺序：[AGENTS.md](AGENTS.md) → [docs/WORKFLOW.md](docs/WORKFLOW.md) → [docs/STATUS.md](docs/STATUS.md) → [docs/SPEC.md](docs/SPEC.md)。

## 产品目标

在 Linux x86_64 上提供两节点（可扩展到 2–8 节点 full mesh）的三层虚拟私有网络：每台机器一个 L3 TUN 接口，虚拟 IPv4 包经 `p2p-sdk` 的已认证 QUIC 直连，用 **QUIC DATAGRAM** 传输。无中继、无 TURN/HTTP 代理、无中心数据节点、无信令服务器；配对由用户手工两两完成。

使用 Rust + Tokio，共享 [p2p-sdk](https://github.com/juezhong/p2p-sdk) 的 ICE、NAT/IPv4/IPv6、身份认证、Quinn/QUIC、诊断能力。所有业务数据直连、端到端加密，不经信令服务器中继。界面按版本交付：v0.1 CLI，v0.2 Android 自有 VpnService App，v0.3 桌面 TUI/GUI；三种桌面界面共享同一 `net-core`。

- 实现规格：[docs/SPEC.md](docs/SPEC.md)
- 高层结构与不变量：[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- 当前进度：[docs/STATUS.md](docs/STATUS.md)

## 交互式快速开始（无需手写配置）

v0.1 的无子命令入口是交互模式：首次运行时程序按默认值生成配置，**无需手写 `virtual_ip`、`prefix_len`、`mtu` 或 peer 表**。

两台全新机器各自执行 `sudo p2p-net`，按提示选择角色：

- **创建方**：自动写入 `virtual_ip = 10.77.0.1`、peer `10.77.0.2`。
- **加入方**：粘贴对方 INVITE，程序从邀请中读取对方虚拟 IP，在同一 `/24` 内自动选择本机地址（创建方为 `.1` 时即 `.2`），保存 INVITE，并在引擎启动后自动加入。

随后：

1. 创建方选择「创建邀请」，把 INVITE 发给对方。
2. 加入方粘贴 INVITE，把生成的 REPLY 发回。
3. 双方核对 6 位比较码并确认。

默认网络名 `p2p`、前缀 `/24`、MTU `1160`、TUN `p2pnet0`。配置文件路径优先级为 `P2P_NET_CONFIG` >（root）`/etc/p2p-net/config.toml` > `$XDG_CONFIG_HOME/p2p-net/config.toml`；生成文件权限 0600、新建目录 0700，可用 `p2p-net config check` 复查。

需要自定义参数时，仍可手写配置并用 `p2p-net run --config PATH` 启动（见下方「从源码构建」与 [docs/SPEC.md](docs/SPEC.md) §8.2）。

## 安装

需要 Linux x86_64、`/dev/net/tun` 与 `CAP_NET_ADMIN`。v0.1 只支持手工配对的直连 QUIC DATAGRAM，不提供中继、TURN 或信令服务器。

### 下载预编译二进制（手工测试推荐）

从 GitHub Release 下载对应产物。`musl` 为静态链接，不依赖目标机 glibc：

```bash
VERSION=v0.1.0-rc.1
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

### 从源码构建

需要 Rust 1.85+。

```bash
cargo build --release
sudo install -Dm0755 target/release/p2p-net /usr/bin/p2p-net
sudo useradd --system --no-create-home --shell /usr/sbin/nologin p2pnet
sudo install -d -m 0750 -o root -g p2pnet /etc/p2p-net
sudo install -Dm0644 README.md /usr/share/doc/p2p-net/README.md
sudo install -m 0640 -o root -g p2pnet config.toml /etc/p2p-net/config.toml
```

`config.toml` 至少包含本节点的 `[network]`（`name`、`virtual_ip`、`prefix_len = 24`、`mtu`）、`[tun] name`，以及每个对端的 `[[peers]] ip`；各节点配置互为对端的虚拟 IP。完整字段见 [docs/SPEC.md](docs/SPEC.md) §8.2。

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

systemd 服务（见 `packaging/p2p-net.service`）以 `User=p2pnet` 运行，只授予 ambient `CAP_NET_ADMIN`，允许访问 `/dev/net/tun`，日志写入 journald，失败时自动重启：

```bash
sudo install -m 0644 packaging/p2p-net.service /etc/systemd/system/p2p-net.service
sudo systemctl daemon-reload
sudo systemctl enable --now p2p-net
journalctl -u p2p-net -f
```

## 运行与配对

前台运行时，`run` 创建 TUN 设备与本地控制 socket（`$XDG_RUNTIME_DIR/p2p-net/control.sock`，权限 0600）。其余子命令都通过该 socket 控制这个进程：

```bash
p2p-net run --config /etc/p2p-net/config.toml
p2p-net peers                  # 配置的 peer 与当前会话；“未连接/未信任”不等于已配对
p2p-net status                 # 人类可读状态
p2p-net status --json          # 稳定的 StatusSnapshot 字段，供脚本使用
p2p-net doctor                 # TUN、CapEff、同名接口、配置、控制 socket、DATAGRAM
p2p-net disconnect 10.77.0.2   # 只断开该 peer
p2p-net disconnect --all       # 断开全部会话，TUN 与 run 保持运行
```

systemd 服务的控制 socket 位于 `/run/p2p-net/control.sock`，管理命令需使用同一 `XDG_RUNTIME_DIR`：

```bash
sudo -u p2pnet XDG_RUNTIME_DIR=/run p2p-net status
```

手工配对（两台机器反向执行；配对文本只通过用户选择的带外渠道交换）。使用 systemd 服务时，下列命令需加 `sudo -u p2pnet XDG_RUNTIME_DIR=/run` 前缀：

```bash
# A
p2p-net pair 10.77.0.2 --create
# B：把 A 的 INVITE 粘贴给 --join
p2p-net pair 10.77.0.1 --join '<INVITE>'
# A：把 B 的 REPLY 粘贴给 --reply
p2p-net pair 10.77.0.2 --reply '<REPLY>'
# 双方核对 6 位比较码后
p2p-net pair 10.77.0.2 --confirm
```

`--join`/`--reply` 后接 `-` 可从 stdin 读取文本，避免进入 shell 历史。比较码不一致时必须 `--reject`；v0.1 不持久化身份或信任，进程重启后需要重新配对。

## 日志与脱敏

日志是 `tracing` 结构化事件，字段包括 `peer`、`session_generation`、`event`、`category`、`duration_ms`。默认不打印公网 IP/端口，也不打印配对文本；`p2p-net run --verbose` 才显示地址与端口，且始终不打印密钥、配对文本或 IP 包内容。

## 常见问题

- **缺少 `CAP_NET_ADMIN` / 权限不足**：运行 `p2p-net doctor`；`CapEff` 必须包含 `CAP_NET_ADMIN`。使用上面的 systemd unit，或临时以 root 运行，程序不会自行提权。
- **`/dev/net/tun` 不存在**：加载内核模块 `sudo modprobe tun`，再重新运行 `doctor`。
- **同名接口已存在**：`run` 不会接管他人接口。确认是遗留接口后再执行 `ip link del <NAME>`。
- **“先运行 p2p-net run”**：控制 socket 不可达。确认 `run` 正在运行，且客户端与守护进程使用相同的 `XDG_RUNTIME_DIR`。
- **`doctor` 提示“需已连接 peer 才能验证 DATAGRAM”**：这是提示而非失败；先完成配对，再运行 `doctor` 查看有效 MTU 与 DATAGRAM 支持。
- **无直连路径**：本版本明确禁止中继/TURN/HTTP 代理，会返回 `NoDirectPath`（退出码 4），不会静默回退。
- **路由冲突**：虚拟子网路由已存在但不指向本 TUN。先检查 `ip route show 10.77.0.0/24`，不要删除默认路由或修改 DNS。
- **日志中看不到地址**：这是默认脱敏；使用 `run --verbose`，但配对文本与密钥仍不会出现。

## 开发与测试

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

真实双机、真实 NAT 与 v0.1 验收状态以 [docs/STATUS.md](docs/STATUS.md) 为准；未实测项不会在本文声称已验证。
