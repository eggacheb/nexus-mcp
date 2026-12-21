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
  assert.equal(names.winHeadlessZip, "nexus-mcp-headless-0.7.0-win64.zip");
  assert.equal(names.macZip, "nexus-mcp-0.7.0-darwin-arm64.zip");
  assert.equal(names.macHeadlessZip, "nexus-mcp-headless-0.7.0-darwin-arm64.zip");
  assert.equal(names.linuxHeadlessTarGz, "nexus-mcp-headless-0.7.0-linux-x64.tar.gz");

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
    writeFileSync(path.join(tmp, "crates", "target", "release", "nexus-node.exe"), "bin");
    writeFileSync(path.join(tmp, "crates", "target", "release", "nexus-executor.exe"), "bin");
    assert.equal(mod.hasBuiltArtifacts(tmp), true);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

test("NSIS, deploy-local, package.json and codemagic.yaml satisfy Ticket 08 contracts", () => {
  // deploy-fast.mjs removed and aliased in package.json
  assert.equal(existsSync(path.join(root, "scripts", "deploy-fast.mjs")), false);
  const pkg = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8"));
  assert.equal(pkg.scripts["package"], "node scripts/package.mjs");
  assert.equal(pkg.scripts["package:stage"], "node scripts/package.mjs --stage-only");
  assert.equal(pkg.scripts["package:smoke"], "node scripts/package.mjs --smoke");
  assert.equal(pkg.scripts["deploy:fast"], "node scripts/deploy-local.mjs --skip-smoke");

  // NSIS StopRunningApp includes APP_NODE
  const nsi = readFileSync(path.join(root, "scripts", "installer", "nexus-mcp.nsi"), "utf8");
  const stopMacro = nsi.slice(nsi.indexOf("!macro StopRunningApp"), nsi.indexOf("!macroend"));
  assert.match(stopMacro, /taskkill \/F \/IM \$\{APP_NODE\}/);

  // deploy-local passes targetDir to stopRunningTray, kills nexus-node, tries pwsh.exe first
  const deployLocal = readFileSync(path.join(root, "scripts", "deploy-local.mjs"), "utf8");
  assert.doesNotMatch(deployLocal, /stopRunningTray\(dataDir,\s*logPath\)/);
  assert.match(deployLocal, /stopRunningTray\(dataDir,\s*logPath,\s*targetDir\)/);
  assert.match(deployLocal, /nexus-node/);
  assert.match(deployLocal, /pwsh\.exe/);

  // codemagic.yaml exists, has NO triggering:, lists both desktop & headless darwin-arm64 zips
  const cmPath = path.join(root, "codemagic.yaml");
  assert.equal(existsSync(cmPath), true);
  const cm = readFileSync(cmPath, "utf8");
  assert.doesNotMatch(cm, /^\s*triggering\s*:/m);
  assert.match(cm, /macos-arm64:/);
  assert.match(cm, /release\/nexus-mcp-\*-darwin-arm64\.zip/);
  assert.match(cm, /release\/nexus-mcp-headless-\*-darwin-arm64\.zip/);
  assert.match(cm, /release\/SHA256SUMS-darwin-arm64\.txt/);

  // ADR-0003: no .github/workflows
  assert.equal(existsSync(path.join(root, ".github", "workflows")), false);
});

test("deploy-local blocks unsafe local worker fallback inside nexus-executor on Windows", async () => {
  const mod = await import("./deploy-local.mjs");
  assert.equal(typeof mod.shouldBlockUnsafeLocalWorkerFallback, "function");

  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "win32",
      env: { NEXUS_OUTPUT_DIR: "C:\\tmp\\nexus-out" },
      allowUnsafeLocalWorker: false,
    }),
    true,
  );
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "win32",
      env: {},
      allowUnsafeLocalWorker: false,
    }),
    false,
  );
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "win32",
      env: { NEXUS_OUTPUT_DIR: "C:\\tmp\\nexus-out" },
      allowUnsafeLocalWorker: true,
    }),
    false,
  );
  assert.equal(
    mod.shouldBlockUnsafeLocalWorkerFallback({
      platform: "darwin",
      env: { NEXUS_OUTPUT_DIR: "/tmp/nexus-out" },
      allowUnsafeLocalWorker: false,
    }),
    false,
  );
});
