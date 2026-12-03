import assert from "node:assert/strict";
import test from "node:test";
import {
  formatReleaseCommit,
  parseReleaseArgs,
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
    "--version",
    "1.0.5",
    "--notes",
    "修复更新流程",
    "--skip-checks",
    "--dry-run",
    "--yes",
  ]);
  assert.deepEqual(parsed, {
    version: "1.0.5",
    notes: "修复更新流程",
    notesFile: null,
    skipChecks: true,
    dryRun: true,
    yes: true,
    help: false,
  });
  assert.throws(
    () => parseReleaseArgs(["--notes", "a", "--notes-file", "b.md"]),
    /not both/,
  );
  assert.throws(() => parseReleaseArgs(["--unknown"]), /unknown argument/);
});

test("formats release commit subject and trimmed body", () => {
  assert.deepEqual(formatReleaseCommit("1.0.5", "  - 修复问题\n  - 优化体验 \n"), {
    subject: "chore(release): bump desktop to 1.0.5",
    body: "- 修复问题\n  - 优化体验",
  });
  assert.deepEqual(formatReleaseCommit("1.0.5", "   "), {
    subject: "chore(release): bump desktop to 1.0.5",
    body: "",
  });
});
