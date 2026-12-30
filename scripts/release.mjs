/**
 * 本地发布与发布说明辅助脚本（支持本地一键发版与 tag 触发的 GitHub Actions 发版）：
 *   node scripts/release.mjs [<semver>] [--subtitle <主题>] [--highlights-file <路径>] [--publish] [--update-draft] [--skip-check] [--skip-build] [--dry-run] [--print-notes]
 *
 * 流程：
 *   1. 若传入 <semver>，校验并同步更新 5 类版本号（package.json、web/package.json、src-tauri/Cargo.toml、src-tauri/tauri.conf.json、crates/{executor,hub,node,server,tray}/Cargo.toml）；
 *   2. 跑全量 npm run check（复用 .git/last-check-ok）→ npm run package → npm run package:smoke（--skip-check 仅测试隔离用）；
 *   3. 为 release/ 下的 Windows 安装包与桌面绿色包生成 SHA256SUMS.txt；
 *   4. 检测本机 gh CLI 登录态：可用时调用 gh release create（默认 --draft，人工核验后传 --publish 直发）；
 *      不可用时打印产物清单与手动上传命令并以退出码 0 结束。
 *   5. 传入 --print-notes 时跨平台只读输出标准化 Release Notes（供 tag 触发的 GitHub Actions 发版复用）。
 */
import { execFileSync, execSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

function fail(message) {
  console.error(`发布失败：${message}`);
  process.exit(1);
}

function step(title) {
  console.log(`\n== ${title}`);
}

export function parseArgs(argv) {
  let targetVersion = "";
  let subtitle = "";
  let highlightsFile = "";
  let targetRef = "";
  let prerelease = false;
  let publish = false;
  let updateDraft = false;
  let skipCheck = false;
  let skipBuild = false;
  let forceCheck = false;
  let dryRun = false;
  let printNotes = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--publish") {
      publish = true;
    } else if (arg === "--prerelease") {
      prerelease = true;
    } else if (arg === "--update-draft") {
      updateDraft = true;
    } else if (arg === "--skip-check") {
      skipCheck = true;
    } else if (arg === "--skip-build") {
      skipBuild = true;
    } else if (arg === "--force-check") {
      forceCheck = true;
    } else if (arg === "--dry-run") {
      dryRun = true;
    } else if (arg === "--print-notes") {
      printNotes = true;
    } else if (arg === "--target") {
      if (i + 1 >= argv.length) fail("参数 --target 缺少取值");
      targetRef = argv[++i].trim();
      if (!targetRef || targetRef.startsWith("-")) fail(`参数 --target 取值不合法：${targetRef || "<空>"}`);
    } else if (arg === "--subtitle") {
      if (i + 1 >= argv.length) fail("参数 --subtitle 缺少取值");
      subtitle = argv[++i].trim();
    } else if (arg === "--highlights-file") {
      if (i + 1 >= argv.length) fail("参数 --highlights-file 缺少取值");
      highlightsFile = argv[++i].trim();
    } else if (arg.startsWith("-")) {
      fail(`未知参数：${arg}`);
    } else if (!targetVersion) {
      targetVersion = arg.trim();
    } else {
      fail(`多余的位置参数：${arg}`);
    }
  }
  return {
    targetVersion,
    subtitle,
    highlightsFile,
    targetRef,
    prerelease,
    publish,
    updateDraft,
    skipCheck,
    skipBuild,
    forceCheck,
    dryRun,
    printNotes,
  };
}

export function buildPackageStepArgs(root, { skipBuild = false } = {}) {
  const pkgArgs = [path.join(root, "scripts", "package.mjs")];
  if (skipBuild) {
    pkgArgs.push("--skip-build");
  }
  return pkgArgs;
}

