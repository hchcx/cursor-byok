<!--
选择模式 1（.\release.ps1）自动提交并推送时，脚本会自动读取本文件中的以下两个字段：
1. ## CommitMessage：用作本次 Git 提交标题（留空则默认 chore(release): bump desktop to <版本号>）
2. ## Notes：用作 Git 提交正文，同时自动同步到 GitHub Releases 页面正文与更新清单 notes（支持多行 Markdown）
-->

## CommitMessage
feat: 支持编辑备用密钥并修复 Gemini 地址覆盖

## Notes
### 本次更新内容

- 桌面端编辑模型时，可查看已有备用密钥，并逐条修改、添加或删除。关闭「启用备用密钥」后保存，会清空该模型的全部备用密钥。
- 修复切换到 Gemini 时覆盖服务器地址的问题：保留已有地址及「使用完整请求地址」设置，仅在地址为空时填入 Google 默认地址。
