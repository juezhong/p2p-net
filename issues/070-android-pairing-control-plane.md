---
id: 070
title: Android 配置与配对控制面
status: in-progress
blocked_by: [069]
blocks: [071]
assignee:
labels: [ready-for-agent]
---

# Android 配置与配对控制面

## 目标

在引擎运行的前提下，用户在 Android 上完成创建/加入、生成邀请、离线预留/回执，界面出现 peer 行；此票还不要求数据面 ping 通。

## 交付

- Android runtime 暴露现有配对命令：创建/加入、invite、reserve、ack、取消、断开。
- 复用现有 `p2pjoin1:`/`p2pnet1:` 凭证与地址语义；不新增协议或配置字段。
- 邀请凭证只用粘贴 + 剪贴板建议，不做二维码/文件导入。
- peer 行显示名称、地址、状态与允许的操作；离线预留与回执在界面上可见。
- 控制面错误映射到稳定 `UiError` 与中文文案；引擎停止时离线操作与运行中操作不混淆。

## 验收

- [ ] Android 上可创建网络并生成邀请。
- [ ] Android 上可粘贴邀请加入网络，地址分配与 Linux/Windows 一致。
- [ ] 离线预留/回执在界面上正确显示，重启后不丢。
- [ ] 取消/失败不提交成员关系。
- [ ] 不要求本票完成数据面 ping。
