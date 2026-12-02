---
id: 025
title: 配置路径支持目录并明确诊断
status: closed
blocked_by: []
blocks: [028]
assignee: Claude Code
---

# 配置路径支持目录并明确诊断

## 背景

rc.4 实测：`p2p-net config init --config ./binarys/net/` 指向一个**目录**时，程序把目录本身当成配置文件路径，`symlink_metadata` 发现目录存在，于是报：

```text
config init: 配置已存在：/…/binarys/net/（拒绝静默覆盖）
```

用户无法理解，也无法用“目录”指定配置位置。当前 `--config` 文档只写了文件路径，`config init/path/show/check`、`run`、`doctor`、交互模式都直接使用原始路径。

## 交付

1. **统一路径规范化**
   - 在 `net-core::config_path` 增加“配置目标”解析：先按 `P2P_NET_CONFIG` > 显式 `--config` > sudo 调用者 XDG > 当前用户 XDG 选出基准路径，再规范化为配置文件路径。
   - 基准路径已存在且是目录，或以 `/` 结尾：解析为 `<路径>/config.toml`。
   - 基准路径是普通文件或不存在且未以 `/` 结尾：视为配置文件本身（保持 rc.4 行为）。
   - 已存在但不是普通文件/目录（FIFO、socket、设备）：明确报“路径类型不支持”，不要落到“已存在”。
   - 规范化结果统一用于 `config init/path/show/check`、`run`、`doctor` 与无子命令交互模式；待办文件始终与最终配置文件同目录。
2. **`config init --config DIR`**
   - 在 `DIR/config.toml` 写配置，在 `DIR/pending-*` 写待办；目录按既有 0700 规则创建。
   - 若 `DIR/config.toml` 已存在，仍拒绝静默覆盖（这是有意行为）。
   - 目录不可写、无法创建、路径是目录但无权限等给出明确错误。
3. **诊断信息**
   - `config init` 打印最终配置文件绝对路径，而不是用户输入的目录。
   - 发生“目录 → 配置文件”规范化时打印一行提示，例如：`配置目录: /data/p2p-net → 配置文件: /data/p2p-net/config.toml`。
   - `config path` 明确区分“配置目录”和“配置文件”，并保留待办路径与迁移提示。
4. **文档**
   - README 与 `docs/SPEC.md` §8.2 写明 `--config` 可指向文件或目录、目录的判定规则、待办随目录移动。
   - 不改变 XDG 默认，不恢复 `/etc`。
5. **测试**
   - 已存在目录 + 尾斜杠 → `DIR/config.toml`，且不再报“配置已存在”。
   - 不存在但以 `/` 结尾 → 创建目录并写 `config.toml`。
   - 普通文件路径、相对路径、`P2P_NET_CONFIG=DIR` 均正确。
   - 目录内已有 `config.toml` 时仍拒绝覆盖。
   - FIFO/socket 等特殊文件被拒绝。
   - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿。

## 验收

- `p2p-net config init --config /data/p2p-net/` 正常在 `/data/p2p-net/config.toml` 写配置与待办。
- `sudo p2p-net --config /data/p2p-net/` 读取同一文件。
- 错误信息能区分“目录已规范化为配置文件”“配置文件已存在”“路径类型不支持”。

## Resolution

- 分支：`feat/025-config-directory`；提交 `e90e102`；合入 `02fcaf6`。
- 实现：`config_path` 增加目录目标规范化（已存在目录或尾随 `/` → `<dir>/config.toml`；FIFO/socket/设备明确拒绝）；`config init/path/show/check`、`run`、`doctor`、交互模式统一使用最终配置文件；目录内已有 `config.toml` 仍拒绝覆盖；诊断打印配置目录/配置文件与来源。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；集成后 324 唯一用例（rc.5 全分支最终为 333）。
- 遗留：无功能遗留；真实多机验收归票 015。
