import { existsSync } from "node:fs";
import path from "node:path";
import { log } from "./log.js";
import { isPackaged } from "./paths.js";

export type ShellKind = "auto" | "git-bash" | "pwsh" | "powershell" | "zsh" | "bash";
export type ConfiguredShellKind = "auto" | "git-bash" | "pwsh" | "zsh" | "bash";
export type ResolvedShellKind = "git-bash" | "pwsh" | "zsh" | "bash";

export interface ShellSpec {
  kind: ResolvedShellKind;
  program: string;
}

type PathExistsFn = (p: string) => boolean;

/** 当前平台可选的 Shell 列表（面板下拉框与配置校验同源复用） */
export function supportedShellsForPlatform(
  platform: NodeJS.Platform = process.platform,
): ReadonlyArray<ConfiguredShellKind> {
  return platform === "win32" ? ["auto", "git-bash", "pwsh"] : ["auto", "zsh", "bash"];
}

function isWindowsSystemDir(dir: string): boolean {
  const normalized = dir.replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase();
  return (
    normalized.endsWith("\\windows\\system32") ||
    normalized.endsWith("\\windows\\syswow64") ||
    normalized.includes("\\windows\\system32\\") ||
    normalized.includes("\\windows\\syswow64\\")
  );
}

/**
 * 探测 Windows Git Bash 路径：
 * 1. 显式环境变量 NEXUS_GIT_BASH（最高优先，便于测试与手动覆盖）；
 * 2. 常见安装目录（ProgramFiles / ProgramFiles(x86) / LOCALAPPDATA / Scoop）；
 * 3. 从 PATH 中的 git.exe 或非 System32 的 bash.exe 反推（兼容任意盘符/自定义安装路径）；
 * 4. 全部未命中时回退默认路径，交由上层统一报错。
 */
export function gitBashPath(
  env: NodeJS.ProcessEnv = process.env,
  exists: PathExistsFn = existsSync,
): string {
  const override = env.NEXUS_GIT_BASH;
  if (override && override.trim()) return path.resolve(override.trim());

  const programFiles = env.ProgramFiles ?? "C:\\Program Files";
  const defaultPath = path.win32.join(programFiles, "Git", "bin", "bash.exe");
  if (exists(defaultPath)) return defaultPath;

  const fixedCandidates: string[] = [];
  const programFilesX86 = env["ProgramFiles(x86)"];
  if (programFilesX86 && programFilesX86.trim()) {
    fixedCandidates.push(path.win32.join(programFilesX86.trim(), "Git", "bin", "bash.exe"));
  }
  const localAppData = env.LOCALAPPDATA;
  if (localAppData && localAppData.trim()) {
    fixedCandidates.push(path.win32.join(localAppData.trim(), "Programs", "Git", "bin", "bash.exe"));
  }
  const userProfile = env.USERPROFILE;
  if (userProfile && userProfile.trim()) {
    fixedCandidates.push(
      path.win32.join(userProfile.trim(), "scoop", "apps", "git", "current", "bin", "bash.exe"),
    );
  }
  for (const candidate of fixedCandidates) {
    if (exists(candidate)) return candidate;
  }

  const rawPath = env.PATH ?? env.Path ?? "";
  if (rawPath) {
    const seen = new Set<string>();
    for (const rawEntry of rawPath.split(";")) {
      const dir = rawEntry.trim().replace(/^"+|"+$/g, "");
      if (!dir) continue;
      const key = dir.toLowerCase();
      if (seen.has(key)) continue;
      seen.add(key);

      // 优先通过 git.exe 所在目录反推 Git Bash（例如 D:\Git\cmd\git.exe -> D:\Git\bin\bash.exe）
      if (exists(path.win32.join(dir, "git.exe"))) {
        const derived = [
          path.win32.join(dir, "bash.exe"),
          path.win32.resolve(dir, "..", "bin", "bash.exe"),
          path.win32.resolve(dir, "..", "..", "bin", "bash.exe"),
          path.win32.resolve(dir, "..", "usr", "bin", "bash.exe"),
        ];
        for (const candidate of derived) {
          if (exists(candidate)) return candidate;
        }
      }

      // 其次直接检查 PATH 中的 bash.exe，排除 System32/SysWOW64 下的 WSL bash
      if (!isWindowsSystemDir(dir)) {
        const directBash = path.win32.join(dir, "bash.exe");
        if (exists(directBash)) return directBash;
      }
    }
  }

  return defaultPath;
}

