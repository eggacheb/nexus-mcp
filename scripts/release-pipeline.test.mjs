import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("package.mjs exports artifact naming, arg parsing and macOS Info.plist renderer", async () => {
  const mod = await import("./package.mjs");
  assert.equal(typeof mod.parsePackageArgs, "function");
  assert.equal(typeof mod.resolvePackageArtifactNames, "function");
  assert.equal(typeof mod.renderMacOsInfoPlist, "function");

  const parsed = mod.parsePackageArgs(["--stage-only", "--skip-build"]);
  assert.equal(parsed.stageOnly, true);
  assert.equal(parsed.skipBuild, true);
  assert.equal(parsed.smoke, false);

  const names = mod.resolvePackageArtifactNames("0.7.0");
  assert.equal(names.winSetup, "nexus-mcp_0.7.0_x64-setup.exe");
  assert.equal(names.winZip, "nexus-mcp-0.7.0-win64.zip");
  assert.equal(names.winChecksums, "SHA256SUMS.txt");
  assert.equal(names.macZip, "nexus-mcp-0.7.0-darwin-arm64.zip");
  assert.equal(names.macChecksums, "SHA256SUMS-darwin-arm64.txt");
  assert.equal(names.linuxDesktopTarGz, "nexus-mcp-0.7.0-linux-x64.tar.gz");
  assert.equal(names.linuxHeadlessTarGz, "nexus-mcp-headless-0.7.0-linux-x64.tar.gz");
  assert.equal(names.linuxChecksums, "SHA256SUMS-linux-x64.txt");
  assert.equal("winHeadlessZip" in names, false, "Windows 不再产出冗余 headless zip");
  assert.equal("macHeadlessZip" in names, false, "macOS 不再产出冗余 headless zip");

  const plist = mod.renderMacOsInfoPlist("0.7.0");
  assert.match(plist, /<string>com\.nexus-mcp\.desktop<\/string>/);
  assert.match(plist, /<string>0\.7\.0<\/string>/);
  assert.match(plist, /<string>11\.0<\/string>/);
});

