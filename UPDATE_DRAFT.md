<!--
选择模式 1（.\release.ps1）自动提交并推送时，脚本会自动读取本文件中的以下两个字段：
1. ## CommitMessage：用作本次 Git 提交标题（留空则默认 chore(release): bump desktop to <版本号>）
2. ## Notes：用作 Git 提交正文，同时自动同步到 GitHub Releases 页面正文与更新清单 notes（支持多行 Markdown）
-->

## CommitMessage
fix(ci): 修复 Linux CI 中的 Clippy 检查错误

## Notes
### 本次更新内容

- 将模型配置和插件注册表的测试模块移至文件末尾，解决 Clippy 对测试模块之后仍有业务代码的报错。
- 仅在 macOS 上引入 `sha1` 依赖，消除其他平台的未使用依赖警告。
- 本次调整不改变应用功能或 Cursor 接管行为。