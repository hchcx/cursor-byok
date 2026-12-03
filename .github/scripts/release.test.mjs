import assert from "node:assert/strict";
import test from "node:test";
import {
  formatReleaseCommit,
  parseReleaseArgs,
  parseReleaseNotesFile,
  parseRemoteSlug,
  suggestNextPatchVersion,
} from "./release.mjs";

test("suggests the next patch version", () => {
  assert.equal(suggestNextPatchVersion("1.0.4"), "1.0.5");
  assert.equal(suggestNextPatchVersion("2.9.99"), "2.9.100");
  assert.throws(() => suggestNextPatchVersion("1.0.4-beta.1"), /MAJOR\.MINOR\.PATCH/);
});

test("parses GitHub remote slugs from https and ssh URLs", () => {
  assert.equal(parseRemoteSlug("https://github.com/hchcx/cursor-byok.git"), "hchcx/cursor-byok");
  assert.equal(parseRemoteSlug("https://github.com/hchcx/cursor-byok/"), "hchcx/cursor-byok");
  assert.equal(parseRemoteSlug("git@github.com:hchcx/cursor-byok.git"), "hchcx/cursor-byok");
  assert.equal(parseRemoteSlug("https://example.com/local/repo"), null);
});

test("parses release CLI flags", () => {
  const parsed = parseReleaseArgs([
    "--mode",
    "2",
    "--version",
    "1.0.6",
    "--commit-message",
    "feat: 优化模型选择",
    "--notes",
    "修复更新流程",
    "--skip-checks",
    "--dry-run",
    "--yes",
  ]);
  assert.deepEqual(parsed, {
    mode: "2",
    version: "1.0.6",
    commitMessage: "feat: 优化模型选择",
    notes: "修复更新流程",
    notesFile: null,
    skipChecks: true,
    dryRun: true,
    yes: true,
    help: false,
  });
  assert.throws(() => parseReleaseArgs(["--mode", "3"]), /1 or 2/);
  assert.throws(
    () => parseReleaseArgs(["--notes", "a", "--notes-file", "b.md"]),
    /not both/,
  );
  assert.throws(() => parseReleaseArgs(["--unknown"]), /unknown argument/);
});

test("formats release commit subject and trimmed body", () => {
  assert.deepEqual(formatReleaseCommit("1.0.6", "  - 修复问题\n  - 优化体验 \n"), {
    subject: "chore(release): bump desktop to 1.0.6",
    body: "- 修复问题\n  - 优化体验",
  });
  assert.deepEqual(formatReleaseCommit("1.0.6", " - 详情 ", "feat: 新增发布脚本"), {
    subject: "feat: 新增发布脚本",
    body: "- 详情",
  });
  assert.deepEqual(formatReleaseCommit("1.0.6", "   ", "   "), {
    subject: "chore(release): bump desktop to 1.0.6",
    body: "",
  });
});

test("parses CommitMessage and Notes sections from RELEASE_NOTES.md", () => {
  const parsed = parseReleaseNotesFile(`<!-- 注释说明 -->\r\n\r\n## CommitMessage\r\nfeat: 新版发布\r\n\r\n## Notes\r\n### 更新内容\r\n\r\n- 修复问题 A\r\n- 优化性能 B\r\n`);
  assert.deepEqual(parsed, {
    commitMessage: "feat: 新版发布",
    notes: "### 更新内容\n\n- 修复问题 A\n- 优化性能 B",
  });

  const plain = parseReleaseNotesFile("<!-- 注释 -->\n- 仅写了更新说明\n- 第二行");
  assert.deepEqual(plain, {
    commitMessage: "",
    notes: "- 仅写了更新说明\n- 第二行",
  });
});