test("release.mjs syncVersion updates all 5 manifest categories and hasBuiltArtifacts checks Rust release binaries", async () => {
  const mod = await import("./release.mjs");
  assert.equal(typeof mod.syncVersion, "function");
  assert.equal(typeof mod.hasBuiltArtifacts, "function");

  const tmp = mkdtempSync(path.join(os.tmpdir(), "nexus-release-test-"));
  try {
    mkdirSync(path.join(tmp, "web"), { recursive: true });
    mkdirSync(path.join(tmp, "src-tauri"), { recursive: true });
    for (const crate of ["executor", "hub", "node", "server", "tray"]) {
      mkdirSync(path.join(tmp, "crates", crate), { recursive: true });
      writeFileSync(
        path.join(tmp, "crates", crate, "Cargo.toml"),
        `[package]\nname = "nexus-${crate}"\nversion = "0.7.0"\n`,
        "utf8",
      );
    }
    writeFileSync(path.join(tmp, "package.json"), JSON.stringify({ name: "nexus-mcp", version: "0.7.0" }, null, 2));
    writeFileSync(path.join(tmp, "web", "package.json"), JSON.stringify({ name: "nexus-mcp-web", version: "0.7.0" }, null, 2));
    writeFileSync(path.join(tmp, "src-tauri", "Cargo.toml"), `[package]\nname = "nexus-desktop"\nversion = "0.7.0"\n`, "utf8");
    writeFileSync(path.join(tmp, "src-tauri", "tauri.conf.json"), JSON.stringify({ productName: "Nexus MCP", version: "0.7.0" }, null, 2));

    mod.syncVersion(tmp, "0.8.1");

    assert.equal(JSON.parse(readFileSync(path.join(tmp, "package.json"), "utf8")).version, "0.8.1");
    assert.equal(JSON.parse(readFileSync(path.join(tmp, "web", "package.json"), "utf8")).version, "0.8.1");
    assert.match(readFileSync(path.join(tmp, "src-tauri", "Cargo.toml"), "utf8"), /^version = "0\.8\.1"/m);
    assert.equal(JSON.parse(readFileSync(path.join(tmp, "src-tauri", "tauri.conf.json"), "utf8")).version, "0.8.1");
    for (const crate of ["executor", "hub", "node", "server", "tray"]) {
      assert.match(
        readFileSync(path.join(tmp, "crates", crate, "Cargo.toml"), "utf8"),
        /^version = "0\.8\.1"/m,
      );
    }

    assert.equal(mod.hasBuiltArtifacts(tmp), false);
    mkdirSync(path.join(tmp, "src-tauri", "target", "release"), { recursive: true });
    mkdirSync(path.join(tmp, "crates", "target", "release"), { recursive: true });
    writeFileSync(path.join(tmp, "src-tauri", "target", "release", "nexus-mcp.exe"), "bin");
    writeFileSync(path.join(tmp, "crates", "target", "release", "nexus-server.exe"), "bin");
    assert.equal(mod.hasBuiltArtifacts(tmp), true);
    // 传入期望版本号时，非真实匹配版本（或旧版本）的二进制必须返回 false，防止 --skip-build 误打旧包
    assert.equal(mod.hasBuiltArtifacts(tmp, "0.8.1"), false);
    assert.equal(
      mod.hasBuiltArtifacts(tmp, "0.8.1", () => "nexus-server 0.7.0\n"),
      false,
    );
    assert.equal(
      mod.hasBuiltArtifacts(tmp, "0.8.1", () => "nexus-server 0.8.1\n"),
      true,
    );
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("NSIS, deploy-local, package.json and codemagic.yaml satisfy Ticket 08 contracts", async () => {
  // deploy-fast.mjs removed and aliased in package.json
  assert.equal(existsSync(path.join(root, "scripts", "deploy-fast.mjs")), false);
  const pkg = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));
  assert.equal(pkg.scripts["package"], "node scripts/package.mjs");
  assert.equal(pkg.scripts["package:stage"], "node scripts/package.mjs --stage-only");
  assert.equal(pkg.scripts["package:smoke"], "node scripts/package.mjs --smoke");
  assert.equal(pkg.scripts["deploy:fast"], "node scripts/deploy-local.mjs --skip-smoke");

  // NSIS StopRunningApp includes APP_NODE, validates port 1..65535, scopes termination by NEXUS_INSTDIR (no global taskkill),
  // enforces silent-mode lock check with SetErrorLevel 1 + Abort, and Uninstall cleans up .panel-token
  const nsi = readFileSync(path.join(root, "scripts", "installer", "nexus-mcp.nsi"), "utf8");
  const stopMacro = nsi.slice(nsi.indexOf("!macro StopRunningApp"), nsi.indexOf("!macroend"));
  assert.match(stopMacro, /\$\{APP_NODE\}/);
  assert.doesNotMatch(stopMacro, /taskkill\s+\/F\s+\/IM/i, "禁止全局无范围 taskkill /F /IM 误杀其他目录实例");
  assert.match(stopMacro, /\[int\]\$\$c\.port/, "必须强制转 [int] 校验控制端口防 URI 注入");
  assert.match(stopMacro, /-ge 1 -and \$\$pt -le 65535/, "控制端口必须限定在 1..65535");
  assert.match(stopMacro, /StartsWith\(\$\$d,\[System\.StringComparison\]::OrdinalIgnoreCase\)/, "必须按安装目录前缀过滤待终止进程");
  for (const line of stopMacro.split(/\r?\n/).filter((l) => l.includes("nsExec::ExecToStack"))) {
    assert.ok(line.length < 900, `NSIS 单条 PowerShell 命令须 <900 字符防截断（当前 ${line.length}）`);
  }
  const installSec = nsi.slice(nsi.indexOf('Section "安装"'), nsi.indexOf("SectionEnd"));
  assert.doesNotMatch(installSec, /IfSilent\s+extract_files/, "静默模式 /S 不得跳过文件锁检测直接覆盖");
  assert.match(installSec, /IfSilent 0 prompt_manual_quit[\s\S]*SetErrorLevel 1[\s\S]*Abort/);
  const uninstallSec = nsi.slice(nsi.indexOf('Section "Uninstall"'));
  assert.match(uninstallSec, /Delete "\$INSTDIR\\\.panel-token"/);

  // deploy-local passes targetDir to stopRunningTray, kills nexus-node, tries pwsh.exe first
  const deployLocal = readFileSync(path.join(root, "scripts", "deploy-local.mjs"), "utf8");
  assert.doesNotMatch(deployLocal, /stopRunningTray\(dataDir,\s*logPath\)/);
  assert.match(deployLocal, /stopRunningTray\(dataDir,\s*logPath,\s*targetDir\)/);
  assert.match(deployLocal, /nexus-node/);
  assert.match(deployLocal, /pwsh\.exe/);

  // codemagic.yaml exists, has NO triggering:, lists darwin-arm64 desktop zip only
  const cmPath = path.join(root, "codemagic.yaml");
  assert.equal(existsSync(cmPath), true);
  const cm = readFileSync(cmPath, "utf8");
  assert.doesNotMatch(cm, /^\s*triggering\s*:/m);
  assert.match(cm, /macos-arm64:/);
  assert.match(cm, /release\/nexus-mcp-\*-darwin-arm64\.zip/);
  assert.doesNotMatch(cm, /release\/nexus-mcp-headless-\*-darwin-arm64\.zip/);
  assert.match(cm, /release\/SHA256SUMS-darwin-arm64\.txt/);

  // ADR-0003 (amended): 仅允许 tag-only release.yml，禁止分支 push / PR / schedule / 其他工作流
  const { readdirSync } = await import("node:fs");
  const wfDir = path.join(root, ".github", "workflows");
  assert.equal(existsSync(wfDir), true, "应存在 tag 触发的 .github/workflows/release.yml");
  const wfEntries = readdirSync(wfDir).sort();
  assert.deepEqual(wfEntries, ["release.yml"], "仅允许保留唯一的 release.yml 发版工作流");
  const releaseWf = readFileSync(path.join(wfDir, "release.yml"), "utf8");
  assert.match(releaseWf, /^\s*tags:\s*$/m, "release.yml 必须由 tag 触发");
  assert.match(releaseWf, /["']v\*["']/, "release.yml 必须仅匹配 v* tag");
  assert.doesNotMatch(
    releaseWf,
    /^\s*(pull_request|pull_request_target|branches|schedule|workflow_dispatch)\s*:/m,
    "release.yml 严禁配置分支 push / PR / schedule / workflow_dispatch 触发器",
  );
  assert.match(releaseWf, /windows-latest/);
  assert.match(releaseWf, /macos-14/);
  assert.match(releaseWf, /x86_64-unknown-linux-musl/);
  assert.match(releaseWf, /libwebkit2gtk-4\.1-dev/);
  assert.match(releaseWf, /release\/nexus-mcp-\[0-9\]\*-linux-x64\.tar\.gz/);
  assert.doesNotMatch(releaseWf, /nexus-mcp-headless-\*-win64\.zip/);
  assert.doesNotMatch(releaseWf, /nexus-mcp-headless-\*-darwin-arm64\.zip/);

  // crates/hub VERSION 必须绑定 CARGO_PKG_VERSION，防止发版升级版本后 /health 与面板仍停在旧硬编码号
  const hubTypes = readFileSync(path.join(root, "crates", "hub", "src", "config", "types.rs"), "utf8");
  assert.match(hubTypes, /pub const VERSION:\s*&str\s*=\s*env!\("CARGO_PKG_VERSION"\);/);

  // 所有调用 fetch( 出网的非测试脚本必须显式启用 NODE_USE_ENV_PROXY，防止 Windows 代理环境下拉取远端产物 fetch failed
  const scriptsDir = path.join(root, "scripts");
  for (const entry of readdirSync(scriptsDir)) {
    if (!entry.endsWith(".mjs") || entry.endsWith(".test.mjs")) continue;
    const content = readFileSync(path.join(scriptsDir, entry), "utf8");
    if (/\bfetch\s*\(/.test(content)) {
      assert.match(
        content,
        /NODE_USE_ENV_PROXY/,
        `scripts/${entry} 调用了 fetch() 出网，必须在顶部设置 process.env.NODE_USE_ENV_PROXY = process.env.NODE_USE_ENV_PROXY ?? "1"`,
      );
    }
  }
});

test("deploy-local blocks unsafe local worker fallback, validates CLI args, and avoids unsafe spawn-worker retries", async () => {
  const mod = await import("./deploy-local.mjs");
  assert.equal(typeof mod.shouldBlockUnsafeLocalWorkerFallback, "function");
  assert.equal(typeof mod.shouldRetrySpawnWorker, "function");
  assert.equal(typeof mod.parseArgs, "function");

  const dataDir = "C:\\Users\\Admin\\AppData\\Local\\Programs\\nexus-mcp";
  // 1) 新版执行层权威哨兵 NEXUS_IN_EXECUTOR=1
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "win32",
      env: { NEXUS_IN_EXECUTOR: "1" },
      dataDir,
      allowUnsafeLocalWorker: false,
    }),
    true,
  );
  // 2) 兼容旧版执行层：NEXUS_MCP_CONFIG 指向目标数据目录（大小写不敏感）
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "win32",
      env: { NEXUS_MCP_CONFIG: "c:\\users\\admin\\appdata\\local\\programs\\nexus-mcp\\config.json" },
      dataDir,
      allowUnsafeLocalWorker: false,
    }),
    true,
  );
  // 3) NEXUS_MCP_CONFIG 指向其他隔离目录时不误拦
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "win32",
      env: { NEXUS_MCP_CONFIG: "C:\\tmp\\isolated\\config.json" },
      dataDir,
      allowUnsafeLocalWorker: false,
    }),
    false,
  );
  // 4) 普通终端空 env / 空白 env / 显式放行 / 非 Windows 放行
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "win32",
      env: { NEXUS_IN_EXECUTOR: "   ", NEXUS_MCP_CONFIG: "  " },
      dataDir,
      allowUnsafeLocalWorker: false,
    }),
    false,
  );
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "win32",
      env: { NEXUS_IN_EXECUTOR: "1" },
      dataDir,
      allowUnsafeLocalWorker: true,
    }),
    false,
  );
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "darwin",
      env: { NEXUS_IN_EXECUTOR: "1" },
      dataDir,
      allowUnsafeLocalWorker: false,
    }),
    false,
  );

  // 重试策略：仅 ECONNREFUSED 与 5xx 可重试，4xx / timeout / ECONNRESET / socket hang up 严禁重试
  assert.equal(mod.shouldRetrySpawnWorker({ status: 500 }), true);
  assert.equal(mod.shouldRetrySpawnWorker({ errorMessage: "connect ECONNREFUSED 127.0.0.1:12345" }), true);
  assert.equal(mod.shouldRetrySpawnWorker({ status: 400 }), false);
  assert.equal(mod.shouldRetrySpawnWorker({ status: 403 }), false);
  assert.equal(mod.shouldRetrySpawnWorker({ status: 409 }), false);
  assert.equal(mod.shouldRetrySpawnWorker({ errorMessage: "POST /spawn-worker timeout" }), false);
  assert.equal(mod.shouldRetrySpawnWorker({ errorMessage: "read ECONNRESET" }), false);
  assert.equal(mod.shouldRetrySpawnWorker({ errorMessage: "socket hang up" }), false);

  // 重复拉起阻断：409 冷却与已建连传输异常（timeout/ECONNRESET/socket hang up）禁止本地回退；未建连或明确失败允许回退
  assert.equal(typeof mod.shouldBlockDuplicateLocalWorkerFallback, "function");
  assert.equal(mod.shouldBlockDuplicateLocalWorkerFallback({ status: 409 }), true);
  assert.equal(mod.shouldBlockDuplicateLocalWorkerFallback({ errorMessage: "POST /spawn-worker timeout" }), true);
  assert.equal(mod.shouldBlockDuplicateLocalWorkerFallback({ errorMessage: "read ECONNRESET" }), true);
  assert.equal(mod.shouldBlockDuplicateLocalWorkerFallback({ errorMessage: "socket hang up" }), true);
  assert.equal(mod.shouldBlockDuplicateLocalWorkerFallback({ errorMessage: "connect ECONNREFUSED 127.0.0.1:12345" }), false);
  assert.equal(mod.shouldBlockDuplicateLocalWorkerFallback({ status: 500 }), false);
  assert.equal(mod.shouldBlockDuplicateLocalWorkerFallback({ status: 403 }), false);
  assert.equal(mod.shouldBlockDuplicateLocalWorkerFallback({}), false);

  // CLI 解析与参数校验
  const parsed = mod.parseArgs(["--reuse-stage", "--allow-unsafe-local-worker", "--delay-ms", "2000"]);
  assert.equal(parsed.skipBuild, true);
  assert.equal(parsed.skipSmoke, true);
  assert.equal(parsed.allowUnsafeLocalWorker, true);
  assert.equal(parsed.delayMs, 2000);
  assert.throws(() => mod.parseArgs(["--unknown-flag"]), /未知或缺少参数值的选项/);
  assert.throws(() => mod.parseArgs(["--delay-ms", "not-a-number"]), /非负有限数字/);
});

