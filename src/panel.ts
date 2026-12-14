import { execFile } from "node:child_process";
import { existsSync, statSync } from "node:fs";
import http from "node:http";
import type { IncomingMessage, ServerResponse } from "node:http";
import path from "node:path";
import type { AppConfig, IngressMode, TunnelMode } from "./config.js";
import {
  loadConfig,
  normalizeCommandPolicy,
  normalizeIngressMode,
  normalizeLogLevel,
  normalizePositiveInt,
  normalizeTunnelMode,
  normalizeTunnelUrl,
  saveConfig,
  validateShell,
} from "./config.js";
import { errorMessage, readBody, sendJson as sendJsonRaw } from "./httpHelpers.js";
import { supportedShellsForPlatform } from "./shell.js";
import type { LogLevel } from "./log.js";
import {
  logError,
  logInfo,
  logWarn,
  parseLogLevel,
  queryLogs,
  redactText,
  resolveLogDir,
  sanitizeErrorText,
  setLogLevel,
} from "./log.js";
import type { McpService } from "./mcpService.js";
import type { ComponentStatus, LastHotswapInfo, TunnelStatus } from "./status.js";
import {
  executorStatus,
  getRuntimeIdentity,
  probePublicTunnel,
  readLastHotswap,
} from "./status.js";
import { PANEL_PAGE } from "./panelPage.js";
import { PANEL_PAGE_GENERATED } from "./panelPage.generated.js";
import { handlePanelTargetsRoute } from "./panelTargets.js";
import { handlePanelUpstreamsRoute } from "./panelUpstreams.js";
import { MAX_TOOL_CALL_RECORDS, parseToolCallStatus } from "./toolCalls.js";
import type { ToolCallStatus } from "./toolCalls.js";
import { isTunnelBadRequestError } from "./tunnelCoordinator.js";
import type { TunnelCoordinator } from "./tunnelCoordinator.js";

const LISTEN_HOST = "127.0.0.1";
const MAX_BODY_BYTES = 64 * 1024;

export interface PanelStatus {
  service: {
    state: "running" | "stopped";
    label: string;
    port: number;
    url: string;
    sessions: number;
  };
  executor: ComponentStatus;
  tunnel: TunnelStatus;
  root: string;
  panelPort: number;
  /** 程序版本，页头直接显示；与安装包文件名、package.json 同源 */
  version: string;
  /** 当前运行入口程序的短 SHA-256 指纹 */
  buildId: string;
  /** 协议层启动时间（ISO-8601） */
  startedAt: string;
  /** 协议层进程 PID */
  pid: number;
  /** 最近一次热切换的结构化结果（来自日志目录 last-hotswap.json） */
  lastHotswap: LastHotswapInfo | null;
  /** 协议层安全防护状态（入口门禁模式、拦截计数与配对锁状态） */
  security: {
    ingressMode: IngressMode;
    ingressBlockedCount: number;
    locked: boolean;
    openUntil: number | null;
    authorizedClients: number;
  };
  /** 外部公网入口地址（SSH 反向隧道 / 自建反代 / VPS 域名，未配置时为空串） */
  publicUrl: string;
  /** 已登记的多项目目标数量 */
  targetCount: number;
}

export interface PanelHandle {
  port: number;
  url: string;
  close(): Promise<void>;
}

/** 面板的 JSON 响应一律 no-store，状态和日志不允许被中间层缓存 */
function sendJson(res: ServerResponse, status: number, payload: unknown): void {
  sendJsonRaw(res, status, payload, { "Cache-Control": "no-store" });
}

async function readJson(req: IncomingMessage): Promise<Record<string, unknown>> {
  const raw = await readBody(req, MAX_BODY_BYTES);
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error("请求体不是合法 JSON");
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new Error("请求体必须是 JSON 对象");
  }
  return parsed as Record<string, unknown>;
}

/**
 * 写操作的公共壳：跨站防护 + JSON 解析，被拒或坏请求时已写完响应并返回 undefined。
 * 返回 true 表示请求体可用。
 */
async function readWriteBody(
  req: IncomingMessage,
  res: ServerResponse,
  panelPort: number,
): Promise<Record<string, unknown> | undefined> {
  if (blockUnsafeWrite(req, res, panelPort)) return undefined;
  try {
    return await readJson(req);
  } catch (error) {
    sendJson(res, 400, { error: (error as Error).message });
    return undefined;
  }
}

