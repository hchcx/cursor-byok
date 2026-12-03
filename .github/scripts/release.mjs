import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { createInterface } from "node:readline/promises";
import { fileURLToPath, pathToFileURL } from "node:url";
import { compareVersions, setVersion, validateVersions } from "./desktop-version.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));
const expectedRepo = "hchcx/cursor-byok";
const defaultReleaseNotesFile = "RELEASE_NOTES.md";
const versionPaths = [
  "apps/desktop/src-tauri/tauri.conf.json",
  "apps/desktop/src-tauri/Cargo.toml",
  "apps/desktop/package.json",
  "apps/desktop/package-lock.json",
  "Cargo.lock",
];

export function suggestNextPatchVersion(version) {
  const match = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(version);
  if (!match) {
    throw new Error(`expected a stable MAJOR.MINOR.PATCH version, received ${version}`);
  }
  const major = BigInt(match[1]);
  const minor = BigInt(match[2]);
  const patch = BigInt(match[3]) + 1n;
  return `${major}.${minor}.${patch}`;
}

export function parseRemoteSlug(remoteUrl) {
  const trimmed = remoteUrl.trim().replace(/\.git$/i, "").replace(/\/+$/, "");
  const match = /(?:github\.com[:/])([^/\s]+\/[^/\s]+)$/i.exec(trimmed);
  return match ? match[1] : null;
}

export function formatReleaseCommit(version, notes, commitMessage) {
  const subject = commitMessage?.trim() || `chore(release): bump desktop to ${version}`;
  const body = notes?.trim() ?? "";
  return { subject, body };
}

export function parseReleaseNotesFile(content) {
  const normalized = content.replace(/\r\n/g, "\n").replace(/<!--[\s\S]*?-->/g, "");
  const lines = normalized.split("\n");
  let currentSection = null;
  let sawSectionHeader = false;
  const commitLines = [];
  const noteLines = [];

  for (const line of lines) {
    const trimmed = line.trim();
    if (/^#{1,3}\s*CommitMessage\s*:?\s*$/i.test(trimmed)) {
      currentSection = "commit";
      sawSectionHeader = true;
      continue;
    }
    if (/^#{1,3}\s*Notes\s*:?\s*$/i.test(trimmed)) {
      currentSection = "notes";
      sawSectionHeader = true;
      continue;
    }

    if (currentSection === "commit") {
      commitLines.push(line);
    } else if (currentSection === "notes") {
      noteLines.push(line);
    }
  }

  if (!sawSectionHeader) {
    return {
      commitMessage: "",
      notes: normalized.trim(),
    };
  }

  return {
    commitMessage: commitLines.map((line) => line.trim()).filter(Boolean).join(" "),
    notes: noteLines.join("\n").trim(),
  };
}

export function parseReleaseArgs(argv) {
  const options = {
    mode: null,
    version: null,
    commitMessage: null,
    notes: null,
    notesFile: null,
    skipChecks: false,
    dryRun: false,
    yes: false,
    help: false,
  };

  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--help" || arg === "-h") {
      options.help = true;
    } else if (arg === "--skip-checks") {
      options.skipChecks = true;
    } else if (arg === "--dry-run") {
      options.dryRun = true;
    } else if (arg === "--yes" || arg === "-y") {
      options.yes = true;
    } else if (arg === "--mode") {
      const value = argv[index + 1]?.trim();
      if (value !== "1" && value !== "2") {
        throw new Error("--mode must be 1 or 2");
      }
      options.mode = value;
      index += 1;
    } else if (arg === "--version" || arg === "-v") {
      const value = argv[index + 1];
      if (!value || value.startsWith("-")) throw new Error(`${arg} requires a value`);
      options.version = value.trim();
      index += 1;
    } else if (arg === "--commit-message") {
      const value = argv[index + 1];
      if (value === undefined) throw new Error(`${arg} requires a value`);
      options.commitMessage = value;
      index += 1;
    } else if (arg === "--notes" || arg === "-m") {
      const value = argv[index + 1];
      if (value === undefined) throw new Error(`${arg} requires a value`);
      options.notes = value;
      index += 1;
    } else if (arg === "--notes-file") {
      const value = argv[index + 1];
      if (!value || value.startsWith("-")) throw new Error(`${arg} requires a value`);
      options.notesFile = value;
      index += 1;
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }

  if (options.notes !== null && options.notesFile !== null) {
    throw new Error("use either --notes or --notes-file, not both");
  }
  return options;
}

function printHelp() {
  console.log(`用法:
  .\\release.ps1 [-Mode 1|2] [-Version 1.0.6] [-CommitMessage "..."] [-Notes "..."] [-NotesFile RELEASE_NOTES.md] [-SkipChecks] [-DryRun] [-Yes]
  node .github/scripts/release.mjs [--mode 1|2] [--version 1.0.6] [--commit-message "..."] [--notes "..."] [--notes-file RELEASE_NOTES.md] [--skip-checks] [--dry-run] [--yes]

模式:
  1  从 ${defaultReleaseNotesFile} 读取 CommitMessage 与 Notes（支持直接覆盖参数）→ 本地校验 → 改版本号 → 自动 commit 并推送到 origin/main
  2  本地校验（cargo fmt/clippy、npm run check、脚本单测）→ 同步 5 个版本文件（之后由你在其他 Git 软件中手动提交推送）`);
}