function resolveGitTarget(root, explicitTarget) {
  if (explicitTarget) return explicitTarget;
  const cleanEnv = { ...process.env };
  delete cleanEnv.GIT_DIR;
  delete cleanEnv.GIT_WORK_TREE;
  delete cleanEnv.GIT_INDEX_FILE;
  try {
    const branch = execFileSync("git", ["rev-parse", "--abbrev-ref", "HEAD"], {
      cwd: root,
      env: cleanEnv,
      encoding: "utf8",
      stdio: "pipe",
    }).trim();
    if (branch && branch !== "HEAD") return branch;
    const sha = execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: root,
      env: cleanEnv,
      encoding: "utf8",
      stdio: "pipe",
    }).trim();
    if (sha) return sha;
  } catch {
    // 非 git 目录回退 main
  }
  return "main";
}

/** 工作区干净且 .git/last-check-ok 与当前 HEAD 一致时返回 fresh=true，免重复跑 55s 全量检查 */
export function isCheckStampFresh(root) {
  try {
    const cleanEnv = { ...process.env };
    delete cleanEnv.GIT_DIR;
    delete cleanEnv.GIT_WORK_TREE;
    delete cleanEnv.GIT_INDEX_FILE;
    const status = execFileSync("git", ["status", "--porcelain"], {
      cwd: root,
      env: cleanEnv,
      encoding: "utf8",
      stdio: "pipe",
    }).trim();
    if (status) return { fresh: false };
    const gitDirRaw = execFileSync("git", ["rev-parse", "--git-dir"], {
      cwd: root,
      env: cleanEnv,
      encoding: "utf8",
      stdio: "pipe",
    }).trim();
    const gitDir = path.isAbsolute(gitDirRaw) ? gitDirRaw : path.resolve(root, gitDirRaw);
    const stampPath = path.join(gitDir, "last-check-ok");
    if (!existsSync(stampPath)) return { fresh: false };
    const stamp = readFileSync(stampPath, "utf8").trim();
    const head = execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: root,
      env: cleanEnv,
      encoding: "utf8",
      stdio: "pipe",
    }).trim();
    return stamp && stamp === head ? { fresh: true, head } : { fresh: false, head };
  } catch {
    return { fresh: false };
  }
}

export function hasBuiltArtifacts(root, expectedVersion = "", probeServerVersion = null) {
  const serverExe = path.join(root, "crates", "target", "release", "nexus-server.exe");
  const bins = [
    path.join(root, "src-tauri", "target", "release", "nexus-mcp.exe"),
    serverExe,
  ];
  if (!bins.every((b) => existsSync(b))) return false;
  const want = String(expectedVersion ?? "").trim();
  if (!want) return true;

  try {
    const rawOut =
      typeof probeServerVersion === "function"
        ? String(probeServerVersion(serverExe) ?? "")
        : execFileSync(serverExe, ["--version"], {
            cwd: root,
            encoding: "utf8",
            timeout: 5000,
            stdio: "pipe",
            windowsHide: true,
          });
    const tokens = rawOut.trim().split(/\s+/);
    return tokens[tokens.length - 1] === want;
  } catch {
    return false;
  }
}

const MANIFEST_JSON_RELS = [
  "package.json",
  path.join("web", "package.json"),
  path.join("src-tauri", "tauri.conf.json"),
];

const MANIFEST_CARGO_RELS = [
  path.join("src-tauri", "Cargo.toml"),
  path.join("crates", "executor", "Cargo.toml"),
  path.join("crates", "hub", "Cargo.toml"),
  path.join("crates", "node", "Cargo.toml"),
  path.join("crates", "server", "Cargo.toml"),
  path.join("crates", "tray", "Cargo.toml"),
];

