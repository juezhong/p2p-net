---
id: 075
title: Android 诊断导出
status: in-progress
blocked_by: [071]
blocks: [076]
assignee:
labels: [ready-for-agent]
---

# Android 诊断导出

## 目标

用户能把脱敏后的诊断 ZIP 通过系统分享导出，用于排查问题；不把凭证或敏感地址带出去。

## 交付

- 诊断 ZIP 写入 App 私有缓存；用 `FileProvider` + `ACTION_SEND` 分享。
- 复用 `net-core` 的脱敏规则；凭证、密钥、完整邀请内容不回显。
- 日志轮转与大小上限；ZIP 内容包含版本、配置摘要、peer 状态、最近日志。
- 导出失败时给明确错误，不生成空 ZIP。
- 不写外部共享存储，不依赖 root。

## 验收

- [ ] Android 17 真机能导出并分享诊断 ZIP。
- [ ] ZIP 中不含凭证/邀请全文/密钥。
- [ ] 导出失败有明确错误。
- [ ] 卸载后诊断缓存被清理。
