<!--
选择模式 1（.\release.ps1）自动提交并推送时，脚本会自动读取本文件中的以下两个字段：
1. ## CommitMessage：用作本次 Git 提交标题（留空则默认 chore(release): bump desktop to <版本号>）
2. ## Notes：用作 Git 提交正文，同时自动同步到 GitHub Releases 页面正文与更新清单 notes（支持多行 Markdown）
-->

## CommitMessage
fix: 数据概览金额统一保留两位小数

## Notes
### 本次更新内容

- 数据概览的「价值估算」和「缓存读写」金额统一四舍五入到两位小数，例如 `$3.627192` 显示为 `$3.63`。
- 此次调整仅影响概览中的显示，不改变费用计算精度、月度费用或单次调用明细。