/**
 * 只认本面板自己的 Origin，拦截跨站请求（供 POST / DELETE 写操作复用）。
 * 返回 true 表示已经拒绝并写完响应，调用方直接 return。
 */
function blockUnsafeOrigin(req: IncomingMessage, res: ServerResponse, panelPort: number): boolean {
  const origin = req.headers.origin;
  const allowed = new Set([
    `http://${LISTEN_HOST}:${panelPort}`,
    `http://localhost:${panelPort}`,
  ]);
  if (origin && !allowed.has(origin)) {
    sendJson(res, 403, { error: "拒绝跨站写操作" });
    return true;
  }
  if (req.headers["sec-fetch-site"] === "cross-site") {
    sendJson(res, 403, { error: "拒绝跨站写操作" });
    return true;
  }
  return false;
}

/**
 * 只认本面板自己的 Origin；浏览器发简单请求时也拦住表单式 POST。
 * 返回 true 表示已经拒绝并写完响应，调用方直接 return。
 */
function blockUnsafeWrite(req: IncomingMessage, res: ServerResponse, panelPort: number): boolean {
  if (blockUnsafeOrigin(req, res, panelPort)) return true;
  const type = String(req.headers["content-type"] ?? "")
    .split(";")[0]
    ?.trim()
    .toLowerCase();
  if (type !== "application/json") {
    sendJson(res, 415, { error: "写操作只接受 application/json" });
    return true;
  }
  return false;
}

type CommandRunner = (command: string, args: string[]) => Promise<string>;

function defaultCommandRunner(command: string, args: string[]): Promise<string> {
  return new Promise((resolve, reject) => {
    execFile(command, args, { windowsHide: true, timeout: 180_000 }, (error, stdout) => {
      if (error) {
        reject(error);
        return;
      }
      resolve(String(stdout ?? ""));
    });
  });
}

/** 跑一段 PowerShell：优先 pwsh 7（AGENTS.md 的要求），机器上没有就退回自带的 5.1 */
function runPowerShell(script: string, runner: CommandRunner = defaultCommandRunner): Promise<string> {
  const args = ["-NoProfile", "-STA", "-WindowStyle", "Hidden", "-Command", script];
  return runner("pwsh.exe", args)
    .then((out) => out.trim())
    .catch((error: NodeJS.ErrnoException) => {
      if (error.code !== "ENOENT") throw error;
      return runner("powershell.exe", args).then((out) => out.trim());
    });
}

/**
 * 弹系统文件夹选择框（Windows 走 PowerShell WinForms，macOS 走 osascript choose folder）。
 * 用户取消时返回空串；支持注入 runner 以便自动化测试。
 */
