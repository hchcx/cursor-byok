import assert from "node:assert/strict";
import test from "node:test";
import { generatePortableUpdate } from "./generate-portable-update.mjs";

test("generates a signed Windows portable updater manifest", () => {
  const manifest = generatePortableUpdate({
    version: "v1.2.3-beta.1",
    repository: "owner/repository",
    assetName: "cursor-byok-1.2.3-beta.1-windows-amd64.zip",
    signature: "signed-payload\n",
  });

  assert.equal(manifest.version, "1.2.3-beta.1");
  assert.equal(manifest.notes, "Cursor BYOK v1.2.3-beta.1");
  assert.deepEqual(Object.keys(manifest.platforms), ["windows-x86_64"]);
  assert.equal(manifest.platforms["windows-x86_64"].signature, "signed-payload");
  assert.equal(
    manifest.platforms["windows-x86_64"].url,
    "https://github.com/owner/repository/releases/download/v1.2.3-beta.1/cursor-byok-1.2.3-beta.1-windows-amd64.zip",
  );
});

test("uses custom release notes when provided", () => {
  const manifest = generatePortableUpdate({
    version: "1.0.5",
    repository: "owner/repository",
    assetName: "cursor-byok-1.0.5-windows-amd64.zip",
    signature: "signed-payload",
    notes: "  - 修复 multitask 问题\n  - 优化界面  ",
  });

  assert.equal(manifest.notes, "- 修复 multitask 问题\n  - 优化界面");
});

test("rejects invalid inputs", () => {
  assert.throws(() => generatePortableUpdate({
    version: "latest",
    repository: "owner/repository",
    assetName: "update.zip",
    signature: "signature",
  }), /semantic version/);
  assert.throws(() => generatePortableUpdate({
    version: "1.2.3",
    repository: "owner/repository",
    assetName: "../update.zip",
    signature: "signature",
  }), /file name/);
  assert.throws(() => generatePortableUpdate({
    version: "1.2.3",
    repository: "owner/repository",
    assetName: "update.zip",
    signature: " ",
  }), /signature/);
});
