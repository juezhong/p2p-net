# CI 构建产物命名规范

本规范定义可下载构建产物的名字、内容与校验方式。参考实现是
`.github/workflows/build-binaries.yml`；`.github/workflows/release.yml` 在
`v*` tag 上调用同一工作流并发布到 GitHub Release。命名规则与
`p2p-tunnel/docs/ARTIFACTS.md` 保持一致。

## 1. 平台矩阵（v0.1）

v0.1 只发布 Linux x86_64：

| 产物名 | target triple | 构建机 | 用途 |
| --- | --- | --- | --- |
| `p2p-net-linux-x86_64-gnu` | `x86_64-unknown-linux-gnu` | ubuntu | 普通 Linux（glibc） |
| `p2p-net-linux-x86_64-musl` | `x86_64-unknown-linux-musl` | ubuntu（cross） | 静态 x86_64，无 glibc 依赖 |

> `linux-x86_64-gnu` 在 `ubuntu-latest`（24.04，glibc 2.39）上构建，要求目标机
> `glibc ≥ 2.38`。更老的发行版（如 Ubuntu 20.04/22.04）请使用
> `linux-x86_64-musl`；它是静态链接，已验证可在旧 glibc 主机直接运行。

Android/Windows/macOS 不在 v0.1 范围。Windows 由 v0.2 单独提供安装包（§1.1）；
Android 需要 v0.3 的 VpnService App（系统下发 TUN fd，不依赖 root 或 Termux TUN）；
shell/ADB/Shizuku 的 uid 2000 没有 `CAP_NET_ADMIN`，不能创建 TUN。

### 1.1 v0.2 Windows（已发布 `v0.2.0`）

Windows v0.2 使用 **单个 NSIS `setup.exe`**，不是上面的裸二进制命名：
`p2p-net-v0.2.0-windows-x64-setup.exe` + `SHA256SUMS` + 发布说明；包内含
`p2p-net.exe`、`net-engine.exe`、`wintun.dll` 与第三方许可证。详细契约见
`docs/SPEC.md` §18。

`v0.2.0` Release 同时提供 Linux v0.1.0 的两个既有二进制，保持命名为
`p2p-net-v0.1.0-linux-x86_64-gnu` / `p2p-net-v0.1.0-linux-x86_64-musl`；Linux CLI
版本不随 Windows v0.2 改名。

构建入口是 Windows 上的 `scripts/windows/bundle.ps1`（先运行
`scripts/windows/vendor-wintun.ps1` 校验并放置官方 Wintun DLL/许可证），
CI 任务 `windows-nsis` 做 bundle、布局、静默安装/卸载与 SHA256 smoke。
v0.2 **未签名**：发布说明写明 SmartScreen 会显示“未知发布者”，并提供
`SHA256SUMS` 校验命令；不把未签名产物描述为受信任发布者。

<a id="win-rc2"></a>

### 1.3 Windows 第二阶段候选 RC2（预发布）

[windows-v0.2.1-rc.2](https://github.com/juezhong/p2p-net/releases/tag/windows-v0.2.1-rc.2) 仅供 Windows 10/11 x64 测试。来自 `945538b` 的 [NSIS 产物 51902945403](https://github.com/juezhong/p2p-net/actions/runs/51902945403)，只重命名 EXE，安装器内部仍为 `0.2.0`。未签名，SmartScreen 可能提示未知发布者。两端安装前均应核对 Release 的 `SHA256SUMS`。

```powershell
Get-FileHash .\p2p-net-v0.2.1-rc.2-windows-x64-setup.exe -Algorithm SHA256
```

EXE SHA-256：`8980eb4288872b49d8ffc000431bcf9e5b72ce4ce13ea42c60d03c4b001fe1c1`。

<a id="win-rc1"></a>

### 1.2 Windows 第一阶段 RC1（预发布）

[windows-v0.2.1-rc.1](https://github.com/juezhong/p2p-net/releases/tag/windows-v0.2.1-rc.1) 仅供 Windows 10/11 x64 测试。来自 `c5e1e11` 的 [NSIS 产物 17758763722](https://github.com/juezhong/p2p-net/actions/runs/51565919290/artifacts/17758763722)，只重命名 EXE，安装器内部仍为 `0.2.0`。未签名，SmartScreen 可能提示未知发布者。两端安装前均应核对 Release 的 `SHA256SUMS`。

```powershell
Get-FileHash .\p2p-net-v0.2.1-rc.1-windows-x64-setup.exe -Algorithm SHA256
```

EXE SHA-256：`d317f9e4529730de917f51f54c5ad74391c061374cbf2295c0a9f91603713388`。不要与 §1.1 的正式版或 CI ZIP 的摘要混用。

## 2. 命名格式

```
<binary>-<platform>-<arch>[-<libc>]                  开发构建
<binary>-v<semver>-<platform>-<arch>[-<libc>]        发布构建
```

- `<binary>`：`Cargo.toml` 的 `[[bin]] name`，即 `p2p-net`。
- `<semver>`：tag 去掉前缀 `v`，如 `0.1.0-rc.1`。
- `<platform>`：`linux`；`<arch>`：`x86_64`；`<libc>`：`gnu` 或 `musl`。
- 全小写，字段用 `-`。
- Windows v0.2 使用安装包命名（§1.1），不套用上述裸二进制格式。

## 3. 产物内容

每个 artifact 只放一个平台，结构固定：

```
p2p-net
SHA256SUMS
```

- `SHA256SUMS` 用 `sha256sum` 兼容格式：`<hex>  <binary>`。
- 上传前做冒烟测试：构建机原生执行 `p2p-net --version` 与 `--help`；
  musl 静态产物同样可在构建机直接运行。
- Release 发布时再按 `p2p-net-<tag>-<platform>` 重命名，并生成覆盖全部
  资产的 `SHA256SUMS`。

## 4. 手工测试提示

手工双机测试推荐下载 `linux-x86_64-musl`：单个静态二进制，复制到目标机后
`chmod +x` 即可运行。TUN 操作仍需 root 或 `CAP_NET_ADMIN`；以 `sudo p2p-net`
按需运行，详见 README 与 `p2p-net doctor`。