export function checkManifestVersionSync(root, expectedVersion) {
  const mismatched = [];
  for (const rel of MANIFEST_JSON_RELS) {
    const p = path.join(root, rel);
    if (!existsSync(p)) {
      mismatched.push({ file: rel.replace(/\\/g, "/"), actual: "<missing>" });
      continue;
    }
    try {
      const ver = String(JSON.parse(readFileSync(p, "utf8"))?.version ?? "").trim();
      if (ver !== expectedVersion) mismatched.push({ file: rel.replace(/\\/g, "/"), actual: ver });
    } catch {
      mismatched.push({ file: rel.replace(/\\/g, "/"), actual: "<parse_error>" });
    }
  }
  for (const rel of MANIFEST_CARGO_RELS) {
    const p = path.join(root, rel);
    if (!existsSync(p)) {
      mismatched.push({ file: rel.replace(/\\/g, "/"), actual: "<missing>" });
      continue;
    }
    const raw = readFileSync(p, "utf8");
    const m = /^version\s*=\s*"([^"]+)"/m.exec(raw);
    const ver = m ? m[1].trim() : "";
    if (ver !== expectedVersion) mismatched.push({ file: rel.replace(/\\/g, "/"), actual: ver });
  }
  return { ok: mismatched.length === 0, mismatched };
}

export function syncVersion(root, nextVersion) {
  if (!SEMVER_RE.test(nextVersion)) {
    fail(`版本号格式不合法（需为语义化版本如 0.8.0）：${nextVersion}`);
  }

  // 1. package.json & 2. web/package.json & 4. src-tauri/tauri.conf.json
  for (const rel of MANIFEST_JSON_RELS) {
    const jsonPath = path.join(root, rel);
    if (!existsSync(jsonPath)) continue;
    const parsed = JSON.parse(readFileSync(jsonPath, "utf8"));
    parsed.version = nextVersion;
    writeFileSync(jsonPath, `${JSON.stringify(parsed, null, 2)}\n`, "utf8");
  }

  // 3. src-tauri/Cargo.toml & 5. crates/{executor,hub,node,server,tray}/Cargo.toml
  for (const rel of MANIFEST_CARGO_RELS) {
    const cargoPath = path.join(root, rel);
    if (!existsSync(cargoPath)) continue;
    const raw = readFileSync(cargoPath, "utf8");
    const updated = raw.replace(/^version\s*=\s*"[^"]+"/m, `version = "${nextVersion}"`);
    writeFileSync(cargoPath, updated, "utf8");
  }
}

function sha256File(filePath) {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function runGh(args, cwd) {
  const stub = process.env.NEXUS_GH_STUB?.trim();
  if (stub) {
    return execFileSync(process.execPath, [stub, ...args], {
      cwd,
      encoding: "utf8",
      stdio: "pipe",
    });
  }
  return execFileSync("gh", args, {
    cwd,
    encoding: "utf8",
    stdio: "pipe",
  });
}

function isGhReady(cwd) {
  if (process.env.NEXUS_GH_MISSING === "1") return false;
  try {
    runGh(["auth", "status"], cwd);
    return true;
  } catch {
    return false;
  }
}

export function buildReleaseNotes(version, setupName, zipName, options = {}) {
  const tag = `v${version}`;
  const macZipName = `nexus-mcp-${version}-darwin-arm64.zip`;
  const subtitle = String(options.subtitle ?? "").trim();
  const highlights = String(options.highlights ?? "").trim();
  const header = subtitle ? `## nexus-mcp ${tag} — ${subtitle}` : `## nexus-mcp ${tag}`;
  const lines = [header, ""];
  if (highlights) {
    if (/^###\s+/m.test(highlights)) {
      lines.push(highlights, "");
    } else {
      lines.push("### 更新亮点", highlights, "");
    }
  }
  lines.push(
    "### Windows (x64)",
    "- **Windows 安装包**：`" + setupName + "`（默认推荐，按用户安装，装完自动打开桌面工作台）",
    "- **绿色便携版**：`" + zipName + "`（解压双击 `nexus-mcp.exe`）",
    "- **校验和**：`SHA256SUMS.txt`",
    "",
    "> 首次运行如遇 Windows SmartScreen 拦截，点「更多信息 → 仍要运行」即可。",
    "",
    "### macOS (Apple Silicon / darwin-arm64)",
    "- **推荐（免 Gatekeeper 拦截，终端一键安装到 `~/Applications/Nexus MCP.app`）**：",
    "  ```sh",
    `  curl -fsSL https://raw.githubusercontent.com/eggacheb/nexus-mcp/${tag}/scripts/install-macos.sh | NEXUS_VERSION=${version} sh`,
    "  ```",
    "- **手动下载**：`" + macZipName + "`（校验和见 `SHA256SUMS-darwin-arm64.txt`）。由于采用免费 ad-hoc 签名，浏览器直接下载后如遇 macOS Gatekeeper 拦截，请执行一次放行命令：",
    "  ```sh",
    '  xattr -dr com.apple.quarantine "$HOME/Applications/Nexus MCP.app"',
    "  ```",
    "",
    "### Linux (x64 桌面端 & Headless 无头服务端)",
    `- **桌面工作台**：\`nexus-mcp-${version}-linux-x64.tar.gz\`（含 \`nexus-mcp\` + \`nexus-server\` + 图标与 \`.desktop\` 入口）`,
    `- **无头精简包**：\`nexus-mcp-headless-${version}-linux-x64.tar.gz\`（含 \`nexus-server\` + \`nexus-node\`，\`x86_64-unknown-linux-musl\` 全静态构建，无 glibc 版本限制）`,
    "- **校验和**：`SHA256SUMS-linux-x64.txt`",
  );
  return lines.join("\n");
}

function parseChecksumMap(sumsPath) {
  const map = new Map();
  if (!existsSync(sumsPath)) return map;
  for (const line of readFileSync(sumsPath, "utf8").split(/\r?\n/)) {
    const m = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line.trim());
    if (m) map.set(m[2].trim(), m[1].toLowerCase());
  }
  return map;
}

