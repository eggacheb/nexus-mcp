import { execFile, spawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { configFilePath } from "./config.js";
import type { AppConfig } from "./config.js";
import { logDebug, logError } from "./log.js";
import { appRoot, isPackaged } from "./paths.js";
import { resolveShellForPlatform } from "./shell.js";

export interface BashSuccess {
  ok: true;
  exit_code: number | null;
  timed_out?: false;
  promoted_to_job?: false;
  terminated_reason?: string | null;
  elapsed_ms?: number;
  output: string;
  /** 输出超过 maxOutputBytes 且已落盘时登记的只读后台任务 id */
  job_id?: string;
  /** 命令产生的总字节数（含被预览省略的中间段） */
  total_bytes?: number;
  /** 命令产生的总行数（流式计数，零额外读盘） */
  total_lines?: number;
  /** 是否触发 10 MB 落盘硬上限 */
  spill_capped?: boolean;
}

export interface BashPromoted {
  ok: true;
  promoted_to_job: true;
  timed_out?: false;
  job_id: string;
  status: "running";
  exit_code: null;
  elapsed_ms?: number;
  output: string;
  /** 下一次 job_output 应传的精确续读偏移（预览未截断时为 total_bytes，已截断时为 0） */
  next_offset?: number;
  /** 转后台时刻的预览是否已发生截断 */
  preview_truncated?: boolean;
  /** 转后台时刻已捕获的总字节数 */
  total_bytes?: number;
  /** 转后台时刻已捕获的总行数 */
  total_lines?: number;
}

export interface BashTimeout {
  ok: true;
  exit_code: null;
  timed_out: true;
  promoted_to_job?: false;
  terminated_reason?: string | null;
  elapsed_ms?: number;
  output: string;
  /** 触及并发上限降级树杀时附带的运行中任务清单 */
  active_jobs_text?: string;
}

export interface ReadSuccess {
  ok: true;
  kind?: "file";
  /** 带行号的文件内容片段（行号右对齐 6 位 + tab），无尾部换行 */
  content: string;
  /** 文件总行数 */
  total_lines: number;
  /** 本次返回的第一行行号（1 起）；无内容时为 0 */
  start_line: number;
  /** 本次返回的最后一行行号；无内容时为 0 */
  end_line: number;
  /** 因字节上限未显示的行数 */
  omitted_lines: number;
  /** 首行单行超过字节上限被摘录时，该行末尾省略的字节数 */
  truncated_line_bytes?: number;
  /** 首行单行超过字节上限被摘录时，该行原始总字节数 */
  oversized_line_bytes?: number;
  /** 本页中间行单行自身超过字节上限时，被跳过的该行行号 */
  oversized_next_line?: number;
  /** 正 offset 超出文件末尾触发自动回退时，记录原始请求的 offset */
  offset_fallback_from?: number;
  /** 文件包含前导 UTF-8 BOM（仅存在时为 true） */
  has_bom?: boolean;
  /** 文件包含 CRLF 行尾（仅存在时为 true） */
  has_crlf?: boolean;
  /** 同目录唯一 canonical 形态静默恢复后的实际相对路径 */
  auto_matched_path?: string;
}

export interface ReadDirectorySuccess {
  ok: true;
  kind: "directory";
  /** 本页直属子项名（目录末尾带 /） */
  entries: string[];
  /** 目录直属子项总数 */
  total_entries: number;
  /** 本页起始序号（1 起）；无内容时为 0 */
  start_entry: number;
  /** 本页结束序号；无内容时为 0 */
  end_entry: number;
  /** 因字节上限未显示的项数 */
  omitted_entries: number;
}

export interface ReadMediaSuccess {
  ok: true;
  kind: "media";
  mime_type: string;
  bytes: number;
  /** 同目录唯一 canonical 形态静默恢复后的实际相对路径 */
  auto_matched_path?: string;
}

export interface ReadMediaBytesSuccess {
  ok: true;
  mime_type: string;
  bytes: number;
  data: string;
}

export interface WriteSuccess {
  ok: true;
  /** true 表示新建文件，false 表示覆盖已有文件 */
  created?: boolean;
  /** 实际落盘字节数（UTF-8） */
  bytes_written: number;
  /** 实际写入行数（空文件为 0） */
  lines_written?: number;
}

export interface EditSuccess {
  ok: true;
  /** 实际替换的处数（replace_all 时为全部匹配数） */
  replacements: number;
  /** 首处替换在编辑后文件中的行号范围（1 起，含端点；文件清空时为 0） */
  start_line: number;
  end_line: number;
  /** 编辑后的文件总行数 */
  total_lines: number;
  /** 降级匹配层级（仅 Tier 2/3 时返回） */
  match_tier?: "exact" | "unicode_normalized" | "trailing_whitespace";
  /** 单处替换后的改动区间及前后各 2 行带新行号片段 */
  snippet?: string;
}

export interface GlobSuccess {
  ok: true;
  /** 匹配的文件路径（相对沙箱根，正斜杠），按修改时间从新到旧 */
  paths: string[];
  /** 全部匹配数（截断前） */
  total_matches: number;
  /** 结果超过单次上限被截断 */
  truncated: boolean;
}

export interface GrepMatch {
  /** 文件路径（相对沙箱根，正斜杠） */
  path: string;
  /** 1 起的行号 */
  line: number;
  /** 匹配行内容（超长行已居中截断） */
  text: string;
  /** 上下文行标记（context > 0 时出现） */
  is_context?: boolean;
  /** 同行子匹配计数（达到 100 时封顶为 100，用于超长行提示 `100+`） */
  line_matches?: number;
  /** 本行因超过 2000 字符被截断 */
  line_truncated?: boolean;
}

export type GrepOutputMode = "content" | "files_with_matches" | "count";

export interface GrepFileCount {
  path: string;
  count: number;
}

export interface GrepSuccess {
  ok: true;
  output_mode?: GrepOutputMode;
  matches: GrepMatch[];
  /** output_mode="files_with_matches" 时的匹配文件相对路径列表 */
  files?: string[];
  /** output_mode="count" 时的按文件匹配计数列表 */
  counts?: GrepFileCount[];
  /** output_mode="count" 时的总匹配数 */
  total_matches?: number;
  /** 匹配数、文件数或字节数超过上限被截断 */
  truncated: boolean;
  /** 因触及 50 KB 字节上限而截断 */
  truncated_by_bytes?: boolean;
}

export interface JobStartSuccess {
  ok: true;
  /** 任务 id，形如 job-1 */
  job_id: string;
  /** 任务主进程 pid */
  pid: number;
}

export interface JobOutputSuccess {
  ok: true;
  job_id: string;
  /** running 表示任务还在跑；exited 表示已结束（failed 不会出现：启动失败在 job_start 直接报错） */
  status: "running" | "exited";
  /** 结束后为退出码；运行中或被树杀无退出码时为 null */
  exit_code: number | null;
  /** 异常终止原因（如 killed / terminated），正常退出时为 null */
  terminated_reason?: string | null;
  /** 本次增量输出（请求落在已丢弃区间时为省略标注文本） */
  output: string;
  /** 下一次 job_output 应传的字节偏移 */
  next_offset: number;
  /** 迄今产生的总字节数 */
  total_bytes: number;
  /** 缓冲内已丢弃、无法再读到的字节数 */
  omitted_bytes: number;
  /** 任务已运行毫秒数（退出后冻结为总耗时） */
  elapsed_ms?: number;
  /** 是否触发 10 MB 落盘硬上限 */
  spill_capped?: boolean;
}

export interface JobOverviewItem {
  job_id: string;
  status: "running" | "exited";
  exit_code: number | null;
  terminated_reason?: string | null;
  elapsed_ms: number;
  total_bytes: number;
  command_summary: string;
}

export interface JobOutputOverview {
  ok: true;
  mode: "overview";
  running_count: number;
  jobs: JobOverviewItem[];
}

export type JobOutputResult = JobOutputSuccess | JobOutputOverview;

export interface JobKillSuccess {
  ok: true;
  job_id: string;
  /** true 表示本次调用发出了终止；false 表示任务在调用前已经结束 */
  killed: boolean;
  /** 回执时刻的状态：killed=true 时为 running，退出靠后续 job_output 轮询 */
  status: "running" | "exited";
  /** 已结束任务的退出码；killed=true 时为 null */
  exit_code: number | null;
  /** 终止原因（如 killed） */
  terminated_reason?: string | null;
}

export type ReadResult = ReadSuccess | ReadDirectorySuccess | ReadMediaSuccess;
export type BashResult = BashSuccess | BashPromoted | BashTimeout;

export interface RequestOptions {
  deadlineMs?: number;
}

export interface ReadParams {
  root: string;
  path: string;
  offset?: number;
  limit?: number;
  maxOutputBytes: number;
}

export interface ReadMediaBytesParams {
  root: string;
  path: string;
}

export interface WriteParams {
  root: string;
  path: string;
  content: string;
}

export interface EditParams {
  root: string;
  path: string;
  oldString: string;
  newString: string;
  replaceAll?: boolean;
}

export interface GlobParams {
  root: string;
  path: string;
  pattern: string;
  hidden?: boolean;
  maxResults?: number;
}

export interface GrepParams {
  root: string;
  path: string;
  pattern: string;
  glob?: string;
  ignoreCase?: boolean;
  literal?: boolean;
  hidden?: boolean;
  outputMode?: GrepOutputMode;
  context?: number;
  maxResults?: number;
}

export interface JobStartParams {
  command: string;
  root: string;
  cwd: string;
  maxOutputBytes: number;
  /** 配置中的 shell 名称，每次调用动态解析 */
  shell: AppConfig["shell"];
  policy?: AppConfig["commandPolicy"];
  /** 可选任务归属作用域（用于多目标隔离） */
  scope?: string;
}

export interface BashParams extends JobStartParams {
  timeoutMs: number;
  killOnTimeout?: boolean;
}

export interface JobOutputParams {
  jobId?: string;
  offset?: number;
  waitMs?: number;
  waitForExit?: boolean;
  maxOutputBytes: number;
  /** 可选任务归属作用域（用于多目标隔离） */
  scope?: string;
}

export interface JobKillParams {
  jobId: string;
  /** 可选任务归属作用域（用于多目标隔离） */
  scope?: string;
}

/**
 * grep 的协议超时：rg 不在 PATH 时执行器会现场下载 pinned 版本（分钟级），
 * 搜索本身毫秒级，预算全部留给下载兜底。
 */
const GREP_TIMEOUT_MS = 300_000;
const DEFAULT_MAX_SEARCH_RESULTS = 100;
const DEFAULT_IPC_TIMEOUT_MS = 120_000;
const IPC_DEADLINE_BUFFER_MS = 15_000;

/** 执行器二进制路径；NEXUS_MCP_EXECUTOR 可覆盖（测试用来注入假执行器） */
export function executorBinaryPath(): string {
  const override = process.env.NEXUS_MCP_EXECUTOR;
  if (override && override.trim()) return path.resolve(override.trim());
  return releaseBinaryPath("nexus-executor");
}

/** 测试辅助 bin：模拟执行器启动即崩溃，随 npm run build:executor 一并构建 */
export function crashHelperBinaryPath(): string {
  return releaseBinaryPath("crash-helper");
}

/** 执行器统一输出落盘目录：位于 config.json 同级的 logs/outputs/（沙箱根之外）；NEXUS_OUTPUT_DIR 可覆写 */
export function executorOutputDir(): string {
  const override = process.env.NEXUS_OUTPUT_DIR;
  if (override && override.trim()) return path.resolve(override.trim());
  return path.join(path.dirname(configFilePath()), "logs", "outputs");
}

/** 打包产物里执行器与 nexus-mcp.exe 同目录；开发态在 cargo 的 release 目录 */
function releaseBinaryPath(name: string): string {
  const suffix = process.platform === "win32" ? ".exe" : "";
  const dir = isPackaged ? appRoot : path.join(appRoot, "crates", "target", "release");
  return path.join(dir, `${name}${suffix}`);
}

/** 缺执行器时给两套人话：装好的用户该重装，写代码的人该先 build */
export function missingExecutorMessage(
  binary: string,
  platform: NodeJS.Platform = process.platform,
  packaged: boolean = isPackaged,
): string {
  if (!packaged) {
    return `执行器不存在: ${binary}。先运行 npm run build 构建执行器。`;
  }
  const hostBin = platform === "win32" ? "nexus-mcp.exe" : "nexus-mcp";
  const reinstallHint =
    platform === "win32" ? "重新运行安装包即可修复。" : "重新运行安装脚本即可修复。";
  return `执行器不存在: ${binary}。执行器应和 ${hostBin} 在同一目录，${reinstallHint}`;
}

interface Pending {
  op: ExecutorOp;
  startedAt: number;
  resolve(value: Record<string, unknown>): void;
  reject(error: Error): void;
  timer: NodeJS.Timeout;
}

type ExecutorOp =
  | "read"
  | "read_media_bytes"
  | "write"
  | "edit"
  | "glob"
  | "grep"
  | "bash"
  | "job_start"
  | "job_output"
  | "job_kill";

export interface ExecutorClientOptions {
  /** 可选覆盖大输出落盘目录（主要用于测试隔离，避免触及本机默认 logs/outputs） */
  outputDir?: string;
  /** 可选覆写 Shell 解析函数（主要用于测试隔离，避免修改进程全局 process.env） */
  resolveShell?: typeof resolveShellForPlatform;
}

/** 执行器协议客户端：单行 JSON over stdio，按自增 id 多路复用并发请求 */
export class ExecutorClient {
  private child: ChildProcess | null = null;
  private lineChunks: string[] = [];
  private stderrTail = "";
  private pending = new Map<number, Pending>();
  private nextId = 1;
  private readonly outputDir?: string;
  private readonly resolveShellFn: typeof resolveShellForPlatform;

  constructor(options: ExecutorClientOptions = {}) {
    this.outputDir = options.outputDir;
    this.resolveShellFn = options.resolveShell ?? resolveShellForPlatform;
  }

  read(params: ReadParams, options?: RequestOptions): Promise<ReadResult> {
    return this.request<ReadResult>(
      {
        op: "read",
        root: params.root,
        path: params.path,
        max_output_bytes: params.maxOutputBytes,
        offset: params.offset,
        limit: params.limit,
      },
      options,
    );
  }

  readMediaBytes(params: ReadMediaBytesParams, options?: RequestOptions): Promise<ReadMediaBytesSuccess> {
    return this.request<ReadMediaBytesSuccess>(
      {
        op: "read_media_bytes",
        root: params.root,
        path: params.path,
      },
      options,
    );
  }

  write(params: WriteParams, options?: RequestOptions): Promise<WriteSuccess> {
    return this.request<WriteSuccess>(
      {
        op: "write",
        root: params.root,
        path: params.path,
        content: params.content,
      },
      options,
    );
  }

  edit(params: EditParams, options?: RequestOptions): Promise<EditSuccess> {
    return this.request<EditSuccess>(
      {
        op: "edit",
        root: params.root,
        path: params.path,
        old_string: params.oldString,
        new_string: params.newString,
        replace_all: params.replaceAll ?? false,
      },
      options,
    );
  }

  glob(params: GlobParams, options?: RequestOptions): Promise<GlobSuccess> {
    return this.request<GlobSuccess>(
      {
        op: "glob",
        root: params.root,
        path: params.path,
        pattern: params.pattern,
        hidden: params.hidden ?? true,
        max_results: params.maxResults ?? DEFAULT_MAX_SEARCH_RESULTS,
      },
      options,
    );
  }

  grep(params: GrepParams, options?: RequestOptions): Promise<GrepSuccess> {
    return this.request<GrepSuccess>(
      {
        op: "grep",
        root: params.root,
        path: params.path,
        pattern: params.pattern,
        glob: params.glob,
        ignore_case: params.ignoreCase ?? false,
        literal: params.literal ?? false,
        hidden: params.hidden ?? true,
        output_mode: params.outputMode ?? "content",
        context: params.context ?? 0,
        max_results: params.maxResults ?? DEFAULT_MAX_SEARCH_RESULTS,
      },
      { deadlineMs: options?.deadlineMs ?? GREP_TIMEOUT_MS + IPC_DEADLINE_BUFFER_MS },
    );
  }

  async bash(params: BashParams, options?: RequestOptions): Promise<BashResult> {
    const shell = this.resolveShellFn(params.shell);
    return this.request<BashResult>(
      {
        op: "bash",
        command: params.command,
        root: params.root,
        cwd: params.cwd,
        timeout_ms: params.timeoutMs,
        max_output_bytes: params.maxOutputBytes,
        kill_on_timeout: params.killOnTimeout ?? false,
        shell,
        policy: params.policy,
        ...(params.scope ? { scope: params.scope } : {}),
      },
      { deadlineMs: options?.deadlineMs ?? params.timeoutMs + IPC_DEADLINE_BUFFER_MS },
    );
  }

  async jobStart(params: JobStartParams, options?: RequestOptions): Promise<JobStartSuccess> {
    const shell = this.resolveShellFn(params.shell);
    return this.request<JobStartSuccess>(
      {
        op: "job_start",
        command: params.command,
        root: params.root,
        cwd: params.cwd,
        max_output_bytes: params.maxOutputBytes,
        shell,
        policy: params.policy,
        ...(params.scope ? { scope: params.scope } : {}),
      },
      options,
    );
  }

  jobOutput(params: JobOutputParams, options?: RequestOptions): Promise<JobOutputResult> {
    const trimmedJobId = params.jobId?.trim();
    if (!trimmedJobId) {
      return this.request<JobOutputOverview>(
        {
          op: "job_output",
          ...(params.scope ? { scope: params.scope } : {}),
        },
        options,
      );
    }
    const effectiveWait = params.waitMs ?? 0;
    return this.request<JobOutputSuccess>(
      {
        op: "job_output",
        job_id: trimmedJobId,
        offset: params.offset ?? 0,
        wait_ms: effectiveWait,
        wait_for_exit: params.waitForExit ?? false,
        max_output_bytes: params.maxOutputBytes,
        ...(params.scope ? { scope: params.scope } : {}),
      },
      {
        deadlineMs:
          options?.deadlineMs ?? Math.max(DEFAULT_IPC_TIMEOUT_MS, effectiveWait) + IPC_DEADLINE_BUFFER_MS,
      },
    );
  }

  jobKill(params: JobKillParams, options?: RequestOptions): Promise<JobKillSuccess> {
    return this.request<JobKillSuccess>(
      {
        op: "job_kill",
        job_id: params.jobId,
        ...(params.scope ? { scope: params.scope } : {}),
      },
      options,
    );
  }

  /** 按自增 id 直接派发，响应由 pending 表按 id 路由，避免慢请求阻塞其他工具；ok: false 统一抛 Error */
  private async request<T extends { ok: true }>(
    payload: { op: ExecutorOp; [key: string]: unknown },
    options?: RequestOptions,
  ): Promise<T> {
    const child = this.ensureProcess();
    const id = this.nextId++;
    const { op } = payload;
    const startedAt = Date.now();
    const deadlineMs = options?.deadlineMs ?? DEFAULT_IPC_TIMEOUT_MS + IPC_DEADLINE_BUFFER_MS;
    const raw = await new Promise<Record<string, unknown>>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        logError("ipc.timeout", { id, op, timeout_ms: deadlineMs });
        reject(new Error(`执行器在 ${deadlineMs}ms 内没有响应请求 ${id}`));
      }, deadlineMs);
      this.pending.set(id, {
        op,
        startedAt,
        resolve,
        reject,
        timer,
      });
      try {
        child.stdin?.write(`${JSON.stringify({ ...payload, id })}\n`);
      } catch (err) {
        this.pending.delete(id);
        clearTimeout(timer);
        logError("ipc.write_error", { id, op, err: (err as Error).message });
        reject(new Error(`执行器进程意外退出（写入请求失败: ${(err as Error).message}）`));
      }
    });
    if (raw.ok !== true) {
      const msg = typeof raw.error === "string" && raw.error ? raw.error : "执行器返回失败";
      const err = new Error(msg) as Error & { fromExecutor?: boolean };
      err.fromExecutor = true;
      throw err;
    }
    return raw as unknown as T;
  }

  private ensureProcess(): ChildProcess {
    if (this.child) return this.child;
    const binary = executorBinaryPath();
    if (!existsSync(binary)) {
      throw new Error(missingExecutorMessage(binary));
    }
    const child = spawn(binary, [], {
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
      detached: process.platform !== "win32",
      env: { ...process.env, NEXUS_OUTPUT_DIR: this.outputDir ?? executorOutputDir() },
    });
    this.child = child;
    this.lineChunks = [];
    this.stderrTail = "";
    child.stdout?.setEncoding("utf8");
    child.stdout?.on("data", (chunk: string) => this.onStdout(chunk));
    child.stderr?.setEncoding("utf8");
    child.stderr?.on("data", (chunk: string) => {
      this.stderrTail = (this.stderrTail + chunk).slice(-2000);
    });
    child.on("error", (err) => {
      const unexpected = this.child === child;
      if (unexpected) {
        this.child = null;
        logError("executor.error", { err: err.message });
      }
      this.failAll(`执行器启动失败: ${err.message}`);
    });
    child.on("exit", (code, signal) => {
      const unexpected = this.child === child;
      if (unexpected) {
        this.child = null;
        logError("executor.exit", { code: code ?? "-", signal: signal ?? "-" });
      }
      const why = code !== null ? `退出码 ${code}` : `信号 ${signal}`;
      const tail = this.stderrTail.trim();
      const detail = tail ? `执行器 stderr 末尾：${tail}` : "";
      this.failAll(`执行器进程意外退出（${why}）。${detail}`.trim());
    });
    return child;
  }

  private onStdout(chunk: string): void {
    let nl = chunk.indexOf("\n");
    if (nl < 0) {
      this.lineChunks.push(chunk);
      return;
    }
    const firstLine =
      this.lineChunks.length > 0 ? `${this.lineChunks.join("")}${chunk.slice(0, nl)}` : chunk.slice(0, nl);
    this.lineChunks.length = 0;
    this.handleStdoutLine(firstLine);

    let start = nl + 1;
    while (start < chunk.length) {
      nl = chunk.indexOf("\n", start);
      if (nl < 0) {
        this.lineChunks.push(chunk.slice(start));
        break;
      }
      this.handleStdoutLine(chunk.slice(start, nl));
      start = nl + 1;
    }
  }

  private handleStdoutLine(rawLine: string): void {
    const line = rawLine.trim();
    if (!line) return;
    let parsed: Record<string, unknown>;
    try {
      parsed = JSON.parse(line) as Record<string, unknown>;
    } catch {
      return;
    }
    const id = parsed.id;
    const entry = typeof id === "number" ? this.pending.get(id) : undefined;
    if (!entry) return;
    this.pending.delete(id as number);
    clearTimeout(entry.timer);
    logDebug("ipc.done", {
      id: id as number,
      op: entry.op,
      ms: Date.now() - entry.startedAt,
      ok: parsed.ok === true,
    });
    entry.resolve(parsed);
  }

  private failAll(message: string): void {
    for (const [id, entry] of [...this.pending]) {
      clearTimeout(entry.timer);
      this.pending.delete(id);
      entry.reject(new Error(message));
    }
  }

  /**
   * 关闭执行器并树杀其持有的全部后台任务：
   * 先关 stdin 让执行器主循环走优雅退出（调 kill_all_running），
   * 超时未退（如正阻塞在同步 bash）则用 taskkill /T /F + kill 强行收尾。
   */
  async close(): Promise<void> {
    const child = this.child;
    this.child = null;
    this.lineChunks = [];
    this.stderrTail = "";
    this.failAll("MCP 服务已停止，执行器已关闭");
    if (!child || child.exitCode !== null || child.signalCode !== null) {
      return;
    }

    const waitForExit = (timeoutMs: number): Promise<boolean> =>
      new Promise((resolve) => {
        if (child.exitCode !== null || child.signalCode !== null) {
          resolve(true);
          return;
        }
        const timer = setTimeout(() => {
          child.off("exit", onExit);
          resolve(false);
        }, timeoutMs);
        const onExit = (): void => {
          clearTimeout(timer);
          resolve(true);
        };
        child.once("exit", onExit);
      });

    try {
      child.stdin?.end();
    } catch {
      // ignore broken pipe
    }
    if (await waitForExit(2_500)) return;

    if (process.platform === "win32" && typeof child.pid === "number") {
      await new Promise<void>((resolve) => {
        execFile(
          "taskkill",
          ["/PID", String(child.pid), "/T", "/F"],
          { windowsHide: true },
          () => resolve(),
        );
      });
    } else if (process.platform !== "win32" && typeof child.pid === "number") {
      try {
        process.kill(-child.pid, "SIGKILL");
      } catch {
        // 进程组已退出时忽略 ESRCH
      }
    }
    try {
      child.kill();
    } catch {
      // ignore
    }
    await waitForExit(2_000);
  }
}

