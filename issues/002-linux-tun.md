---
id: 002
title: Linux TUN 生命周期（创建、地址、路由、清理）
status: open
blocked_by: [001]
blocks: [004, 006, 007]
assignee:
---

# Linux TUN 生命周期（M1）

依据：[docs/SPEC.md](../docs/SPEC.md) §5、§7、§12.1。

## 交付

`crates/net-core/src/tun.rs`（可拆子模块）：

1. `TunDevice`
   - 用 `tun` crate 创建 `IFF_TUN | IFF_NO_PI` 接口，不设 `TUNSETPERSIST`；fd 非阻塞并交给 `tokio::io::unix::AsyncFd`。
   - `TunDevice::open(&NetworkConfig) -> Result<TunDevice, NetError>`：设置接口名、MTU、地址 `<virtual_ip>/24`、`up`。
   - 实现 [SPEC §6.3.1](../docs/SPEC.md) 的 `PacketSource`（`read_packet(&mut self)`）与 `PacketSink`（`write_packet(&self)`，必须 `Send + Sync`）。
   - `name()`、`mtu()` 只读访问器。
2. 路由：添加 `10.77.0.0/24 dev <name>`；退出时删除。实现方式允许调用 `ip route add/del`（SPEC §7.3 允许回退），但必须检查退出状态并把失败映射为 `RouteError`。不得动默认路由、DNS、`ip_forward`。
3. `rp_filter`：读取 `/proc/sys/net/ipv4/conf/<name>/rp_filter`；strict（`1`）时写 `0` 并在 Drop 恢复原值。写失败只告警并记录，不使启动失败；恢复失败必须写日志。
4. 清理 guard：`Drop` 删除路由、恢复 rp_filter、关闭 fd（内核删除接口）。同名接口已存在时报 `TunError::DeviceBusy`，不接管；启动前用 `ip link show <name>` 检测。
5. `preflight(&NetworkConfig) -> Result<(), NetError>`：`/dev/net/tun` 存在；`/proc/self/status` 的 `CapEff` 含 `CAP_NET_ADMIN`（bit 12），否则 `TunError::Permission`；同名接口检查；不创建 TUN（供 `run --dry-run`）。
6. 错误映射：`EPERM`/`EACCES` → Permission；`EBUSY`/同名 → DeviceBusy；其余 io → Io；路由命令失败 → Route。

## 测试

- 单元：接口名/MTU/地址校验复用 `config`；错误映射；rp_filter 解析。
- 内核测试 `crates/net-core/tests/tun_kernel.rs`：
  - 测试在普通环境启动时，检测 `P2PNET_TEST_IN_NETNS` 未设置则用 `unshare -Urn --map-root-user <current_exe> --exact <test> --nocapture` 重入自身；`unshare` 不可用或失败时**显式 skip 并打印原因**。
  - 在 userns 内：创建 `p2ptest0`、`10.77.0.1/24`、MTU 1160 → 断言 `ip -br addr`/`ip route` 含地址与子网路由；从本地 UDP socket 向 `10.77.0.99` 发包，断言能在 TUN 读到该 IPv4 包；向 TUN 写回构造的 IPv4 包，断言本地 socket 收到；drop 后断言接口与路由消失。
  - 如果宿主禁止 unprivileged user namespace，skip 而非失败。

## 验收

- `cargo test --workspace` 在本机（Linux 5.4，允许 userns）真实执行内核测试并通过；日志中能看到 skip 路径存在但未触发。
- `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check` 通过。

## 备注

- 本环境已实测：`unshare -Urn` 内可创建 TUN、veth、路由（无 CAP_NET_ADMIN 的主进程可通过 userns 获得）。
- 不实现 ICMP、队列、SDK；那些属于 003/005/007。