function posixShellKindFromPath(shellPath: string): "zsh" | "bash" | null {
  const base = path.posix.basename(shellPath);
  if (base === "zsh" || base === "bash") return base;
  return null;
}

function findUnixShell(
  kind: "zsh" | "bash",
  env: NodeJS.ProcessEnv,
  exists: PathExistsFn,
): ShellSpec | null {
  const envShell = env.SHELL?.trim();
  if (envShell && posixShellKindFromPath(envShell) === kind && exists(envShell)) {
    return { kind, program: envShell };
  }
  const candidates = [`/bin/${kind}`, `/opt/homebrew/bin/${kind}`, `/usr/local/bin/${kind}`];
  for (const candidate of candidates) {
    if (exists(candidate)) return { kind, program: candidate };
  }
  return null;
}

function resolveUnixAutoShell(env: NodeJS.ProcessEnv, exists: PathExistsFn): ShellSpec | null {
  // 优先读取 $SHELL，过滤 fish/nu 等非 POSIX Shell，不匹配则回退 /bin/zsh -> /bin/bash
  const envShell = env.SHELL?.trim();
  if (envShell) {
    const kind = posixShellKindFromPath(envShell);
    if (kind && exists(envShell)) {
      return { kind, program: envShell };
    }
  }
  if (exists("/bin/zsh")) return { kind: "zsh", program: "/bin/zsh" };
  if (exists("/bin/bash")) return { kind: "bash", program: "/bin/bash" };
  return null;
}

/** shell 配置 → 具体执行程序（支持注入 platform/env/exists 便于跨平台单测） */
export function resolveShellForPlatform(
  shell: ShellKind,
  platform: NodeJS.Platform = process.platform,
  env: NodeJS.ProcessEnv = process.env,
  exists: PathExistsFn = existsSync,
): ShellSpec {
  if (platform === "win32") {
    if (shell === "pwsh") return { kind: "pwsh", program: "pwsh" };
    // 打包版里 auto 可能在缺 Git Bash 的机器上降级放行，真要用 shell 时才在这里报错
    const bash = gitBashPath(env, exists);
    if (!exists(bash)) {
      throw new Error(
        `找不到 Git Bash（${bash}），这条工具需要命令执行。装一个 Git for Windows 即可，` +
          "或在 config.json 里把 shell 改成 pwsh；read/write/edit/glob/grep 不需要它。",
      );
    }
    return { kind: "git-bash", program: bash };
  }

  if (shell === "pwsh") return { kind: "pwsh", program: "pwsh" };
  if (shell === "zsh" || shell === "bash") {
    const found = findUnixShell(shell, env, exists);
    if (!found) {
      throw new Error(
        `找不到 ${shell}（已检查 /bin/${shell} 与 Homebrew 目录），这条工具需要命令执行。请在 config.json 里把 shell 改成 auto 或其他可用 POSIX Shell。`,
      );
    }
    return found;
  }
  if (shell === "auto") {
    const found = resolveUnixAutoShell(env, exists);
    if (!found) {
      throw new Error(
        "找不到可用的 POSIX Shell（已尝试 $SHELL、/bin/zsh、/bin/bash），这条工具需要命令执行；read/write/edit/glob/grep 不需要它。",
      );
    }
    return found;
  }
  throw new Error(`当前平台不支持 shell "${shell}"，请在 config.json 里改成 auto、zsh 或 bash。`);
}

