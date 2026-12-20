import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dirname, "..");
const WEB_SRC = path.join(REPO_ROOT, "web", "src");

function collectTsFiles(dir) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...collectTsFiles(full));
    } else if (entry.isFile() && /\.(ts|tsx)$/.test(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

test("web/src 禁止在 tauriDesktop.ts 之外直接调用 window.open / globalThis.open / target=_blank（Tauri 2 WebView 会静默拦截）", () => {
  const offenders = [];
  const allowedBridge = path.normalize(path.join(WEB_SRC, "lib", "tauriDesktop.ts"));
  for (const file of collectTsFiles(WEB_SRC)) {
    if (path.normalize(file) === allowedBridge) continue;
    const text = fs.readFileSync(file, "utf8");
    if (
      /\b(?:window|globalThis)\.open\s*\(/.test(text) ||
      /<a\b[^>]*\btarget\s*=\s*["']_blank["']/.test(text)
    ) {
      offenders.push(path.relative(REPO_ROOT, file).replace(/\\/g, "/"));
    }
  }
  assert.deepEqual(
    offenders,
    [],
    `发现绕过 Tauri opener 插件直接打开外链的文件: ${offenders.join(", ")}`
  );
});

test("tauriDesktop.ts 导出 openExternalUrl，做严格 URL 校验并经 plugin:opener|open_url 打开系统默认浏览器", () => {
  const bridgePath = path.join(WEB_SRC, "lib", "tauriDesktop.ts");
  const text = fs.readFileSync(bridgePath, "utf8");
  assert.match(text, /export\s+async\s+function\s+openExternalUrl\b/);
  assert.match(text, /new\s+URL\(/);
  assert.match(text, /parsed\.protocol\s*!==\s*["']http:["']/);
  assert.match(text, /invoke\([^)]*["']plugin:opener\|open_url["']/);
});

test("src-tauri/capabilities/default.json 为主窗口放行 opener:allow-open-url (http/https)", () => {
  const capPath = path.join(REPO_ROOT, "src-tauri", "capabilities", "default.json");
  const cap = JSON.parse(fs.readFileSync(capPath, "utf8"));
  const openerPerm = (cap.permissions || []).find(
    (p) => typeof p === "object" && p && p.identifier === "opener:allow-open-url"
  );
  assert.ok(openerPerm, "缺少 opener:allow-open-url 权限");
  const urls = (openerPerm.allow || []).map((a) => a.url);
  assert.ok(urls.includes("https://**"), "缺少 https://** 放行规则");
  assert.ok(urls.includes("http://**"), "缺少 http://** 放行规则");
});