let shared: ExecutorClient | undefined;

/** 进程级共享一个执行器：无状态、常驻，服务停止/重启时经 closeExecutor 显式关闭 */
export function getExecutor(): ExecutorClient {
  shared ??= new ExecutorClient();
  return shared;
}

/** 关闭当前共享执行器实例（下次调用 getExecutor 时按需拉起新实例） */
export async function closeExecutor(): Promise<void> {
  const current = shared;
  shared = undefined;
  if (current) {
    await current.close();
  }
}

export interface ExecutorProbe {
  ok: boolean;
  detail?: string;
}

/** 状态灯用：临时起一个执行器进程发 ping，不动共享实例；2 秒内回不来算异常 */
export async function probeExecutorHandshake(): Promise<ExecutorProbe> {
  const binary = executorBinaryPath();
  if (!existsSync(binary)) {
    return { ok: false, detail: missingExecutorMessage(binary) };
  }
  return new Promise((resolve) => {
    let child: ChildProcess | null = null;
    let settled = false;
    let buffer = "";
    let timer: NodeJS.Timeout | undefined;
    const finish = (result: ExecutorProbe): void => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      child?.kill();
      resolve(result);
    };
    timer = setTimeout(() => finish({ ok: false, detail: "执行器 2s 内没有响应 ping" }), 2_000);
    const probeEnv = { ...process.env };
    delete probeEnv.NEXUS_OUTPUT_DIR;
    child = spawn(binary, [], {
      stdio: ["pipe", "pipe", "ignore"],
      windowsHide: true,
      env: probeEnv,
    });
    child.on("error", (err) => finish({ ok: false, detail: `执行器启动失败: ${err.message}` }));
    child.on("exit", (code) =>
      finish({ ok: false, detail: `执行器在响应 ping 前退出（exit ${code ?? "signal"}）` }),
    );
    child.stdout?.setEncoding("utf8");
    child.stdout?.on("data", (chunk: string) => {
      buffer += chunk;
      const nl = buffer.indexOf("\n");
      if (nl < 0) return;
      const line = buffer.slice(0, nl).trim();
      if (!line) return;
      try {
        const parsed = JSON.parse(line) as { id?: unknown; ok?: unknown; pong?: unknown };
        if (parsed.id === 1 && parsed.ok === true && parsed.pong === true) {
          finish({ ok: true });
        } else {
          finish({ ok: false, detail: "执行器 ping 响应格式不对" });
        }
      } catch {
        // 非 JSON 行不是本探测关心的内容，忽略
      }
    });
    child.stdin?.on("error", () => {});
    child.stdin?.write(`${JSON.stringify({ id: 1, op: "ping" })}\n`);
  });
}
