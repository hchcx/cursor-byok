<!--
选择模式 1（.\release.ps1）自动提交并推送时，脚本会自动读取本文件中的以下两个字段：
1. ## CommitMessage：用作本次 Git 提交标题（留空则默认 chore(release): bump desktop to <版本号>）
2. ## Notes：用作 Git 提交正文，同时自动同步到 GitHub Releases 页面正文与更新清单 notes（支持多行 Markdown）
-->

## CommitMessage
fix: 避免刷新接管状态时意外关闭 Cursor

## Notes
### 本次更新内容

- 修复代理配置发生变化后，测试模型或刷新页面可能强制关闭 Cursor 的问题。
- Cursor BYOK 已在运行时，双击软件图标、从托盘打开界面或调整模型排序都不会关闭 Cursor。
- 保留原有接管行为：完全退出后重新启动 Cursor BYOK、更新后重启或手动开启接管时，仍可能因应用代理配置而关闭 Cursor。