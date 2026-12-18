<!--
选择模式 1（.\release.ps1）自动提交并推送时，脚本会自动读取本文件中的以下两个字段：
1. ## CommitMessage：用作本次 Git 提交标题（留空则默认 chore(release): bump desktop to <版本号>）
2. ## Notes：用作 Git 提交正文，同时自动同步到 GitHub Releases 页面正文与更新清单 notes（支持多行 Markdown）
-->

## CommitMessage
feat: 推理强度新增 Ultra 档位

## Notes
### 本次更新内容

- 模型的推理强度新增 `Ultra` 档位：OpenAI 模型的「推理强度」和 Anthropic 模型的「思考强度」现在可在 Low / Medium / High / Extra High / Max / Ultra 中选择。
- Cursor 模型选择器同步展示 Ultra 档位，选择后按原值透传给上游模型服务。