function runReleaseDryRun({
  root,
  version,
  targetVersion,
  resolvedTarget,
  isPrerelease,
  publish,
  updateDraft,
  skipCheck,
  skipBuild,
  forceCheck,
}) {
  const tag = `v${version}`;
  const manifestCheck = checkManifestVersionSync(root, version);
  const stamp = !forceCheck && !targetVersion ? isCheckStampFresh(root) : { fresh: false };
  const willRunCheck = !skipCheck && !stamp.fresh;
  const builtWinBinariesFresh = hasBuiltArtifacts(root, version);
  const releaseDir = path.join(root, "release");

  const specs = [
    { platform: "win64", name: `nexus-mcp_${version}_x64-setup.exe`, sums: "SHA256SUMS.txt" },
    { platform: "win64", name: `nexus-mcp-${version}-win64.zip`, sums: "SHA256SUMS.txt" },
    { platform: "darwin-arm64", name: `nexus-mcp-${version}-darwin-arm64.zip`, sums: "SHA256SUMS-darwin-arm64.txt" },
    { platform: "linux-x64", name: `nexus-mcp-${version}-linux-x64.tar.gz`, sums: "SHA256SUMS-linux-x64.txt" },
    { platform: "linux-x64", name: `nexus-mcp-headless-${version}-linux-x64.tar.gz`, sums: "SHA256SUMS-linux-x64.txt" },
  ];
  const sumsCache = new Map();
  const getSums = (sName) => {
    if (!sumsCache.has(sName)) {
      sumsCache.set(sName, parseChecksumMap(path.join(releaseDir, sName)));
    }
    return sumsCache.get(sName);
  };

  const warnings = [];
  if (!manifestCheck.ok) {
    warnings.push(
      `清单版本号尚未同步至 ${version}: ${manifestCheck.mismatched.map((m) => `${m.file}=${m.actual}`).join(", ")}`,
    );
  }
  if (willRunCheck) {
    warnings.push("当前工作区未命中最新 .git/last-check-ok 印章（或指定了新版本号 / --force-check），正式打包前将触发全量 npm run check");
  }

  const localArtifacts = specs.map((sp) => {
    const full = path.join(releaseDir, sp.name);
    if (!existsSync(full)) {
      warnings.push(`本地 release/ 缺少产物 (${sp.platform}): ${sp.name}`);
      return { platform: sp.platform, name: sp.name, exists: false };
    }
    const st = statSync(full);
    const sha256 = sha256File(full);
    const recorded = getSums(sp.sums).get(sp.name) ?? null;
    const checksumMatches = recorded === sha256;
    if (!checksumMatches) {
      warnings.push(`本地校验和文件 ${sp.sums} 未记录或与 ${sp.name} 实际 SHA-256 不一致`);
    }
    return {
      platform: sp.platform,
      name: sp.name,
      exists: true,
      size: st.size,
      mtime: new Date(st.mtimeMs).toISOString(),
      mtimeMs: st.mtimeMs,
      sha256,
      checksumFile: sp.sums,
      checksumMatches,
    };
  });

  let remoteRelease = null;
  const ghReady = isGhReady(root);
  if (ghReady) {
    try {
      const rawView = runGh(
        [
          "release",
          "view",
          tag,
          "--json",
          "tagName,isDraft,isPrerelease,targetCommitish,assets",
        ],
        root,
      ).trim();
      if (rawView.startsWith("{")) {
        remoteRelease = JSON.parse(rawView);
      } else if (rawView === "true" || rawView === "false") {
        remoteRelease = { tagName: tag, isDraft: rawView === "true", assets: [] };
      }
    } catch {
      remoteRelease = null;
    }
  }

  if (updateDraft) {
    warnings.push(
      "--update-draft 仅重编并覆盖上传 Windows 产物与 SHA256SUMS.txt；若包含跨平台代码变更，请确认同步重编并上传 darwin-arm64 与 linux-x64 产物",
    );
    if (remoteRelease && remoteRelease.isDraft === false) {
      warnings.push(`远端 Release ${tag} 已处于正式发布态 (isDraft=false)，--update-draft 将拒绝覆盖`);
    }
  }

  if (Array.isArray(remoteRelease?.assets) && remoteRelease.assets.length > 0) {
    const times = remoteRelease.assets
      .map((a) => Date.parse(a.updatedAt ?? a.createdAt ?? ""))
      .filter((t) => Number.isFinite(t));
    if (times.length >= 2 && Math.max(...times) - Math.min(...times) > 10 * 60 * 1000) {
      warnings.push(
        `远端 Release ${tag} 现有资产更新时间跨度超过 10 分钟，可能存在跨平台产物代码基线不一致`,
      );
    }
  }

  const action = updateDraft
    ? publish
      ? "update-draft-and-publish"
      : "update-draft"
    : publish
      ? "create-published"
      : "create-draft";

  console.log(
    JSON.stringify(
      {
        ok: true,
        dryRun: true,
        action,
        version,
        requestedVersion: targetVersion || null,
        tag,
        target: resolvedTarget,
        isPrerelease,
        ghReady,
        manifestSyncOk: manifestCheck.ok,
        mismatchedManifests: manifestCheck.mismatched,
        checkStamp: stamp,
        willRunCheck,
        willSkipBuild: Boolean(skipBuild),
        builtWinBinariesFresh,
        localArtifacts: localArtifacts.map(({ mtimeMs: _m, ...rest }) => rest),
        remoteRelease,
        warnings,
      },
      null,
      2,
    ),
  );
}