export async function pickFolderForPlatform(
  initial: string,
  platform: NodeJS.Platform = process.platform,
  runner: CommandRunner = defaultCommandRunner,
): Promise<string> {
  if (platform === "darwin") {
    const args = [
      "-e",
      "on run argv",
      "-e",
      "if (count of argv) > 0 then",
      "-e",
      "  try",
      "-e",
      '    return POSIX path of (choose folder with prompt "选择 nexus-mcp 的沙箱根目录" default location POSIX file (item 1 of argv))',
      "-e",
      "  on error number -128",
      "-e",
      "    error number -128",
      "-e",
      "  on error",
      "-e",
      '    return POSIX path of (choose folder with prompt "选择 nexus-mcp 的沙箱根目录")',
      "-e",
      "  end try",
      "-e",
      "else",
      "-e",
      '  return POSIX path of (choose folder with prompt "选择 nexus-mcp 的沙箱根目录")',
      "-e",
      "end if",
      "-e",
      "end run",
      "--",
      ...(initial && initial.startsWith("/") ? [initial] : []),
    ];
    try {
      const stdout = await runner("osascript", args);
      const trimmed = stdout.trim();
      return trimmed.length > 1 ? trimmed.replace(/\/+$/, "") : trimmed;
    } catch (error) {
      const msg = (error as Error).message ?? "";
      if (msg.includes("-128") || /user cancel/i.test(msg)) {
        return "";
      }
      throw error;
    }
  }
  if (platform !== "win32") {
    throw new Error(`当前平台（${platform}）暂不支持系统文件夹选择框，请手动输入绝对路径`);
  }

  // 单引号字符串里 PowerShell 不展开变量，只要把 ' 变成 ''
  const escaped = initial.replace(/'/g, "''");
  const script = [
    "[Console]::OutputEncoding = [Text.Encoding]::UTF8",
    "Add-Type -AssemblyName System.Windows.Forms",
    "Add-Type -TypeDefinition @'",
    "using System;",
    "using System.Runtime.InteropServices;",
    "using System.Windows.Forms;",
    "public static class NexusWin32 {",
    '  [DllImport("user32.dll")]',
    "  public static extern IntPtr GetForegroundWindow();",
    "}",
    "public class NexusOwner : IWin32Window {",
    "  private readonly IntPtr handle;",
    "  public NexusOwner(IntPtr h) { handle = h; }",
    "  public IntPtr Handle { get { return handle; } }",
    "}",
    "'@ -ReferencedAssemblies System.Windows.Forms",
    "$dialog = New-Object System.Windows.Forms.FolderBrowserDialog",
    '$dialog.Description = "选择 nexus-mcp 的沙箱根目录"',
    `$dialog.SelectedPath = '${escaped}'`,
    "$dialog.ShowNewFolderButton = $true",
    "$owner = [NexusWin32]::GetForegroundWindow()",
    "if ($owner -ne [IntPtr]::Zero) {",
    "  $result = $dialog.ShowDialog([NexusOwner]::new($owner))",
    "} else {",
    "  $result = $dialog.ShowDialog()",
    "}",
    "if ($result -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $dialog.SelectedPath }",
  ].join("\n");
  return runPowerShell(script, runner);
}

async function pickFolder(initial: string): Promise<string> {
  return pickFolderForPlatform(initial);
}

export async function startPanel(
  config: AppConfig,
  service: McpService,
  tunnelCoordinator: TunnelCoordinator,
  onShutdown?: (options: { includeTunnel: boolean }) => Promise<void> | void,
): Promise<PanelHandle> {
  let panelPort = config.panelPort;
  let tunnelShutdownPromise: Promise<void> | undefined;
  let tunnelShutdownIncluded = false;

  async function statusPayload(): Promise<PanelStatus> {
    const running = service.isRunning();
    const identity = getRuntimeIdentity();
    const pairing = service.pairingStatus();
    return {
      service: {
        state: running ? "running" : "stopped",
        label: running ? "运行中" : "已停止",
        port: service.port(),
        url: service.url(),
        sessions: service.sessionCount(),
      },
      executor: await executorStatus(),
      tunnel: await tunnelCoordinator.status(),
      root: config.root,
      panelPort,
      version: identity.version,
      buildId: identity.buildId,
      startedAt: identity.startedAt,
      pid: identity.pid,
      lastHotswap: readLastHotswap(resolveLogDir(), config.token),
      security: {
        ingressMode: config.ingressMode,
        ingressBlockedCount: service.ingressBlockedCount(),
        locked: pairing.locked,
        openUntil: pairing.openUntil,
        authorizedClients: pairing.authorizedClients,
      },
      publicUrl: config.publicUrl ?? "",
      targetCount: service.targets.list().length,
    };
  }

  /** 面板要显示的敏感信息与公网地址；单独一个接口，避免 token 混进每 5 秒的状态轮询 */
  function credentialsPayload(): {
    url: string;
    publicUrl: string;
    token: string;
    tunnelMode: TunnelMode;
    ephemeral: boolean;
    oauth: { url: string; available: boolean };
  } {
    const mode = tunnelCoordinator.activeMode();
    const configuredPublicUrl = config.publicUrl?.trim();
    const activeUrl = configuredPublicUrl || tunnelCoordinator.activePublicUrl();
    const publicUrl = activeUrl
      ? activeUrl.endsWith("/mcp")
        ? activeUrl
        : `${activeUrl.replace(/\/+$/, "")}/mcp`
      : "";
    return {
      url: service.url(),
      publicUrl,
      token: config.token,
      tunnelMode: mode,
      ephemeral: tunnelCoordinator.isEphemeral(),
      oauth: service.oauthInfo(),
    };
  }

  /** 快捷设置卡当前值；只暴露面板能安全修改的字段，token/端口类刻意不含 */
  function settingsPayload() {
    return {
      shell: config.shell,
      supportedShells: supportedShellsForPlatform(),
      maxOutputBytes: config.maxOutputBytes,
      defaultTimeoutMs: config.defaultTimeoutMs,
      logLevel: config.logLevel,
      ingressMode: config.ingressMode,
      tunnelUrl: config.tunnelUrl ?? "",
      commandPolicy: config.commandPolicy,
    };
  }

  /** Host 只认本机两个名字：挡掉 DNS rebinding 借道的页面 */
  function hostAllowed(req: IncomingMessage): boolean {
    const host = req.headers.host;
    if (!host) return false;
    return (
      host === `${LISTEN_HOST}:${panelPort}` ||
      host === `localhost:${panelPort}` ||
      host === `[::1]:${panelPort}`
    );
  }

  async function route(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const url = new URL(req.url ?? "/", "http://localhost");

    if (!hostAllowed(req)) {
      sendJson(res, 403, { error: `面板只接受本机 Host，收到 ${req.headers.host ?? "(空)"}` });
      return;
    }

    if (req.method === "GET" && (url.pathname === "/" || url.pathname === "/index.html")) {
      res.writeHead(200, {
        "Content-Type": "text/html; charset=utf-8",
        "Cache-Control": "no-store",
      });
      res.end(PANEL_PAGE_GENERATED || PANEL_PAGE);
      return;
    }

    if (req.method === "GET" && url.pathname === "/api/status") {
      sendJson(res, 200, await statusPayload());
      return;
    }

    if (req.method === "GET" && url.pathname === "/api/credentials") {
      sendJson(res, 200, credentialsPayload());
      return;
    }

    if (req.method === "GET" && url.pathname === "/api/hotswap") {
      sendJson(res, 200, { lastHotswap: readLastHotswap(resolveLogDir(), config.token) });
      return;
    }

    if (req.method === "GET" && url.pathname === "/api/logs") {
      const token = config.token;
      const levelRaw = url.searchParams.get("level")?.trim();
      let level: LogLevel | undefined;
      if (levelRaw) {
        const parsed = parseLogLevel(levelRaw);
        if (!parsed) {
          sendJson(res, 400, { error: `不支持的 level 参数：${levelRaw}` });
          return;
        }
        level = parsed;
      }
      const limitRaw = url.searchParams.get("limit")?.trim();
      let limit: number | undefined;
      if (limitRaw) {
        const parsed = Number(limitRaw);
        if (!Number.isInteger(parsed) || parsed < 1) {
          sendJson(res, 400, { error: `limit 必须是正整数，收到：${limitRaw}` });
          return;
        }
        limit = parsed;
      }
      const q = url.searchParams.get("q") ?? undefined;
      sendJson(res, 200, {
        lines: queryLogs({ level, limit, q }).map((line) => redactText(line, token)),
      });
      return;
    }

    if (req.method === "GET" && url.pathname === "/api/tool-calls") {
      const token = config.token;
      const statusRaw = url.searchParams.get("status")?.trim();
      let status: ToolCallStatus | undefined;
      if (statusRaw) {
        const parsedStatus = parseToolCallStatus(statusRaw);
        if (!parsedStatus) {
          sendJson(res, 400, { error: `不支持的 status 参数：${statusRaw}` });
          return;
        }
        status = parsedStatus;
      }
      const limitRaw = url.searchParams.get("limit")?.trim();
      let limit: number | undefined;
      if (limitRaw) {
        const parsedLimit = Number(limitRaw);
        if (!Number.isInteger(parsedLimit) || parsedLimit < 1) {
          sendJson(res, 400, { error: `limit 必须是正整数，收到：${limitRaw}` });
          return;
        }
        limit = Math.min(MAX_TOOL_CALL_RECORDS, parsedLimit);
      }
      const sid = url.searchParams.get("sid")?.trim() || undefined;
      const rawSidsList = url.searchParams.getAll("sids");
      const sids =
        rawSidsList.length > 0
          ? rawSidsList
              .flatMap((part) => part.split(","))
              .map((s) => s.trim())
              .filter(Boolean)
          : undefined;
      const q = url.searchParams.get("q") ?? undefined;
      const calls = service.queryToolCalls({ sid, sids, status, q, limit }).map((item) => ({
        ...item,
        args: redactText(item.args, token),
        ...(item.resultPreview !== undefined
          ? { resultPreview: redactText(item.resultPreview, token) }
          : {}),
      }));
      sendJson(res, 200, { calls });
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/browse") {
      const body = await readWriteBody(req, res, panelPort);
      if (!body) return;
      const start =
        typeof body.path === "string" && path.isAbsolute(body.path.trim()) ? body.path.trim() : config.root;
      try {
        const picked = await pickFolder(start);
        sendJson(res, 200, { path: picked });
      } catch (error) {
        sendJson(res, 500, { error: `打开目录选择框失败：${(error as Error).message}` });
      }
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/root") {
      const body = await readWriteBody(req, res, panelPort);
      if (!body) return;
      const input = typeof body.root === "string" ? body.root.trim() : "";
      if (!input) {
        sendJson(res, 400, { error: "root 不能为空" });
        return;
      }
      // 相对路径按进程 cwd 解析会得到意外结果，这里只要绝对路径
      if (!path.isAbsolute(input)) {
        sendJson(res, 400, { error: `root 需要绝对路径，收到的是 ${input}` });
        return;
      }
      const abs = path.resolve(input);
      if (!existsSync(abs) || !statSync(abs).isDirectory()) {
        sendJson(res, 400, { error: `目录不存在: ${abs}` });
        return;
      }
      await service.withConfigLock(async () => {
        config.root = abs;
        saveConfig(config);
      });
      logInfo("panel.root", { root: abs });
      sendJson(res, 200, await statusPayload());
      return;
    }

    if (
      await handlePanelUpstreamsRoute(req, res, url.pathname, {
        service,
        readWriteBody: (r, s) => readWriteBody(r, s, panelPort),
        sendJson,
      })
    ) {
      return;
    }

    if (
      await handlePanelTargetsRoute(req, res, url, {
        config,
        service,
        readWriteBody: (r, s) => readWriteBody(r, s, panelPort),
        blockUnsafeDelete: (r, s) => blockUnsafeOrigin(r, s, panelPort),
        sendJson,
      })
    ) {
      return;
    }

    if (req.method === "GET" && url.pathname === "/api/settings") {
      sendJson(res, 200, settingsPayload());
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/settings") {
      const body = await readWriteBody(req, res, panelPort);
      if (!body) return;

      const patch: {
        shell?: AppConfig["shell"];
        maxOutputBytes?: number;
        defaultTimeoutMs?: number;
        logLevel?: AppConfig["logLevel"];
        ingressMode?: AppConfig["ingressMode"];
        tunnelUrl?: string;
        commandPolicy?: AppConfig["commandPolicy"];
      } = {};
      try {
        // 校验规则与 loadConfig 完全同源：写进 config.json 的值必须能通过下次启动校验
        if (body.shell !== undefined) {
          validateShell(body.shell);
          patch.shell = body.shell;
        }
        if (body.maxOutputBytes !== undefined) {
          patch.maxOutputBytes = normalizePositiveInt(body.maxOutputBytes, "maxOutputBytes");
        }
        if (body.defaultTimeoutMs !== undefined) {
          patch.defaultTimeoutMs = normalizePositiveInt(body.defaultTimeoutMs, "defaultTimeoutMs");
        }
        if (body.logLevel !== undefined) {
          patch.logLevel = normalizeLogLevel(body.logLevel);
        }
        if (body.ingressMode !== undefined) {
          patch.ingressMode = normalizeIngressMode(body.ingressMode);
        }
        if (body.tunnelUrl !== undefined) {
          patch.tunnelUrl = normalizeTunnelUrl(body.tunnelUrl) ?? "";
        }
        if (body.commandPolicy !== undefined) {
          patch.commandPolicy = normalizeCommandPolicy(body.commandPolicy);
        }
      } catch (error) {
        sendJson(res, 400, { error: (error as Error).message });
        return;
      }

      // 统一经进程内配置互斥锁更新内存共享对象并落盘，避免与并发 reload / 上游保存交错
      await service.withConfigLock(async () => {
        if (patch.shell !== undefined) config.shell = patch.shell;
        if (patch.maxOutputBytes !== undefined) config.maxOutputBytes = patch.maxOutputBytes;
        if (patch.defaultTimeoutMs !== undefined) config.defaultTimeoutMs = patch.defaultTimeoutMs;
        if (patch.logLevel !== undefined) {
          config.logLevel = patch.logLevel;
          setLogLevel(patch.logLevel);
        }
        if (patch.ingressMode !== undefined) {
          config.ingressMode = patch.ingressMode;
        }
        if (patch.tunnelUrl !== undefined) {
          if (patch.tunnelUrl) config.tunnelUrl = patch.tunnelUrl;
          else delete config.tunnelUrl;
        }
        if (patch.commandPolicy !== undefined) config.commandPolicy = patch.commandPolicy;

        saveConfig(config);
      });
      logInfo("panel.settings", {
        shell: config.shell,
        logLevel: config.logLevel,
        ingressMode: config.ingressMode,
      });
      sendJson(res, 200, { ...(await statusPayload()), settings: settingsPayload() });
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/service") {
      const body = await readWriteBody(req, res, panelPort);
      if (!body) return;
      const action = typeof body.action === "string" ? body.action : "";

      try {
        if (action === "stop") {
          await service.stop();
          logInfo("panel.service", { action: "stop" });
        } else if (action === "start") {
          await service.start();
          logInfo("panel.service", { action: "start" });
        } else if (action === "restart") {
          // 重启端点与执行器，stop() 默认保留持久化会话索引；要吊销会话请走「吊销全部授权」
          await service.stop();
          await service.start();
          logInfo("panel.service", { action: "restart" });
        } else if (action === "reload") {
          let loadedPanelPort = panelPort;
          await service.reloadRuntimeConfig(
            () => {
              const next = loadConfig();
              loadedPanelPort = next.panelPort;
              return next;
            },
            {
              onBeforeReconcile: async () => {
                await tunnelCoordinator.reloadConfig(config);
              },
            },
          );
          logInfo("panel.service", { action: "reload", root: config.root, logLevel: config.logLevel });
          if (loadedPanelPort !== panelPort) {
            logWarn("panel.reload_port_pending", { panelPort: loadedPanelPort });
          }
        } else {
          sendJson(res, 400, { error: `未知操作: ${action}` });
          return;
        }
      } catch (error) {
        const safeErr = sanitizeErrorText(redactText(errorMessage(error), config.token));
        logError("panel.service_error", { action, err: safeErr });
        sendJson(res, 500, { error: `操作失败: ${safeErr}` });
        return;
      }

      sendJson(res, 200, await statusPayload());
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/tunnel") {
      const body = await readWriteBody(req, res, panelPort);
      if (!body) return;
      const action = typeof body.action === "string" ? body.action : "";

      try {
        if (action === "mode") {
          let nextMode: TunnelMode | undefined;
          try {
            nextMode = normalizeTunnelMode(body.mode);
          } catch (error) {
            sendJson(res, 400, { error: errorMessage(error) });
            return;
          }
          if (!nextMode) {
            sendJson(res, 400, { error: "缺少合法的 mode 参数（none / quick / tailscale / named）" });
            return;
          }
          const { from, to } = await service.withConfigLock(async () =>
            tunnelCoordinator.switchMode(nextMode),
          );
          logInfo("panel.tunnel", { action: "mode", from, to });
        } else if (action === "detect-tailscale") {
          const tailscale = await tunnelCoordinator.detectTailscale();
          sendJson(res, 200, { tailscale, status: await statusPayload() });
          return;
        } else if (action === "start") {
          const result = await service.withConfigLock(async () => tunnelCoordinator.start());
          logInfo("panel.tunnel", {
            action: "start",
            mode: tunnelCoordinator.activeMode(),
            started: result.started,
            pid: result.pid,
            reason: result.reason,
            active: result.active,
          });
        } else if (action === "stop") {
          await tunnelCoordinator.stop();
          logInfo("panel.tunnel", { action: "stop", mode: tunnelCoordinator.activeMode() });
        } else if (action === "probe") {
          // 手动探测：真的往外打一次，把状态码和往返耗时报给面板。
          // 状态灯已经不靠它了（见 TunnelCoordinator），这里只是链路体检。
          const probe = await probePublicTunnel(
            config,
            tunnelCoordinator.activePublicUrl() || undefined,
            service.probeToken(),
          );
          if (probe.ok) {
            logInfo("tunnel.probe", { ok: true, status: probe.status, ms: probe.ms });
          } else {
            logWarn("tunnel.probe", { ok: false, ms: probe.ms, err: probe.error });
          }
          sendJson(res, 200, { probe });
          return;
        } else {
          sendJson(res, 400, { error: `未知操作: ${action}` });
          return;
        }
      } catch (error) {
        if (isTunnelBadRequestError(error)) {
          sendJson(res, 400, { error: errorMessage(error) });
          return;
        }
        const msg = errorMessage(error);
        logError("panel.tunnel_error", { action, err: msg });
        sendJson(res, 500, { error: `操作失败: ${msg}` });
        return;
      }

      sendJson(res, 200, await statusPayload());
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/pairing/open") {
      if (blockUnsafeWrite(req, res, panelPort)) return;
      const pairing = service.openPairingWindow();
      logInfo("panel.pairing", { action: "open", openUntil: pairing.openUntil });
      sendJson(res, 200, { ...(await statusPayload()), ...pairing });
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/pairing/lock") {
      if (blockUnsafeWrite(req, res, panelPort)) return;
      const pairing = service.lockPairing();
      logInfo("panel.pairing", { action: "lock" });
      sendJson(res, 200, { ...(await statusPayload()), ...pairing });
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/oauth/revoke-all") {
      if (blockUnsafeWrite(req, res, panelPort)) return;
      const revoked = await service.revokeAllAuth();
      logWarn("panel.oauth_revoke_all", { ...revoked });
      sendJson(res, 200, { ...(await statusPayload()), revoked });
      return;
    }

    if (req.method === "POST" && url.pathname === "/api/shutdown") {
      const body = await readWriteBody(req, res, panelPort);
      if (!body) return;
      if (body.includeTunnel !== undefined && typeof body.includeTunnel !== "boolean") {
        sendJson(res, 400, { error: "includeTunnel 必须是布尔值" });
        return;
      }
      const includeTunnel = body.includeTunnel !== false;
      logInfo("panel.shutdown", { includeTunnel });
      sendJson(res, 200, { ok: true, includeTunnel });
      if (!tunnelShutdownPromise) {
        tunnelShutdownIncluded = includeTunnel;
        tunnelShutdownPromise = new Promise<void>((resolve) => {
          setImmediate(() => {
            void (async () => {
              try {
                await tunnelCoordinator.shutdown(includeTunnel);
              } catch (error) {
                logError("panel.shutdown_error", { err: errorMessage(error) });
              } finally {
                resolve();
              }
              try {
                await onShutdown?.({ includeTunnel });
              } catch (error) {
                logError("panel.shutdown_error", { err: errorMessage(error) });
              }
            })();
          });
        });
      } else if (includeTunnel && !tunnelShutdownIncluded) {
        // 先收到 includeTunnel=false 后又升级为 includeTunnel=true：在原关停之后追加停隧道，不静默忽略
        tunnelShutdownIncluded = true;
        tunnelShutdownPromise = tunnelShutdownPromise.then(() =>
          tunnelCoordinator.shutdown(true).catch((error: unknown) => {
            logError("panel.shutdown_error", { err: errorMessage(error) });
          }),
        );
      }
      return;
    }

    sendJson(res, 404, { error: `没有这个接口: ${url.pathname}` });
  }

  const server = http.createServer((req, res) => {
    route(req, res).catch((error: unknown) => {
      const message = error instanceof Error ? error.message : String(error);
      const safeMessage = sanitizeErrorText(redactText(message, config.token));
      logError("panel.error", { err: safeMessage });
      if (res.headersSent) {
        res.end();
        return;
      }
      sendJson(res, 500, { error: `面板内部错误: ${safeMessage}` });
    });
  });

  await new Promise<void>((resolve, reject) => {
    const onError = (error: Error) =>
      reject(
        new Error(
          `面板端口 ${config.panelPort} 绑定失败: ${error.message}。改 config.json 的 panelPort 或关掉占用它的程序。`,
        ),
      );
    server.once("error", onError);
    server.listen(config.panelPort, LISTEN_HOST, () => {
      server.off("error", onError);
      resolve();
    });
  });

  const address = server.address();
  panelPort = typeof address === "object" && address ? address.port : config.panelPort;
  logInfo("panel.ready", { url: `http://${LISTEN_HOST}:${panelPort}` });

  return {
    port: panelPort,
    url: `http://${LISTEN_HOST}:${panelPort}`,
    async close() {
      if (!tunnelShutdownPromise) {
        tunnelShutdownPromise = tunnelCoordinator.shutdown(false);
      }
      await tunnelShutdownPromise;
      await new Promise<void>((resolve) => {
        server.close(() => resolve());
        server.closeAllConnections();
      });
    },
  };
}
