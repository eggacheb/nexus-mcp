export function formatPath(input?: string | null): string {
  if (!input) return "";
  if (/^https?:\/\//i.test(input)) return input;
  let normalized = input.replace(/\\/g, "/").replace(/\/{2,}/g, "/");
  if (normalized.length > 1 && !/^[A-Za-z]:\/$/.test(normalized)) {
    normalized = normalized.replace(/\/+$/, "");
  }
  return normalized;
}