function main() {
  const hasTestRoot = Boolean(process.env.NEXUS_RELEASE_ROOT?.trim());
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const root = hasTestRoot
    ? path.resolve(process.env.NEXUS_RELEASE_ROOT.trim())
    : path.resolve(scriptDir, "..");

  const {
    targetVersion,
    subtitle,
    highlightsFile,
    targetRef: explicitTarget,
    prerelease,
    publish,
    updateDraft,
    skipCheck,
    skipBuild,
    forceCheck,
    dryRun,
    printNotes,
  } = parseArgs(process.argv.slice(2));

  let highlights = "";
  if (highlightsFile) {
    const resolvedHighlights = path.isAbsolute(highlightsFile)
      ? highlightsFile
      : path.resolve(root, highlightsFile);
    if (!existsSync(resolvedHighlights)) {
      fail(`找不到更新亮点文件：${resolvedHighlights}`);
    }
    highlights = readFileSync(resolvedHighlights, "utf8").trim();
  }

  if (printNotes) {
    const pkgPath = path.join(root, "package.json");
    if (!existsSync(pkgPath)) fail(`找不到 ${pkgPath}`);
    const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
    const effectiveVer = targetVersion || String(pkg.version ?? "").trim();
    if (!SEMVER_RE.test(effectiveVer)) {
      fail(`版本号格式不合法：${effectiveVer}`);
    }
    const setupName = `nexus-mcp_${effectiveVer}_x64-setup.exe`;
    const zipName = `nexus-mcp-${effectiveVer}-win64.zip`;
    console.log(buildReleaseNotes(effectiveVer, setupName, zipName, { subtitle, highlights }));
    return;
  }

  if (process.platform !== "win32" && !hasTestRoot) {
    fail(
      `scripts/release.mjs 本地打包发布仅支持 Windows（或使用 --print-notes 输出发布说明）；三平台正式发版请推送 v* tag 触发 GitHub Actions，或手动通过 Codemagic 构建 macOS 产物。`,
    );
  }

  if (dryRun) {
    const pkgPath = path.join(root, "package.json");
    if (!existsSync(pkgPath)) fail(`找不到 ${pkgPath}`);
    const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
    const effectiveVer = targetVersion || String(pkg.version ?? "").trim();
    if (!SEMVER_RE.test(effectiveVer)) {
      fail(`版本号格式不合法：${effectiveVer}`);
    }
    const resolvedTarget = resolveGitTarget(root, explicitTarget);
    const isPrerelease = prerelease || effectiveVer.includes("-");
    runReleaseDryRun({
      root,
      version: effectiveVer,
      targetVersion,
      resolvedTarget,
      isPrerelease,
      publish,
      updateDraft,
      skipCheck,
      skipBuild,
      forceCheck,
    });
    return;
  }

  if (targetVersion) {
    step(`同步版本号到 ${targetVersion}`);
    syncVersion(root, targetVersion);
  }

  const pkgPath = path.join(root, "package.json");
  if (!existsSync(pkgPath)) fail(`找不到 ${pkgPath}`);
  const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
  const version = String(pkg.version ?? "").trim();
  if (!SEMVER_RE.test(version)) {
    fail(`package.json 中的版本号不合法：${version}`);
  }

  const manifestSync = checkManifestVersionSync(root, version);
  if (!manifestSync.ok) {
    const details = manifestSync.mismatched.map((m) => `${m.file}=${m.actual}`).join(", ");
    fail(`清单版本号未与 package.json (${version}) 同步：${details}`);
  }

  if (!skipCheck) {
    const stamp = !forceCheck && !targetVersion ? isCheckStampFresh(root) : { fresh: false };
    if (stamp.fresh) {
      step(`HEAD ${stamp.head} 已通过全量 npm run check，跳过重复检查`);
    } else {
      step("执行全量本地检查（npm run check）");
      execSync("npm run check", { cwd: root, stdio: "inherit" });
    }

    const pkgArgs = buildPackageStepArgs(root, { skipBuild });
    step(
      `打包 NSIS 安装包与桌面绿色包（scripts/package.mjs${skipBuild ? " --skip-build" : ""}）`,
    );
    execFileSync(process.execPath, pkgArgs, { cwd: root, stdio: "inherit" });

    step("验证打包产物冒烟（npm run package:smoke）");
    execSync("npm run package:smoke", { cwd: root, stdio: "inherit" });
  }

  const releaseDir = path.join(root, "release");
  const setupName = `nexus-mcp_${version}_x64-setup.exe`;
  const zipName = `nexus-mcp-${version}-win64.zip`;
  const setupPath = path.join(releaseDir, setupName);
  const zipPath = path.join(releaseDir, zipName);

  for (const file of [setupPath, zipPath]) {
    if (!existsSync(file)) fail(`缺少发布产物：${file}`);
  }

  step("生成 SHA256SUMS.txt");
  const setupSha = sha256File(setupPath);
  const zipSha = sha256File(zipPath);
  const sumsPath = path.join(releaseDir, "SHA256SUMS.txt");
  writeFileSync(
    sumsPath,
    `${setupSha}  ${setupName}\n${zipSha}  ${zipName}\n`,
    "utf8",
  );

  const tag = `v${version}`;
  const resolvedTarget = resolveGitTarget(root, explicitTarget);
  const isPrerelease = prerelease || version.includes("-");
  const notes = buildReleaseNotes(version, setupName, zipName, { subtitle, highlights });
  const uploadFiles = [setupPath, zipPath, sumsPath];

  const ghArgs = [
    "release",
    "create",
    tag,
    ...uploadFiles,
    "--title",
    `nexus-mcp ${tag}`,
    "--notes",
    notes,
    "--target",
    resolvedTarget,
    ...(isPrerelease ? ["--prerelease"] : []),
    ...(publish ? [] : ["--draft"]),
  ];

  const uploadArgs = ["release", "upload", tag, ...uploadFiles, "--clobber"];
  const editArgs = [
    "release",
    "edit",
    tag,
    "--draft=false",
    "--target",
    resolvedTarget,
    ...(isPrerelease ? ["--prerelease"] : []),
  ];

  if (!isGhReady(root)) {
    console.log(`\n本地发布产物已就绪（未检测到已登录的 gh CLI，已跳过自动上传）：`);
    console.log(`- 安装包:   ${setupPath}`);
    console.log(`- 绿色包:   ${zipPath}`);
    console.log(`- 校验和:   ${sumsPath}`);
    console.log(`\n安装并登录 GitHub CLI 后，可手动执行：`);
    const quoteArg = (a) => (/[\s"]/.test(a) ? `"${a.replace(/"/g, '\\"')}"` : a);
    if (updateDraft) {
      console.log(`  gh ${uploadArgs.map(quoteArg).join(" ")}`);
      if (publish) {
        console.log(`  gh ${editArgs.map(quoteArg).join(" ")}`);
      }
    } else {
      console.log(
        `  gh release create ${quoteArg(tag)} ${quoteArg(setupPath)} ${quoteArg(zipPath)} ${quoteArg(sumsPath)} --title ${quoteArg(`nexus-mcp ${tag}`)} --target ${quoteArg(resolvedTarget)}${isPrerelease ? " --prerelease" : ""}${publish ? "" : " --draft"}`,
      );
    }
    return;
  }

  if (updateDraft) {
    step(`校验目标 Release ${tag} 处于 Draft 状态`);
    let isDraft = "";
    try {
      isDraft = runGh(["release", "view", tag, "--json", "isDraft", "--jq", ".isDraft"], root).trim();
    } catch (error) {
      const stderr = String(error?.stderr ?? "").trim();
      fail(`查询 Release ${tag} 状态失败：${stderr || error?.message || String(error)}`);
    }
    if (isDraft !== "true") {
      fail(`目标 Release ${tag} 不是 Draft（isDraft=${isDraft || "unknown"}），拒绝覆盖已发布版本。`);
    }
    step(`覆盖上传 Windows 产物到 Draft Release ${tag}`);
    const uploadOut = runGh(uploadArgs, root);
    if (uploadOut.trim()) console.log(uploadOut.trim());
    if (publish) {
      step(`将 Draft Release ${tag} 转为发布态（target=${resolvedTarget}）`);
      const pubOut = runGh(editArgs, root);
      if (pubOut.trim()) console.log(pubOut.trim());
    }
    console.log(`\n完成：${tag}（${publish ? "已更新 Windows 产物并发布" : "已更新 Draft Release 中的 Windows 产物"}）`);
    return;
  }

  step(`调用 gh 创建 GitHub Release（${publish ? "正式发布" : "Draft 草稿"}）`);
  const out = runGh(ghArgs, root);
  if (out.trim()) console.log(out.trim());
  console.log(`\n完成：${tag}（${publish ? "已发布" : "Draft 草稿，请在 GitHub 网页核对后点击 Publish"}）`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
