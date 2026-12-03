# 开发与构建

面向贡献者与本地构建。用户安装与日常使用见 [USAGE.md](USAGE.md)；实现规格见 [SPEC.md](SPEC.md)，高层结构与不变量见 [ARCHITECTURE.md](ARCHITECTURE.md)，Agent 入口见 [AGENTS.md](../AGENTS.md) 与 [WORKFLOW.md](WORKFLOW.md)。

## 从源码构建

需要 Rust 1.85+。

```bash
cargo build --release
sudo install -Dm0755 target/release/p2p-net /usr/bin/p2p-net
sudo install -Dm0644 README.md /usr/share/doc/p2p-net/README.md
```

不需要预先创建 `/etc/p2p-net`。首次使用时以普通用户运行 `p2p-net config init` 生成用户配置；`sudo` 只用于启动引擎与创建 TUN。


## 测试与门禁

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

真实双机、真实 NAT 与 v0.1 验收状态以 [STATUS.md](STATUS.md) 为准；未实测项不会在本文声称已验证。

## 发布产物

命名、平台矩阵与校验规则见 [ARTIFACTS.md](ARTIFACTS.md)；发布流程与 tag 约定见 [WORKFLOW.md](WORKFLOW.md) 与 `issues/` 中的发布票。