/** shell 配置在启动时校验，坏了直接不让服务起来；面板快捷设置保存前也走这道校验 */
export function validateShellForPlatform(
  shell: unknown,
  platform: NodeJS.Platform = process.platform,
  packaged: boolean = isPackaged,
  env: NodeJS.ProcessEnv = process.env,
  exists: PathExistsFn = existsSync,
): asserts shell is ConfiguredShellKind {
  if (shell === "powershell") {
    const suggestion =
      platform === "win32" ? "pwsh（PowerShell 7）或 git-bash" : `"auto"、"zsh" 或 "bash"`;
    throw new Error(
      "shell 配置为 powershell（Windows PowerShell 5.1）不受支持：5.1 的控制台编码跟随系统代码页，" +
        "中文系统下子进程输出会乱码，无法满足工具输出一律 UTF-8 的约定。" +
        `请把 config.json 里的 shell 改成 ${suggestion}。`,
    );
  }
  const supported = supportedShellsForPlatform(platform);
  if (typeof shell !== "string" || !supported.includes(shell as ConfiguredShellKind)) {
    const quoted = supported.map((item) => `"${item}"`).join(" / ");
    throw new Error(`config.json 的 shell 只支持 ${quoted}，收到 ${JSON.stringify(shell)}`);
  }

  if (platform === "win32") {
    if (shell === "auto" || shell === "git-bash") {
      const bash = gitBashPath(env, exists);
      if (!exists(bash)) {
        // 显式选了 git-bash 就是用户点名要它，缺了必须报错。
        // auto 在打包版里降级成警告：没装过开发工具链的机器也要能先跑文件类工具，
        // bash / job_* 等真要用 shell 的时候再由 resolveShell 报错。
        if (shell === "git-bash" || !packaged) {
          throw new Error(
            `找不到 Git Bash（${bash}）。请安装 Git for Windows，或在 config.json 里显式指定 shell 为 pwsh。`,
          );
        }
        log(
          `没找到 Git Bash（${bash}）：bash 与 job_* 会报错，read/write/edit/glob/grep 不受影响。` +
            "需要命令执行时装一个 Git for Windows，或在 config.json 里把 shell 改成 pwsh。",
        );
      }
    }
    return;
  }

  if (shell === "auto") {
    if (!resolveUnixAutoShell(env, exists)) {
      if (!packaged) {
        throw new Error("找不到可用的 POSIX Shell（/bin/zsh 或 /bin/bash）。");
      }
      log(
        "没找到可用的 POSIX Shell（/bin/zsh 或 /bin/bash）：bash 与 job_* 会报错，read/write/edit/glob/grep 不受影响。",
      );
    }
  } else if (shell === "zsh" || shell === "bash") {
    if (!findUnixShell(shell, env, exists)) {
      throw new Error(`找不到 ${shell}（已检查 /bin/${shell} 与 Homebrew 目录），请在 config.json 里改为 auto。`);
    }
  }
}

/** 仅凭配置安全推断展示用 Shell 名称，不抛错以免缺 Shell 时阻断非 shell 工具注册 */
export function configuredShellLabel(
  shell: ShellKind,
  platform: NodeJS.Platform = process.platform,
  env: NodeJS.ProcessEnv = process.env,
  exists: PathExistsFn = existsSync,
): ResolvedShellKind {
  if (platform === "win32") {
    return shell === "pwsh" ? "pwsh" : "git-bash";
  }
  if (shell === "zsh" || shell === "bash" || shell === "pwsh") return shell;
  const resolved = resolveUnixAutoShell(env, exists);
  return resolved ? resolved.kind : "zsh";
}

/** 面向模型的宿主操作系统展示名称 */
export function hostOsLabel(platform: NodeJS.Platform = process.platform): string {
  if (platform === "win32") return "Windows";
  if (platform === "darwin") return "macOS";
  return platform;
}
