import { execFileSync } from "node:child_process";
import { readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { createInterface } from "node:readline/promises";
import { fileURLToPath, pathToFileURL } from "node:url";
import { compareVersions, setVersion, validateVersions } from "./desktop-version.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));
const expectedRepo = "hchcx/cursor-byok";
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

export function formatReleaseCommit(version, notes) {
  const subject = `chore(release): bump desktop to ${version}`;
  const body = notes?.trim() ?? "";
  return { subject, body };
}

export function parseReleaseArgs(argv) {
  const options = {
    version: null,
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
    } else if (arg === "--version" || arg === "-v") {
      const value = argv[index + 1];
      if (!value || value.startsWith("-")) throw new Error(`${arg} requires a value`);
      options.version = value.trim();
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
  .\\release.ps1 [-Version 1.0.5] [-Notes "..."] [-NotesFile notes.md] [-SkipChecks] [-DryRun] [-Yes]
  node .github/scripts/release.mjs [--version 1.0.5] [--notes "..."] [--notes-file notes.md] [--skip-checks] [--dry-run] [--yes]

流程:
  1. 校验当前在 main 分支且 origin 指向 ${expectedRepo}
  2. 交互式确认新版本号（默认 patch +1）和更新说明
  3. 自动运行 cargo fmt、clippy、前端 check 及发版脚本单测
  4. 同步更新 5 个版本文件，提交并推送到 origin/main 触发 GitHub Windows 打包发布`);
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

async function promptInteractive(currentVersion, options) {
  const rl = createInterface({ input: process.stdin, output: process.stdout });
  try {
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

    let notes = options.notes;
    if (options.notesFile !== null) {
      notes = await readFile(resolve(process.cwd(), options.notesFile), "utf8");
    } else if (notes === null) {
      console.log("请输入更新说明（每行一条；输入空行或单独一行 END / . 结束；首行直接回车使用默认说明）:");
      const lines = [];
      while (true) {
        let line;
        try {
          line = await rl.question(lines.length === 0 ? "> " : "  ");
        } catch {
          break;
        }
        const trimmed = line.trim();
        if (trimmed === "" || trimmed === "." || trimmed.toUpperCase() === "END") {
          break;
        }
        lines.push(line);
      }
      notes = lines.join("\n").trim();
    }

    return { version, notes };
  } finally {
    rl.close();
  }
}

async function confirmPublish(summary) {
  console.log("\n=== 发布确认 ===");
  console.log(`仓库分支: ${expectedRepo} (main)`);
  console.log(`版本变更: ${summary.currentVersion} -> ${summary.nextVersion}`);
  console.log(`更新说明:\n${summary.notes ? summary.notes : "(默认说明: Cursor BYOK v" + summary.nextVersion + ")"}`);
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

  const { version: nextVersion, notes } = await promptInteractive(currentVersion, options);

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
    runCommand("node", ["--test", ".github/scripts/desktop-version.test.mjs", ".github/scripts/generate-portable-update.test.mjs", ".github/scripts/release.test.mjs"]);
  }

  if (options.dryRun) {
    const commit = formatReleaseCommit(nextVersion, notes);
    console.log("\n[Dry Run] 校验通过，未修改版本文件，也未提交或推送。");
    console.log(`计划版本: ${currentVersion} -> ${nextVersion}`);
    console.log(`Commit 标题: ${commit.subject}`);
    console.log(`Commit 正文:\n${commit.body || "(空，将使用工作流默认说明)"}`);
    return;
  }

  const updatedFiles = setVersion(originalFiles, nextVersion);
  await writeVersionFiles(updatedFiles);

  try {
    runCommand("node", [".github/scripts/desktop-version.mjs", "check"]);
    runCommand("git", ["diff", "--check"]);

    const statusOutput = runCommand("git", ["status", "--short"], { capture: true }).trim();
    if (!options.yes) {
      const confirmed = await confirmPublish({
        currentVersion,
        nextVersion,
        notes,
        statusOutput,
      });
      if (!confirmed) {
        await writeVersionFiles(originalFiles);
        console.log("已取消发布，并恢复 5 个版本文件。");
        return;
      }
    }

    const { subject, body } = formatReleaseCommit(nextVersion, notes);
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
