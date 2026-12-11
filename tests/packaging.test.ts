import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { configFilePath, loadConfig } from "../src/config.js";
import { appRoot, isPackaged } from "../src/paths.js";
import { VERSION } from "../src/version.js";
import { projectRoot } from "./support/server.js";

const TOUCHED = ["NEXUS_MCP_CONFIG", "NEXUS_MCP_TOKEN", "NEXUS_MCP_ROOT", "NEXUS_MCP_PORT"] as const;

describe("打包与配置优先级", () => {
  let dir = "";
  const saved = new Map<string, string | undefined>();

  beforeEach(() => {
    for (const key of TOUCHED) {
      saved.set(key, process.env[key]);
      delete process.env[key];
    }
    dir = mkdtempSync(path.join(os.tmpdir(), "nexus-mcp-pkg-"));
    process.env.NEXUS_MCP_CONFIG = path.join(dir, "config.json");
  });

  afterEach(() => {
    for (const key of TOUCHED) {
      const value = saved.get(key);
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    saved.clear();
    rmSync(dir, { recursive: true, force: true });
  });

  function configFile(): string {
    return process.env.NEXUS_MCP_CONFIG as string;
  }

  function writeConfig(body: Record<string, unknown>): void {
    writeFileSync(configFile(), `${JSON.stringify(body, null, 2)}\n`, "utf8");
  }

  it("版本号只有一处来源，且与 package.json 一致", () => {
    const pkg = JSON.parse(readFileSync(path.join(projectRoot, "package.json"), "utf8")) as {
      version: string;
    };
    expect(VERSION).toBe(pkg.version);
  });

  it("NSIS 安装脚本与 Rust 执行器包的许可证元数据均与仓库整体 AGPL-3.0 一致", () => {
    const nsi = readFileSync(
      path.join(projectRoot, "scripts", "installer", "nexus-mcp.nsi"),
      "utf8",
    );
    expect(nsi).toContain('VIAddVersionKey "LegalCopyright" "AGPL-3.0"');
    expect(nsi).not.toContain('"Apache-2.0"');

    const cargoToml = readFileSync(
      path.join(projectRoot, "crates", "executor", "Cargo.toml"),
      "utf8",
    );
    expect(cargoToml).toContain('license = "AGPL-3.0"');
    expect(cargoToml).not.toContain('"Apache-2.0"');

    const trayCargoToml = readFileSync(
      path.join(projectRoot, "crates", "tray", "Cargo.toml"),
      "utf8",
    );
    expect(trayCargoToml).toContain('license = "AGPL-3.0"');
    expect(nsi).toContain("nexus-server.exe");
    expect(nsi).not.toContain("启动.cmd");
  });

  it("NSIS 脚本覆盖安装与卸载优先优雅退出托盘、清理残留并保留用户数据，且 README 已切向用户三步上手", () => {
    const nsi = readFileSync(
      path.join(projectRoot, "scripts", "installer", "nexus-mcp.nsi"),
      "utf8",
    );
    expect(nsi).toContain(".tray-control.json");
    expect(nsi).toContain("/quit");
    expect(nsi).toContain("$SMSTARTUP\\${APP_NAME}.lnk");
    expect(nsi).toContain("${APP_EXE}.prev");
    expect(nsi).toContain("${APP_SERVER}.prev");
    expect(nsi).toContain("${APP_EXECUTOR}.prev");
    expect(nsi).toContain("${APP_EXE}.old");
    expect(nsi).not.toMatch(/Delete\s+"\$INSTDIR\\config\.json"/i);
    expect(nsi).not.toMatch(/Delete\s+"\$INSTDIR\\oauth-store\.json"/i);
    expect(nsi).not.toMatch(/Delete\s+"\$INSTDIR\\sessions-store\.json"/i);
    expect(nsi).not.toMatch(/RMDir\s+\/r\s+"\$INSTDIR\\workspace"/i);

    const readme = readFileSync(path.join(projectRoot, "README.md"), "utf8");
    expect(readme).not.toContain("启动.cmd");
    expect(readme).not.toContain("nexus-mcp.vbs");
    expect(readme).toContain("Releases");
    expect(readme).toContain("SmartScreen");
    expect(readme).toContain("临时隧道");
    expect(readme).toContain("Tailscale Funnel");
    expect(readme).toContain("命名隧道");
  });

  it("首次运行缺配置时生成默认配置，不抛错", () => {
    expect(existsSync(configFile())).toBe(false);

    const config = loadConfig();

    expect(existsSync(configFile())).toBe(true);
    const written = JSON.parse(readFileSync(configFile(), "utf8")) as {
      token?: string;
      port?: number;
      panelPort?: number;
      root?: string;
    };
    // 令牌必须随机且够长，否则打包版默认不带鉴权
    expect(written.token).toMatch(/^[0-9a-f]{32}$/);
    expect(config.token).toBe(written.token);
    expect(written.port).toBe(8787);
    expect(written.panelPort).toBe(8788);
    expect(path.isAbsolute(written.root as string)).toBe(true);
  });

  it("环境变量优先于同目录 config.json", () => {
    writeConfig({ root: projectRoot, port: 9123, token: "file-token", shell: "auto" });
    const envRoot = path.join(dir, "env-root");
    process.env.NEXUS_MCP_TOKEN = "env-token";
    process.env.NEXUS_MCP_PORT = "9321";
    process.env.NEXUS_MCP_ROOT = envRoot;

    const config = loadConfig();

    expect(config.token).toBe("env-token");
    expect(config.port).toBe(9321);
    expect(config.panelPort).toBe(9322);
    expect(config.root).toBe(path.resolve(envRoot));
  });

  it("没有环境变量时回落到 config.json 的值", () => {
    writeConfig({ root: projectRoot, port: 9123, token: "file-token", shell: "auto" });

    const config = loadConfig();

    expect(config.token).toBe("file-token");
    expect(config.port).toBe(9123);
    expect(config.panelPort).toBe(9124);
    expect(config.root).toBe(projectRoot);
  });

  it("空字符串环境变量按未设置处理", () => {
    writeConfig({ root: projectRoot, token: "file-token", shell: "auto" });
    process.env.NEXUS_MCP_TOKEN = "";

    expect(loadConfig().token).toBe("file-token");
  });

  it("文件里缺的字段回落到内置默认值", () => {
    writeConfig({ root: projectRoot, shell: "auto" });

    const config = loadConfig();

    expect(config.port).toBe(8787);
    expect(config.panelPort).toBe(8788);
    expect(config.maxOutputBytes).toBe(64 * 1024);
    expect(config.defaultTimeoutMs).toBe(45_000);
    expect(config.commandPolicy).toEqual({ allow: [], deny: [], onUnmatched: "deny" });
  });

  it("loadConfig 拒绝端口推导越界、同端口冲突、非法 NEXUS_MCP_PORT 与含空白的 token", () => {
    // 1) port=65535 且未显式指定 panelPort 时，默认推导 65536 越界应报错
    writeConfig({ root: projectRoot, port: 65535, shell: "auto" });
    expect(() => loadConfig()).toThrow(/panelPort|65535/);

    // 显式指定合法 panelPort 时允许 port=65535
    writeConfig({ root: projectRoot, port: 65535, panelPort: 65534, shell: "auto" });
    expect(loadConfig().panelPort).toBe(65534);

    // 2) port 与 panelPort 相同时拒绝
    writeConfig({ root: projectRoot, port: 8788, panelPort: 8788, shell: "auto" });
    expect(() => loadConfig()).toThrow(/相同|冲突|panelPort/);

    // 3) 非空但非法的 NEXUS_MCP_PORT 不静默吞错
    writeConfig({ root: projectRoot, port: 8787, shell: "auto" });
    process.env.NEXUS_MCP_PORT = "70000";
    expect(() => loadConfig()).toThrow(/NEXUS_MCP_PORT/);
    delete process.env.NEXUS_MCP_PORT;

    // 4) 纯空白或含空白字符的 token 拒绝（避免开启 OAuth 却令 Bearer 恒失败）
    writeConfig({ root: projectRoot, token: "   ", shell: "auto" });
    expect(() => loadConfig()).toThrow(/token/);
    writeConfig({ root: projectRoot, token: "bad token", shell: "auto" });
    expect(() => loadConfig()).toThrow(/token/);
  });

  it("NEXUS_MCP_CONFIG 指定的路径优先于程序根目录", () => {
    expect(configFilePath()).toBe(path.resolve(configFile()));
    expect(configFilePath()).not.toBe(path.join(appRoot, "config.json"));
  });

  it("没有 NEXUS_MCP_CONFIG 时，配置取程序根目录的 config.json", () => {
    const saved = process.env.NEXUS_MCP_CONFIG;
    delete process.env.NEXUS_MCP_CONFIG;
    try {
      expect(configFilePath()).toBe(path.join(appRoot, "config.json"));
    } finally {
      process.env.NEXUS_MCP_CONFIG = saved;
    }
  });

  it("开发态不判定为打包，程序根目录就是仓库根", () => {
    expect(isPackaged).toBe(false);
    expect(appRoot).toBe(projectRoot);
  });

  it("macOS 打包态将 dataDir 与日志目录收口至 Application Support，Windows 保持与 appRoot 一致", async () => {
    const { dataDir, resolveDefaultDataDir } = await import("../src/paths.js");
    const { resolveLogDir } = await import("../src/log.js");

    expect(dataDir).toBe(appRoot);
    const macAppDir = "/Users/dev/Applications/Nexus MCP.app/Contents/MacOS";
    const macData = resolveDefaultDataDir({
      platform: "darwin",
      packaged: true,
      appRootDir: macAppDir,
      homeDir: "/Users/dev",
    });
    expect(macData).toBe("/Users/dev/Library/Application Support/nexus-mcp");
    expect(macData).not.toContain("Nexus MCP.app");

    // 开发态沿用仓库根
    expect(
      resolveDefaultDataDir({
        platform: "darwin",
        packaged: false,
        appRootDir: "/Users/dev/code/nexus-mcp",
        homeDir: "/Users/dev",
      }),
    ).toBe("/Users/dev/code/nexus-mcp");

    // Windows 打包态保持 dataDir === appRoot
    expect(
      resolveDefaultDataDir({
        platform: "win32",
        packaged: true,
        appRootDir: "C:\\Users\\dev\\AppData\\Local\\Programs\\nexus-mcp",
        homeDir: "C:\\Users\\dev",
      }),
    ).toBe("C:\\Users\\dev\\AppData\\Local\\Programs\\nexus-mcp");

    // macOS 打包态未设 NEXUS_MCP_CONFIG 时日志落在 Application Support/nexus-mcp/logs
    expect(
      resolveLogDir({
        env: {},
        packaged: true,
        rootDir: macAppDir,
        dataDir: macData,
      }),
    ).toBe(path.join(macData, "logs"));
  });

  it("macOS 打包清单、install-macos.sh 与 codemagic.yaml 符合 ADR-0014 与 ADR-0003 零 GitHub Actions 边界", async () => {
    const {
      MACOS_CHECKSUM_FILE,
      MACOS_ICON_FILE,
      macosZipName,
      renderHighResIconPng,
      renderMacOsInfoPlist,
    } = await import("../scripts/package-macos.js");

    expect(MACOS_CHECKSUM_FILE).toBe("SHA256SUMS-darwin-arm64.txt");
    expect(macosZipName("0.3.0")).toBe("nexus-mcp-0.3.0-darwin-arm64.zip");

    const plist = renderMacOsInfoPlist("0.3.0");
    expect(plist).toContain("<key>LSUIElement</key>");
    expect(plist).toContain("<true/>");
    expect(plist).toContain(`<string>${MACOS_ICON_FILE}</string>`);
    expect(plist).toContain("NSDesktopFolderUsageDescription");
    expect(plist).toContain("NSDocumentsFolderUsageDescription");
    expect(plist).toContain("NSDownloadsFolderUsageDescription");

    // 验证生成的是合法高分辨率 PNG（非 64x64 放大），用 128 尺寸快速验头与尺寸
    const png = renderHighResIconPng(128);
    expect(png.subarray(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]))).toBe(true);
    expect(png.readUInt32BE(16)).toBe(128);
    expect(png.readUInt32BE(20)).toBe(128);

    const installSh = readFileSync(path.join(projectRoot, "scripts", "install-macos.sh"), "utf8");
    expect(installSh.startsWith("#!/bin/sh\n")).toBe(true);
    expect(installSh).toContain("arm64");
    expect(installSh).toContain("SHA256SUMS-darwin-arm64.txt");
    expect(installSh).toContain(".tray-control.json");
    expect(installSh).toContain("/quit");
    expect(installSh).toContain("Applications");
    expect(installSh).not.toMatch(/rm\s+-rf\s+["']?\$DATA_DIR/);

    // ADR-0003：彻底移除 .github/workflows/，严禁在 GitHub Actions 上跑任何构建
    expect(existsSync(path.join(projectRoot, ".github", "workflows", "build-macos.yml"))).toBe(
      false,
    );

    const codemagic = readFileSync(path.join(projectRoot, "codemagic.yaml"), "utf8");
    expect(codemagic).toContain("macos-arm64:");
    expect(codemagic).toContain("instance_type: mac_mini_m2");
    expect(codemagic).toContain("npm run check");
    expect(codemagic).toContain("npm run package:smoke");
    expect(codemagic).toContain("SHA256SUMS-darwin-arm64.txt");
    expect(codemagic).not.toMatch(/^\s*triggering\s*:/m);
    expect(existsSync(path.join(projectRoot, "scripts", "build-macos-codemagic.mjs"))).toBe(true);

    const readme = readFileSync(path.join(projectRoot, "README.md"), "utf8");
    expect(readme).toContain("install-macos.sh");
    expect(readme).toContain("LaunchAgents");
    expect(readme).toContain("xattr -dr com.apple.quarantine");
  });
});
