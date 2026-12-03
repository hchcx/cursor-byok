<!--
选择模式 1（.\release.ps1）自动提交并推送时，脚本会自动读取本文件中的以下两个字段：
1. ## CommitMessage：用作本次 Git 提交标题（留空则默认 chore(release): bump desktop to <版本号>）
2. ## Notes：用作 Git 提交正文，同时自动同步到 GitHub Releases 页面正文与更新清单 notes（支持多行 Markdown）
-->

## CommitMessage
chore(release): 完善一键发版脚本双模式与更新说明文件支持

## Notes
### 本次更新内容

- **新增 `RELEASE_NOTES.md` 发布字段支持**：模式 1 自动读取本文件中的 `CommitMessage`（Git 提交标题）与 `Notes`（更新说明正文），并在执行前展示预览、支持修改后输入 `r` 重读。
- **完善 `release.ps1` 双模式流程**：
  - 模式 `1`：读取 `RELEASE_NOTES.md` → 运行 `cargo fmt`、`clippy`、前端构建检查与脚本单测 → 同步 5 个版本文件并自动 `git commit` & `push`。
  - 模式 `2`：运行本地格式化、检查与脚本单测并同步 5 个版本文件后停止，方便在其他 Git 软件中手动提交推送。
- **补充测试与文档**：在 `.github/scripts/release.test.mjs` 新增模式参数、`CommitMessage` 与 `RELEASE_NOTES.md` 解析单测，并同步更新 `docs/fork-updates.md`。