test("release.mjs CLI passes current branch --target, auto --prerelease for hyphen semver, and tag-pinned macOS install URL", async () => {
  const { execFileSync } = await import("node:child_process");
  const mod = await import("./release.mjs");
  const notes = mod.buildReleaseNotes(
    "2.0.0-alpha.1",
    "nexus-mcp_2.0.0-alpha.1_x64-setup.exe",
    "nexus-mcp-2.0.0-alpha.1-win64.zip",
  );
  assert.match(
    notes,
    /https:\/\/raw\.githubusercontent\.com\/eggacheb\/nexus-mcp\/v2\.0\.0-alpha\.1\/scripts\/install-macos\.sh/,
  );

  const tmp = mkdtempSync(path.join(os.tmpdir(), "nexus-release-cli-test-"));
  try {
    const cleanGitEnv = { ...process.env };
    delete cleanGitEnv.GIT_DIR;
    delete cleanGitEnv.GIT_WORK_TREE;
    delete cleanGitEnv.GIT_INDEX_FILE;

    execFileSync("git", ["init", "-b", "v2-desktop"], { cwd: tmp, env: cleanGitEnv, stdio: "ignore" });
    execFileSync("git", ["config", "user.email", "test@users.noreply.github.com"], {
      cwd: tmp,
      env: cleanGitEnv,
      stdio: "ignore",
    });
    execFileSync("git", ["config", "user.name", "test"], { cwd: tmp, env: cleanGitEnv, stdio: "ignore" });
    writeFileSync(
      path.join(tmp, "package.json"),
      JSON.stringify({ name: "nexus-mcp", version: "2.0.0-alpha.1" }, null, 2),
      "utf8",
    );
    mkdirSync(path.join(tmp, "web"), { recursive: true });
    writeFileSync(
      path.join(tmp, "web", "package.json"),
      JSON.stringify({ name: "nexus-mcp-web", version: "2.0.0-alpha.1" }, null, 2),
      "utf8",
    );
    mkdirSync(path.join(tmp, "src-tauri"), { recursive: true });
    writeFileSync(
      path.join(tmp, "src-tauri", "tauri.conf.json"),
      JSON.stringify({ productName: "Nexus MCP", version: "2.0.0-alpha.1" }, null, 2),
      "utf8",
    );
    writeFileSync(
      path.join(tmp, "src-tauri", "Cargo.toml"),
      `[package]\nname = "nexus-desktop"\nversion = "2.0.0-alpha.1"\n`,
      "utf8",
    );
    for (const crate of ["executor", "hub", "node", "server", "tray"]) {
      mkdirSync(path.join(tmp, "crates", crate), { recursive: true });
      writeFileSync(
        path.join(tmp, "crates", crate, "Cargo.toml"),
        `[package]\nname = "nexus-${crate}"\nversion = "2.0.0-alpha.1"\n`,
        "utf8",
      );
    }
    execFileSync("git", ["add", "."], { cwd: tmp, env: cleanGitEnv, stdio: "ignore" });
    execFileSync("git", ["commit", "-m", "init"], { cwd: tmp, env: cleanGitEnv, stdio: "ignore" });

    const relDir = path.join(tmp, "release");
    mkdirSync(relDir, { recursive: true });
    writeFileSync(path.join(relDir, "nexus-mcp_2.0.0-alpha.1_x64-setup.exe"), "setup");
    writeFileSync(path.join(relDir, "nexus-mcp-2.0.0-alpha.1-win64.zip"), "zip");

    const logFile = path.join(tmp, "gh-calls.jsonl");
    const stubPath = path.join(tmp, "gh-stub.mjs");
    writeFileSync(
      stubPath,
      [
        'import { appendFileSync } from "node:fs";',
        "const args = process.argv.slice(2);",
        `appendFileSync(${JSON.stringify(logFile)}, JSON.stringify(args) + "\\n", "utf8");`,
        'if (args[0] === "release" && args[1] === "view") { process.stdout.write("true\\n"); }',
      ].join("\n"),
      "utf8",
    );

    const env = {
      ...process.env,
      NEXUS_RELEASE_ROOT: tmp,
      NEXUS_GH_STUB: stubPath,
    };
    delete env.NEXUS_GH_MISSING;

    // 1) 创建预发布 Draft：应携带 --target v2-desktop、--prerelease 与 --draft
    execFileSync(process.execPath, [path.join(root, "scripts", "release.mjs"), "--skip-check"], {
      cwd: tmp,
      env,
      stdio: "pipe",
    });

    // 2) 更新 Draft 并转正式发布：不应硬编码回 --target main，仍保留 --target v2-desktop 与 --prerelease
    execFileSync(
      process.execPath,
      [path.join(root, "scripts", "release.mjs"), "--skip-check", "--update-draft", "--publish"],
      {
        cwd: tmp,
        env,
        stdio: "pipe",
      },
    );

    const calls = readFileSync(logFile, "utf8")
      .trim()
      .split(/\r?\n/)
      .map((line) => JSON.parse(line));

    const createCall = calls.find((a) => a[0] === "release" && a[1] === "create");
    assert.ok(createCall, "应调用 gh release create");
    assert.ok(createCall.includes("--draft"), "默认应带 --draft");
    assert.ok(createCall.includes("--prerelease"), "带连字符的语义化版本应自动带 --prerelease");
    const createTargetIdx = createCall.indexOf("--target");
    assert.notEqual(createTargetIdx, -1, "gh release create 应显式传 --target");
    assert.equal(createCall[createTargetIdx + 1], "v2-desktop");

    const editCall = calls.find((a) => a[0] === "release" && a[1] === "edit");
    assert.ok(editCall, "应调用 gh release edit");
    assert.ok(editCall.includes("--prerelease"), "发布预发布版 Draft 时应带 --prerelease");
    const editTargetIdx = editCall.indexOf("--target");
    assert.notEqual(editTargetIdx, -1, "gh release edit 应显式传 --target");
    assert.equal(editCall[editTargetIdx + 1], "v2-desktop");
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("package.mjs builds valid 4-part Windows file version and makensis compiles prerelease 2.0.0-alpha.1 installer", async () => {
  const { execFileSync } = await import("node:child_process");
  const mod = await import("./package.mjs");
  assert.equal(typeof mod.toWindowsFileVersion, "function");
  assert.equal(typeof mod.buildMakensisArgs, "function");

  assert.equal(mod.toWindowsFileVersion("2.0.0-alpha.1"), "2.0.0.0");
  assert.equal(mod.toWindowsFileVersion("2.0.0"), "2.0.0.0");
  assert.equal(mod.toWindowsFileVersion("0.7.3-rc.2"), "0.7.3.0");
  assert.throws(() => mod.toWindowsFileVersion("bad-ver"), /无法转换为 Windows 4 段数字版本号/);
  assert.throws(() => mod.toWindowsFileVersion("70000.0.0"), /超出 0\.\.65535/);

  const nsiScript = path.join(root, "scripts", "installer", "nexus-mcp.nsi");
  const args = mod.buildMakensisArgs({
    version: "2.0.0-alpha.1",
    stageDir: "D:\\stage",
    setupPath: "D:\\out\\setup.exe",
    nsiScript,
  });
  assert.ok(args.includes("/DAPP_VERSION=2.0.0-alpha.1"));
  assert.ok(args.includes("/DAPP_FILE_VERSION=2.0.0.0"));

  const makensis = path.join(root, "build", "tools", "nsis", "nsis-3.11", "makensis.exe");
  if (process.platform === "win32" && existsSync(makensis)) {
    const tmpBase = path.join(root, "build", `tmp-nsis-prerelease-${process.pid}`);
    const tmpStage = path.join(tmpBase, "stage");
    const tmpOut = path.join(tmpBase, "nexus-mcp_2.0.0-alpha.1_x64-setup.exe");
    try {
      mkdirSync(tmpStage, { recursive: true });
      writeFileSync(path.join(tmpStage, "nexus-mcp.exe"), "stub-desktop");
      writeFileSync(path.join(tmpStage, "nexus-server.exe"), "stub-server");
      writeFileSync(path.join(tmpStage, "nexus-node.exe"), "stub-node");
      writeFileSync(path.join(tmpStage, "nexus-executor.exe"), "stub-executor");

      execFileSync(
        makensis,
        mod.buildMakensisArgs({
          version: "2.0.0-alpha.1",
          stageDir: tmpStage,
          setupPath: tmpOut,
          nsiScript,
        }),
        { cwd: root, stdio: "pipe" },
      );
      assert.equal(existsSync(tmpOut), true, "makensis 应成功产出预发布版本号安装包");
    } finally {
      rmSync(tmpBase, { recursive: true, force: true });
    }
  }
});

test("package-linux-wsl.mjs packages exact 2-binary headless tar.gz matching package.mjs and release notes", async () => {
  const mod = await import("./package-linux-wsl.mjs");
  assert.equal(typeof mod.toWslPath, "function");
  assert.equal(typeof mod.buildWslHeadlessScript, "function");

  assert.equal(mod.toWslPath("C:\\repo\\nexus-mcp"), "/mnt/c/repo/nexus-mcp");
  assert.throws(
    () =>
      mod.buildWslHeadlessScript({
        version: '2.0.0"; rm -rf / #',
        wslRepo: "/mnt/c/repo/nexus-mcp",
      }),
    /版本号不合法/,
  );

  const script = mod.buildWslHeadlessScript({
    version: "2.0.0-alpha.1",
    wslRepo: "/mnt/c/repo/nexus-mcp",
    skipBuild: false,
  });

  assert.match(
    script,
    /TARGET_DIR="\$\{XDG_CACHE_HOME:-\$HOME\/\.cache\}\/nexus-mcp-linux-target"/,
    "默认 targetDir 应位于 XDG 缓存目录而非共享 /tmp",
  );
  assert.match(
    script,
    /STAGE_DIR="\$\(mktemp -d "\$\{TMPDIR:-\/tmp\}\/nexus-mcp-linux-stage\.XXXXXX"\)"/,
    "STAGE_DIR 必须由 mktemp -d 创建",
  );
  assert.match(
    script,
    /trap 'rm -rf "\$STAGE_DIR"' EXIT/,
    "STAGE_DIR 必须注册 EXIT 清理 trap",
  );
  assert.doesNotMatch(script, /STAGE_DIR="\/tmp\/nexus-mcp-linux-stage"/);
  assert.match(
    script,
    /cargo build --release --manifest-path crates\/Cargo\.toml --target "x86_64-unknown-linux-musl" -p nexus-server -p nexus-node(?:\s|$)/m,
  );
  assert.match(
    script,
    /tar -czf "release\/nexus-mcp-headless-2\.0\.0-alpha\.1-linux-x64\.tar\.gz" -C "\$STAGE_DIR" nexus-server nexus-node(?:\s|$)/m,
  );
  assert.doesNotMatch(script, /nexus-executor/);
  assert.doesNotMatch(
    script,
    /sha256sum "nexus-mcp-headless-2\.0\.0-alpha\.1-linux-x64\.tar\.gz" > "SHA256SUMS-linux-x64\.txt"/,
    "不得直接重定向覆写整份 SHA256SUMS-linux-x64.txt",
  );
  assert.match(
    script,
    /awk -v target="nexus-mcp-headless-2\.0\.0-alpha\.1-linux-x64\.tar\.gz"/,
    "应按文件名幂等更新 SHA256SUMS-linux-x64.txt 以保留同行其他条目",
  );
  assert.match(script, /mv -f "\$TMP_SUMS" "SHA256SUMS-linux-x64\.txt"/);

  // 显式指定 targetDir 时仍按单引号安全透传
  const customTargetScript = mod.buildWslHeadlessScript({
    version: "2.0.0-alpha.1",
    wslRepo: "/mnt/c/repo/nexus-mcp",
    targetDir: "/var/cache/custom-target",
    skipBuild: true,
  });
  assert.match(customTargetScript, /TARGET_DIR='\/var\/cache\/custom-target'/);
  assert.doesNotMatch(customTargetScript, /cargo build/);
});

test("release.mjs main enforces manifest version sync and only skips build when --skip-build is explicitly passed", async () => {
  const { execFileSync } = await import("node:child_process");
  const mod = await import("./release.mjs");
  assert.equal(typeof mod.parseArgs, "function");
  assert.equal(typeof mod.buildPackageStepArgs, "function");

  assert.equal(mod.parseArgs([]).skipBuild, false);
  assert.equal(mod.parseArgs(["--skip-build"]).skipBuild, true);
  assert.deepEqual(mod.buildPackageStepArgs("/repo", { skipBuild: false }), [
    path.join("/repo", "scripts", "package.mjs"),
  ]);
  assert.deepEqual(mod.buildPackageStepArgs("/repo", { skipBuild: true }), [
    path.join("/repo", "scripts", "package.mjs"),
    "--skip-build",
  ]);

  const releaseSrc = readFileSync(path.join(root, "scripts", "release.mjs"), "utf8");
  assert.doesNotMatch(
    releaseSrc,
    /freshReleaseBins/,
    "release.mjs 主流程严禁基于 mtime 自动注入 --skip-build 复用陈旧构建产物",
  );

  // 清单版本不一致时，release.mjs 主流程必须立即失败退出（即使带 --skip-check）
  const tmp = mkdtempSync(path.join(os.tmpdir(), "nexus-release-mismatch-"));
  try {
    writeFileSync(
      path.join(tmp, "package.json"),
      JSON.stringify({ name: "nexus-mcp", version: "2.1.0" }, null, 2),
      "utf8",
    );
    mkdirSync(path.join(tmp, "web"), { recursive: true });
    writeFileSync(
      path.join(tmp, "web", "package.json"),
      JSON.stringify({ name: "nexus-mcp-web", version: "2.0.9" }, null, 2),
      "utf8",
    );
    assert.throws(
      () =>
        execFileSync(
          process.execPath,
          [path.join(root, "scripts", "release.mjs"), "--skip-check"],
          {
            cwd: tmp,
            env: { ...process.env, NEXUS_RELEASE_ROOT: tmp, NEXUS_GH_MISSING: "1" },
            encoding: "utf8",
            stdio: "pipe",
          },
        ),
      (err) => {
        const stderr = String(err?.stderr ?? "");
        assert.match(stderr, /清单版本号未与 package\.json \(2\.1\.0\) 同步/);
        return true;
      },
    );
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("NSIS StopRunningApp macro sends valid JSON POST /quit and waits for running binary to exit before overwrite", async () => {
  const { execFileSync, spawn } = await import("node:child_process");
  const http = await import("node:http");

  const makensis = path.join(root, "build", "tools", "nsis", "nsis-3.11", "makensis.exe");
  if (process.platform !== "win32" || !existsSync(makensis)) return;

  const nsiRaw = readFileSync(path.join(root, "scripts", "installer", "nexus-mcp.nsi"), "utf8");
  const macroStart = nsiRaw.indexOf("!macro StopRunningApp");
  const macroEnd = nsiRaw.indexOf("!macroend", macroStart);
  assert.notEqual(macroStart, -1, "应找到 StopRunningApp 宏");
  assert.notEqual(macroEnd, -1, "应找到 StopRunningApp 结束标记");
  const stopMacroBlock = nsiRaw.slice(macroStart, macroEnd + "!macroend".length);
  const psExecLine = stopMacroBlock.split(/\r?\n/).find((l) => l.includes("Invoke-RestMethod"));
  assert.ok(psExecLine, "StopRunningApp 应包含 Invoke-RestMethod /quit 调用");
  assert.ok(
    psExecLine.length < 900,
    `NSIS 默认 NSIS_MAX_STRLEN=1024，PowerShell 命令长度须 <900 防截断（当前 ${psExecLine.length}）`,
  );

  const tmpBase = path.join(root, "build", `tmp-nsis-quit-${process.pid}`);
  const instDir = path.join(tmpBase, "inst");
  const stageDir = path.join(tmpBase, "stage");
  const probeExe = path.join(tmpBase, "probe-quit.exe");
  mkdirSync(instDir, { recursive: true });
  mkdirSync(stageDir, { recursive: true });

  // 使用不存在于宿主在线环境的独立测试进程名，模拟 taskkill 按默认名无法代劳、必须靠 /quit 自行退出的高权限旧托盘场景
  const testAppExe = `nexus-quit-probe-${process.pid}.exe`;
  const pingBin = path.join(process.env.SystemRoot || "C:\\Windows", "System32", "ping.exe");
  const runningExePath = path.join(instDir, testAppExe);
  writeFileSync(runningExePath, readFileSync(pingBin));
  writeFileSync(path.join(stageDir, testAppExe), "new-version-payload");

  const probeNsiPath = path.join(tmpBase, "probe-quit.nsi");
  const probeNsi = [
    "Unicode true",
    '!define APP_EXE "nexus-nonexistent-app-probe.exe"',
    '!define APP_SERVER "nexus-nonexistent-srv-probe.exe"',
    '!define APP_NODE "nexus-nonexistent-node-probe.exe"',
    '!define APP_EXECUTOR "nexus-nonexistent-exec-probe.exe"',
    `OutFile "${probeExe}"`,
    "RequestExecutionLevel user",
    "SilentInstall silent",
    `InstallDir "${instDir}"`,
    stopMacroBlock,
    'Section "InstallProbe"',
    '  !insertmacro StopRunningApp "false"',
    '  SetOutPath "$INSTDIR"',
    "  SetOverwrite on",
    `  File "${path.join(stageDir, testAppExe)}"`,
    "SectionEnd",
  ].join("\r\n");
  writeFileSync(probeNsiPath, probeNsi, "utf8");
  execFileSync(makensis, ["/INPUTCHARSET", "UTF8", probeNsiPath], { cwd: root, stdio: "pipe" });

  let child = null;
  let receivedQuit = null;
  const srv = http.createServer((req, res) => {
    let body = "";
    req.setEncoding("utf8");
    req.on("data", (chunk) => {
      body += chunk;
    });
    req.on("end", () => {
      receivedQuit = {
        method: req.method,
        url: req.url,
        token: req.headers["x-tray-token"],
        body,
      };
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end('{"ok":true,"includeTunnel":false}');
      // 模拟托盘收到 /quit 返回 200 后异步执行优雅停机（耗时 ~1.8s 超过旧版硬编码 1.5s），随后退出释放 exe 文件锁
      setTimeout(() => {
        try {
          child?.kill();
        } catch {
          // ignore
        }
      }, 1800);
    });
  });

  await new Promise((resolve) => srv.listen(0, "127.0.0.1", resolve));
  const addr = srv.address();
  const port = typeof addr === "object" && addr ? addr.port : 0;

  try {
    child = spawn(runningExePath, ["-n", "30", "127.0.0.1"], {
      stdio: "ignore",
      windowsHide: true,
    });
    writeFileSync(
      path.join(instDir, ".tray-control.json"),
      JSON.stringify({ port, token: "tray_quit_secret_tok", pid: child.pid }),
      "utf8",
    );

    await new Promise((resolve, reject) => {
      const installer = spawn(probeExe, ["/S"], {
        cwd: tmpBase,
        stdio: "ignore",
        windowsHide: true,
      });
      const timer = setTimeout(() => {
        try {
          installer.kill();
        } catch {
          // ignore
        }
        reject(new Error("probe-quit.exe /S 超时（>15s）"));
      }, 15000);
      installer.on("error", (err) => {
        clearTimeout(timer);
        reject(err);
      });
      installer.on("exit", (code) => {
        clearTimeout(timer);
        if (code === 0) resolve();
        else reject(new Error(`probe-quit.exe 退出码异常：${code}`));
      });
    });

    assert.ok(receivedQuit, "StopRunningApp 必须向 .tray-control.json 控制端口发送 POST /quit");
    assert.equal(receivedQuit.method, "POST");
    assert.equal(receivedQuit.url, "/quit");
    assert.equal(receivedQuit.token, "tray_quit_secret_tok");
    assert.deepEqual(JSON.parse(receivedQuit.body), { includeTunnel: false });
    assert.equal(
      readFileSync(runningExePath, "utf8"),
      "new-version-payload",
      "StopRunningApp 应等待旧进程退出释放文件锁后再写入新二进制",
    );
  } finally {
    try {
      child?.kill();
    } catch {
      // ignore
    }
    await new Promise((resolve) => srv.close(() => resolve()));
    // 等待内核释放子进程句柄后再清理临时目录
    await new Promise((resolve) => setTimeout(resolve, 200));
    rmSync(tmpBase, { recursive: true, force: true });
  }
});

test("release.mjs --dry-run 与 deploy-local.mjs --dry-run 零副作用只读预演，并校验 musl 静态声明与 4 产物矩阵", async () => {
  const { execFileSync } = await import("node:child_process");
  const { createHash } = await import("node:crypto");
  const releaseMod = await import("./release.mjs");
  const wslMod = await import("./package-linux-wsl.mjs");
  const deployMod = await import("./deploy-local.mjs");

  // 1) 发布说明、WSL 打包脚本与 README.md 一致声明 musl 全静态 Linux 无头包且不含 Win/macOS 冗余 headless 包，且真实仓库 9 份清单版本完全一致
  const realPkgVer = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")).version;
  assert.deepEqual(releaseMod.checkManifestVersionSync(root, realPkgVer), {
    ok: true,
    mismatched: [],
  });
  const notes = releaseMod.buildReleaseNotes(
    "2.0.0-alpha.1",
    "nexus-mcp_2.0.0-alpha.1_x64-setup.exe",
    "nexus-mcp-2.0.0-alpha.1-win64.zip",
  );
  assert.match(notes, /x86_64-unknown-linux-musl/);
  assert.match(notes, /nexus-mcp-2\.0\.0-alpha\.1-linux-x64\.tar\.gz/);
  assert.doesNotMatch(notes, /nexus-mcp-headless-[^\s]+-win64\.zip/);
  assert.doesNotMatch(notes, /nexus-mcp-headless-[^\s]+-darwin-arm64\.zip/);
  const wslScript = wslMod.buildWslHeadlessScript({
    version: "2.0.0-alpha.1",
    wslRepo: "/mnt/d/repo",
    targetDir: "/tmp/t",
  });
  assert.match(wslScript, /x86_64-unknown-linux-musl/);
  assert.match(wslScript, /CC_x86_64_unknown_linux_musl/);
  const readmeText = readFileSync(path.join(root, "README.md"), "utf8");
  assert.match(readmeText, /x86_64-unknown-linux-musl/, "README.md 应声明 Linux 无头包采用 x86_64-unknown-linux-musl 全静态构建");
  assert.match(readmeText, /nexus-mcp-<版本>-linux-x64\.tar\.gz/, "README.md 应列出 Linux 桌面端产物");
  assert.doesNotMatch(readmeText, /nexus-mcp-headless-[^\s]+-win64\.zip/);
  assert.doesNotMatch(readmeText, /nexus-mcp-headless-[^\s]+-darwin-arm64\.zip/);

  // 校验 NOTICE 中列出的所有本地源码相对路径均真实存在（防模块拆目录后路径漂移）
  const noticeText = readFileSync(path.join(root, "NOTICE"), "utf8");
  const noticePaths = [...noticeText.matchAll(/^-\s+(crates\/[^\s(]+)/gm)].map((m) => m[1]);
  assert.ok(noticePaths.length >= 4, "NOTICE 应列出至少 4 条 crates/ 派生路径");
  for (const rel of noticePaths) {
    assert.equal(existsSync(path.join(root, rel)), true, `NOTICE 引用的路径不存在: ${rel}`);
  }

  // 2) release.mjs --dry-run：不改写任何清单或 SHA256SUMS.txt，不调用 gh release create/upload/edit，且检出跨平台 Draft 产物滞后警告
  const tmpRel = mkdtempSync(path.join(os.tmpdir(), "nexus-release-dryrun-"));
  try {
    const cleanGitEnv = { ...process.env };
    delete cleanGitEnv.GIT_DIR;
    delete cleanGitEnv.GIT_WORK_TREE;
    delete cleanGitEnv.GIT_INDEX_FILE;

    execFileSync("git", ["init", "-b", "v2-desktop"], { cwd: tmpRel, env: cleanGitEnv, stdio: "ignore" });
    execFileSync("git", ["config", "user.email", "test@users.noreply.github.com"], {
      cwd: tmpRel,
      env: cleanGitEnv,
      stdio: "ignore",
    });
    execFileSync("git", ["config", "user.name", "test"], { cwd: tmpRel, env: cleanGitEnv, stdio: "ignore" });
    const pkgRaw = `${JSON.stringify({ name: "nexus-mcp", version: "2.0.0-alpha.1" }, null, 2)}\n`;
    writeFileSync(path.join(tmpRel, "package.json"), pkgRaw, "utf8");
    mkdirSync(path.join(tmpRel, "web"), { recursive: true });
    writeFileSync(
      path.join(tmpRel, "web", "package.json"),
      `${JSON.stringify({ name: "nexus-mcp-web", version: "2.0.0-alpha.1" }, null, 2)}\n`,
      "utf8",
    );
    execFileSync("git", ["add", "."], { cwd: tmpRel, env: cleanGitEnv, stdio: "ignore" });
    execFileSync("git", ["commit", "-m", "init"], { cwd: tmpRel, env: cleanGitEnv, stdio: "ignore" });
    const tmpHead = execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: tmpRel,
      env: cleanGitEnv,
      encoding: "utf8",
    }).trim();
    writeFileSync(path.join(tmpRel, ".git", "last-check-ok"), `${tmpHead}\n`, "utf8");

    const relDir = path.join(tmpRel, "release");
    mkdirSync(relDir, { recursive: true });
    const setupBuf = Buffer.from("win-setup-v2");
    const winZipBuf = Buffer.from("win-zip-v2");
    writeFileSync(path.join(relDir, "nexus-mcp_2.0.0-alpha.1_x64-setup.exe"), setupBuf);
    writeFileSync(path.join(relDir, "nexus-mcp-2.0.0-alpha.1-win64.zip"), winZipBuf);
    const sha = (b) => createHash("sha256").update(b).digest("hex");
    const sumsOriginal = [
      `${sha(setupBuf)}  nexus-mcp_2.0.0-alpha.1_x64-setup.exe`,
      `${sha(winZipBuf)}  nexus-mcp-2.0.0-alpha.1-win64.zip`,
    ].join("\n") + "\n";
    writeFileSync(path.join(relDir, "SHA256SUMS.txt"), sumsOriginal, "utf8");

    const ghLog = path.join(tmpRel, "gh-dry.jsonl");
    const stubPath = path.join(tmpRel, "gh-dry-stub.mjs");
    writeFileSync(
      stubPath,
      [
        'import { appendFileSync } from "node:fs";',
        "const args = process.argv.slice(2);",
        `appendFileSync(${JSON.stringify(ghLog)}, JSON.stringify(args) + "\\n", "utf8");`,
        'if (args[0] === "release" && args[1] === "view") {',
        '  process.stdout.write(JSON.stringify({',
        '    tagName: "v2.0.0-alpha.1", isDraft: true, isPrerelease: true, targetCommitish: "v2-desktop",',
        '    assets: [',
        '      { name: "nexus-mcp_2.0.0-alpha.1_x64-setup.exe", size: 10, updatedAt: "2026-12-22T06:40:14Z" },',
        '      { name: "nexus-mcp-2.0.0-alpha.1-darwin-arm64.zip", size: 20, updatedAt: "2026-12-22T06:17:11Z" }',
        '    ]',
        '  }));',
        "}",
      ].join("\n"),
      "utf8",
    );

    const out = execFileSync(
      process.execPath,
      [path.join(root, "scripts", "release.mjs"), "2.0.0-alpha.2", "--update-draft", "--publish", "--dry-run"],
      {
        cwd: tmpRel,
        env: { ...process.env, NEXUS_RELEASE_ROOT: tmpRel, NEXUS_GH_STUB: stubPath },
        encoding: "utf8",
        stdio: "pipe",
      },
    );
    const report = JSON.parse(out.trim());
    assert.equal(report.dryRun, true);
    assert.equal(
      report.checkStamp?.fresh,
      false,
      "传入新 targetVersion 时 syncVersion 会改写清单，即使当前干净 HEAD 有印章也不得在 --dry-run 误报 checkStamp.fresh=true",
    );
    assert.equal(report.willRunCheck, true, "传入新 targetVersion 且未传 --skip-check 时 willRunCheck 应为 true");
    assert.equal(report.manifestSyncOk, false, "预演指定新版本号或缺失清单时应报告清单尚未同步");

    const skipCheckOut = execFileSync(
      process.execPath,
      [path.join(root, "scripts", "release.mjs"), "--force-check", "--skip-check", "--dry-run"],
      {
        cwd: tmpRel,
        env: { ...process.env, NEXUS_RELEASE_ROOT: tmpRel, NEXUS_GH_STUB: stubPath },
        encoding: "utf8",
        stdio: "pipe",
      },
    );
    const skipReport = JSON.parse(skipCheckOut.trim());
    assert.equal(skipReport.willRunCheck, false, "--skip-check 时 willRunCheck 必须为 false");
    assert.equal(
      skipReport.warnings.some((w) => w.includes("触发全量 npm run check")),
      false,
      "--skip-check 时不得误告警将触发全量 npm run check",
    );
    assert.ok(
      report.mismatchedManifests.some((m) => m.actual === "<missing>"),
      "缺失 Cargo.toml / tauri.conf.json 时不得静默跳过，应标记为 <missing>",
    );
    assert.equal(readFileSync(path.join(tmpRel, "package.json"), "utf8"), pkgRaw, "--dry-run 严禁改写 package.json");
    assert.equal(readFileSync(path.join(relDir, "SHA256SUMS.txt"), "utf8"), sumsOriginal, "--dry-run 严禁改写 SHA256SUMS.txt");

    const ghCalls = readFileSync(ghLog, "utf8")
      .trim()
      .split(/\r?\n/)
      .map((l) => JSON.parse(l));
    assert.equal(
      ghCalls.some((a) => a[0] === "release" && ["create", "upload", "edit"].includes(a[1])),
      false,
      "--dry-run 严禁触发 gh release create/upload/edit 写操作",
    );
    assert.ok(
      Array.isArray(report.warnings) && report.warnings.length > 0,
      "存在缺失或跨平台不一致产物时应输出 warnings",
    );
  } finally {
    rmSync(tmpRel, { recursive: true, force: true });
  }

  // 3) deploy-local.mjs --dry-run：只读计算二进制哈希差异与切换模式，不泄露托盘控制 token，不写文件也不发切换请求
  const tmpDep = mkdtempSync(path.join(os.tmpdir(), "nexus-deploy-dryrun-"));
  try {
    const stageDir = path.join(tmpDep, "stage");
    const targetDir = path.join(tmpDep, "target");
    mkdirSync(stageDir, { recursive: true });
    mkdirSync(targetDir, { recursive: true });
    const trayName = deployMod.binName("nexus-mcp");
    const srvName = deployMod.binName("nexus-server");
    const nodeName = deployMod.binName("nexus-node");
    const execName = deployMod.binName("nexus-executor");
    writeFileSync(path.join(stageDir, trayName), "tray-same");
    writeFileSync(path.join(targetDir, trayName), "tray-same");
    writeFileSync(path.join(stageDir, srvName), "server-new");
    writeFileSync(path.join(targetDir, srvName), "server-old");
    writeFileSync(path.join(stageDir, nodeName), "node-new");
    writeFileSync(path.join(stageDir, execName), "exec-same");
    writeFileSync(path.join(targetDir, execName), "exec-same");
    writeFileSync(
      path.join(targetDir, ".tray-control.json"),
      JSON.stringify({ port: 54321, pid: 999999, token: "SUPER_SECRET_TRAY_TOKEN_DO_NOT_PRINT" }),
      "utf8",
    );

    const parsed = deployMod.parseArgs(["--dry-run", "--target", targetDir, "--stage-dir", stageDir]);
    assert.equal(parsed.dryRun, true);

    const depOut = execFileSync(
      process.execPath,
      [path.join(root, "scripts", "deploy-local.mjs"), "--dry-run", "--target", targetDir, "--stage-dir", stageDir],
      { cwd: root, encoding: "utf8", stdio: "pipe" },
    );
    assert.ok(!depOut.includes("SUPER_SECRET_TRAY_TOKEN_DO_NOT_PRINT"), "--dry-run 输出严禁泄露控制令牌");
    const depReport = JSON.parse(depOut.trim());
    assert.equal(depReport.dryRun, true);
    assert.equal(depReport.stageReady, true);
    assert.equal(depReport.plannedMode, "in-place");
    assert.equal(readFileSync(path.join(targetDir, srvName), "utf8"), "server-old", "--dry-run 严禁覆盖目标二进制");

    const emptyStage = path.join(tmpDep, "empty-stage");
    mkdirSync(emptyStage, { recursive: true });
    const unbuiltOut = execFileSync(
      process.execPath,
      [path.join(root, "scripts", "deploy-local.mjs"), "--dry-run", "--target", targetDir, "--stage-dir", emptyStage],
      { cwd: root, encoding: "utf8", stdio: "pipe" },
    );
    const unbuiltReport = JSON.parse(unbuiltOut.trim());
    assert.equal(unbuiltReport.stageReady, false);
    assert.equal(unbuiltReport.plannedMode, "needs-stage-build", "未构建暂存目录时不得误报 noop");
  } finally {
    rmSync(tmpDep, { recursive: true, force: true });
  }
});