function runCommand(command, args, { cwd = root, capture = false, shell = false } = {}) {
  return execFileSync(command, args, {
    cwd,
    encoding: "utf8",
    stdio: capture ? ["ignore", "pipe", "pipe"] : "inherit",
    shell,
  });
}

function runNpm(args, cwd) {
  if (process.platform === "win32") {
    return runCommand("npm.cmd", args, { cwd, shell: true });
  }
  return runCommand("npm", args, { cwd });
}

async function readVersionFiles() {
  const entries = await Promise.all(
    versionPaths.map(async (path) => [path, await readFile(resolve(root, path), "utf8")]),
  );
  return new Map(entries);
}

async function writeVersionFiles(files) {
  for (const [path, contents] of files) {
    await writeFile(resolve(root, path), contents);
  }
}

async function loadReleaseFieldsFromFile(filePath, options) {
  const absPath = resolve(root, filePath);
  if (!existsSync(absPath)) {
    return { commitMessage: options.commitMessage ?? "", notes: options.notes ?? "", exists: false };
  }
  const parsed = parseReleaseNotesFile(await readFile(absPath, "utf8"));
  return {
    commitMessage: options.commitMessage ?? parsed.commitMessage,
    notes: options.notes ?? parsed.notes,
    exists: true,
  };
}

async function promptInteractive(currentVersion, options) {
  const rl = createInterface({ input: process.stdin, output: process.stdout });
  try {
    let mode = options.mode;
    if (!mode) {
      console.log("请选择发布方式:");
      console.log(`  [1] 自动提交并推送到 GitHub（从 ${defaultReleaseNotesFile} 读取 CommitMessage 与 Notes，校验改版本号后自动 commit & push）`);
      console.log("  [2] 仅完成本地校验与版本号同步（运行 fmt/clippy/npm check/单测并改 5 个版本文件，之后由你在其他 Git 软件手动提交推送）");
      while (!mode) {
        const answer = (await rl.question("请输入选项 [1/2]（直接回车默认 1）: ")).trim();
        const candidate = answer || "1";
        if (candidate === "1" || candidate === "2") {
          mode = candidate;
        } else {
          console.error("请输入 1 或 2");
        }
      }
    }

    const suggested = suggestNextPatchVersion(currentVersion);
    let version = options.version;
    while (!version) {
      const answer = (
        await rl.question(`请输入新版本号（当前 ${currentVersion}，直接回车使用 ${suggested}）: `)
      ).trim();
      const candidate = answer || suggested;
      try {
        if (compareVersions(candidate, currentVersion) <= 0) {
          console.error(`新版本 ${candidate} 必须大于当前版本 ${currentVersion}`);
          continue;
        }
        version = candidate;
      } catch (error) {
        console.error(error instanceof Error ? error.message : String(error));
      }
    }

    if (mode === "2") {
      return { mode, version, commitMessage: "", notes: "" };
    }

    const sourceFile = options.notesFile ? resolve(process.cwd(), options.notesFile) : defaultReleaseNotesFile;
    let fields = await loadReleaseFieldsFromFile(sourceFile, options);

    const needsPromptPreview =
      !options.yes &&
      !options.dryRun &&
      options.commitMessage === null &&
      options.notes === null;

    while (needsPromptPreview) {
      const preview = formatReleaseCommit(version, fields.notes, fields.commitMessage);
      console.log(`\n已从 ${options.notesFile ?? defaultReleaseNotesFile} 读取发布字段${fields.exists ? "" : "（文件不存在，将使用默认值）"}:`);
      console.log(`  CommitMessage: ${preview.subject}`);
      console.log(`  Notes:\n${preview.body ? preview.body : "  (空，将使用工作流默认说明)"}`);

      const answer = (
        await rl.question("\n按回车确认使用以上内容；修改文件后输入 r 重新读取；输入 q 取消: ")
      )
        .trim()
        .toLowerCase();
      if (answer === "" || answer === "y") {
        break;
      }
      if (answer === "r") {
        fields = await loadReleaseFieldsFromFile(sourceFile, options);
        continue;
      }
      if (answer === "q" || answer === "n") {
        return { mode, version, commitMessage: fields.commitMessage, notes: fields.notes, cancelled: true };
      }
    }

    return { mode, version, commitMessage: fields.commitMessage, notes: fields.notes, cancelled: false };
  } finally {
    rl.close();
  }
}

async function confirmPublish(summary) {
  console.log("\n=== 发布确认 ===");
  console.log(`仓库分支: ${expectedRepo} (main)`);
  console.log(`版本变更: ${summary.currentVersion} -> ${summary.nextVersion}`);
  console.log(`Commit 标题: ${summary.subject}`);
  console.log(`更新说明:\n${summary.body ? summary.body : "(无正文，将使用工作流默认说明)"}`);
  console.log("\n待提交文件:");
  console.log(summary.statusOutput || "(无文件变更)");

  const rl = createInterface({ input: process.stdin, output: process.stdout });
  try {
    const answer = (await rl.question("\n确认提交并推送到 origin/main 触发 GitHub 打包发布？[Y/n]: "))
      .trim()
      .toLowerCase();
    return answer === "" || answer === "y" || answer === "yes";
  } finally {
    rl.close();
  }
}

