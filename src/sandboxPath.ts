import path from "node:path";

/** Windows 驱动器相对路径（如 C:sub、d:foo/bar）：盘符后未紧跟 / 或 \，path.resolve 会借进程当前盘目录展开 */
const WINDOWS_DRIVE_RELATIVE_RE = /^[A-Za-z]:(?![\\/])/;

function assertNotDriveRelative(input: string): void {
  if (WINDOWS_DRIVE_RELATIVE_RE.test(input)) {
    throw new Error(
      `非法路径（拒绝 Windows 盘符相对路径）: ${input}；请使用相对沙箱根的路径或完整绝对路径`,
    );
  }
}

/**
 * 必填目标路径（read 可为文件或目录，write / edit 为文件）：拦截空串与 Windows 盘符相对路径后转为绝对坐标；
 * 遵照 ADR-0001，沙箱边界的词法与真实路径双道校验统一由 Rust 执行层裁决。
 */
export function resolveRequiredFileTarget(
  root: string,
  filePath: string,
): { root: string; path: string } {
  const trimmed = filePath?.trim() ?? "";
  if (!trimmed) {
    throw new Error("path 不能为空");
  }
  assertNotDriveRelative(trimmed);
  return { root, path: path.resolve(root, filePath) };
}

/**
 * 可选目录参数（bash/job_start 的 cwd、glob/grep 的搜索起点 path）：
 * 未传、纯空白或字面量 "null"/"undefined"（忽略首尾空白与大小写）一律回退到沙箱根，
 * 其余非空先拦盘符相对路径再转为绝对坐标交执行层双道验根。
 */
export function resolveOptionalDir(root: string, dirInput: string | undefined): string {
  const trimmed = dirInput?.trim();
  if (!trimmed) return root;
  const lowered = trimmed.toLowerCase();
  if (lowered === "null" || lowered === "undefined") return root;
  assertNotDriveRelative(trimmed);
  return path.resolve(root, trimmed);
}

/** 相对根目录展示，便于把结果喂给模型时更短（Windows 兼容盘符大小写差异） */
export function displayPath(root: string, abs: string): string {
  let normalizedAbs = abs;
  if (
    process.platform === "win32" &&
    /^[A-Za-z]:/.test(root) &&
    /^[A-Za-z]:/.test(abs) &&
    root[0]!.toLowerCase() === abs[0]!.toLowerCase()
  ) {
    normalizedAbs = root[0]! + abs.slice(1);
  }
  const rel = path.relative(root, normalizedAbs);
  return rel === "" ? "." : rel.split(path.sep).join("/");
}