async function main() {
  const options = parseReleaseArgs(process.argv.slice(2));
  if (options.help) {
    printHelp();
    return;
  }

  const branch = runCommand("git", ["branch", "--show-current"], { capture: true }).trim();
  if (branch !== "main") {
    throw new Error(`必须在 main 分支执行发布，当前分支为 ${branch || "(detached)"}`);
  }

  const remoteUrl = runCommand("git", ["remote", "get-url", "origin"], { capture: true });
  const slug = parseRemoteSlug(remoteUrl);
  if (slug?.toLowerCase() !== expectedRepo) {
    throw new Error(`origin 必须指向 ${expectedRepo}，当前为 ${remoteUrl.trim()}`);
  }

  const originalFiles = await readVersionFiles();
  const currentVersion = validateVersions(originalFiles);

  if (options.version && compareVersions(options.version, currentVersion) <= 0) {
    throw new Error(`new version ${options.version} must be greater than ${currentVersion}`);
  }

  const {
    mode,
    version: nextVersion,
    commitMessage,
    notes,
    cancelled,
  } = await promptInteractive(currentVersion, options);

  if (cancelled) {
    console.log("已取消发布。");
    return;
  }

  if (!options.skipChecks) {
    if (!options.dryRun) {
      console.log("\n[1/4] 格式化 Rust 代码 (cargo fmt --all)...");
      runCommand("cargo", ["fmt", "--all"]);
    } else {
      console.log("\n[1/4] 检查 Rust 代码格式 (cargo fmt --all -- --check)...");
      runCommand("cargo", ["fmt", "--all", "--", "--check"]);
    }

    console.log("[2/4] 运行 Clippy 检查 (cargo clippy --workspace --all-targets -- -D warnings)...");
    runCommand("cargo", ["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"]);

    console.log("[3/4] 运行前端类型与构建检查 (npm run check)...");
    runNpm(["run", "check"], resolve(root, "apps/desktop"));

    console.log("[4/4] 运行发版脚本单测...");
    runCommand("node", [
      "--test",
      ".github/scripts/desktop-version.test.mjs",
      ".github/scripts/generate-portable-update.test.mjs",
      ".github/scripts/release.test.mjs",
    ]);
  }

  if (options.dryRun) {
    console.log("\n[Dry Run] 校验通过，未修改版本文件，也未提交或推送。");
    console.log(`发布模式: ${mode === "1" ? "1 (自动提交并推送)" : "2 (仅改版本号，手动提交推送)"}`);
    console.log(`计划版本: ${currentVersion} -> ${nextVersion}`);
    if (mode === "1") {
      const commit = formatReleaseCommit(nextVersion, notes, commitMessage);
      console.log(`Commit 标题: ${commit.subject}`);
      console.log(`Commit 正文:\n${commit.body || "(空，将使用工作流默认说明)"}`);
    }
    return;
  }

  const updatedFiles = setVersion(originalFiles, nextVersion);
  await writeVersionFiles(updatedFiles);

  try {
    runCommand("node", [".github/scripts/desktop-version.mjs", "check"]);
    runCommand("git", ["diff", "--check"]);

    const statusOutput = runCommand("git", ["status", "--short"], { capture: true }).trim();
    if (mode === "2") {
      console.log(`\n已完成本地检查，并将 5 个版本文件更新为 ${nextVersion}（${currentVersion} -> ${nextVersion}）。`);
      console.log("当前待提交变更:");
      console.log(statusOutput || "(无文件变更)");
      console.log("\n请在你常用的 Git 软件中提交并推送到 origin/main 即可触发 GitHub 打包发布。");
      console.log("提示：如希望 GitHub Release 页面展示更新说明，可在提交信息正文填写更新说明。");
      return;
    }

    const { subject, body } = formatReleaseCommit(nextVersion, notes, commitMessage);
    if (!options.yes) {
      const confirmed = await confirmPublish({
        currentVersion,
        nextVersion,
        subject,
        body,
        statusOutput,
      });
      if (!confirmed) {
        await writeVersionFiles(originalFiles);
        console.log("已取消发布，并恢复 5 个版本文件。");
        return;
      }
    }

    runCommand("git", ["add", "-A"]);
    const commitArgs = ["commit", "-m", subject];
    if (body) {
      commitArgs.push("-m", body);
    }
    runCommand("git", commitArgs);
    runCommand("git", ["push", "origin", "main"]);

    console.log(`\n发布提交已推送到 origin/main，版本号: ${nextVersion}`);
    console.log(`Actions 进度: https://github.com/${expectedRepo}/actions`);
    console.log(`Releases 页面: https://github.com/${expectedRepo}/releases`);
  } catch (error) {
    await writeVersionFiles(originalFiles);
    throw error;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
