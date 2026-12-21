import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";

const REPO_ROOT = path.resolve(import.meta.dirname, "..");

function readUtf8(relPath) {
  return fs.readFileSync(path.join(REPO_ROOT, relPath), "utf8");
}

function listPermNames(cap) {
  return (cap.permissions || []).map((p) =>
    typeof p === "string" ? p : p && typeof p === "object" ? p.identifier : ""
  );
}

test("DesktopTitleBar 不得同时使用 data-tauri-drag-region 与手动双击 toggleMaximize（防止双击最大化瞬间缩回）", () => {
  const text = readUtf8("web/src/components/desktop/DesktopTitleBar.tsx");
  const hasDragAttr = /\bdata-tauri-drag-region\b/.test(text);
  const hasManualDblClick =
    /e\.detail\s*===\s*2/.test(text) && /chrome\.toggleMaximize\s*\(/.test(text);
  assert.equal(
    hasDragAttr,
    false,
    "DesktopTitleBar.tsx 应移除 data-tauri-drag-region，避免与 React onMouseDown 双重触发 toggleMaximize"
  );
  assert.equal(
    hasManualDblClick,
    true,
    "DesktopTitleBar.tsx 应保留单一 React onMouseDown 双击 toggleMaximize 逻辑"
  );
});

test("src-tauri/capabilities/default.json 收敛冗余权限并保留必需的 opener:allow-open-url", () => {
  const cap = JSON.parse(readUtf8("src-tauri/capabilities/default.json"));
  const names = listPermNames(cap);
  const forbidden = [
    "dialog:default",
    "opener:allow-reveal-item-in-dir",
    "core:window:allow-request-user-attention",
    "core:event:allow-emit",
  ];
  for (const perm of forbidden) {
    assert.ok(
      !names.includes(perm),
      `default.json 不应包含前端未使用的冗余权限: ${perm}`
    );
  }
  const openerPerm = (cap.permissions || []).find(
    (p) => typeof p === "object" && p && p.identifier === "opener:allow-open-url"
  );
  assert.ok(openerPerm, "default.json 必须保留 opener:allow-open-url");
  const urls = (openerPerm.allow || []).map((a) => a.url);
  assert.ok(urls.includes("https://**"), "default.json 缺少 https://** 放行规则");
  assert.ok(urls.includes("http://**"), "default.json 缺少 http://** 放行规则");
});

test("src-tauri/capabilities/approval.json 收敛审批小窗未使用的置顶切换权限", () => {
  const cap = JSON.parse(readUtf8("src-tauri/capabilities/approval.json"));
  const names = listPermNames(cap);
  const forbidden = [
    "core:window:allow-set-always-on-top",
    "core:window:allow-is-always-on-top",
  ];
  for (const perm of forbidden) {
    assert.ok(
      !names.includes(perm),
      `approval.json 不应包含审批小窗未使用的权限: ${perm}`
    );
  }
});

function walkRsFiles(dir, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === "target" || entry.name.startsWith(".")) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walkRsFiles(full, out);
    else if (entry.name.endsWith(".rs")) out.push(full);
  }
  return out;
}

function stripLineComments(src) {
  return src.replace(/\/\/.*$/gm, "");
}

export function hasDetachedNoWindowConflict(src) {
  const code = stripLineComments(src);
  return /creation_flags\s*\([^)]*(?:DETACHED_PROCESS[^)]*CREATE_NO_WINDOW|CREATE_NO_WINDOW[^)]*DETACHED_PROCESS)/s.test(
    code
  );
}

export function hasNonblockingAcceptWithoutReset(src) {
  const code = stripLineComments(src);
  return (
    /\.set_nonblocking\s*\(\s*true\s*\)/.test(code) &&
    /\.accept\s*\(\s*\)/.test(code) &&
    !/\.set_nonblocking\s*\(\s*false\s*\)/.test(code)
  );
}

test("Windows 进程创建严禁混用互斥标志 DETACHED_PROCESS | CREATE_NO_WINDOW", () => {
  const files = [
    ...walkRsFiles(path.join(REPO_ROOT, "crates")),
    ...walkRsFiles(path.join(REPO_ROOT, "src-tauri")),
  ];
  assert.ok(files.length > 0, "应扫描到 Rust 源文件");
  for (const file of files) {
    const src = fs.readFileSync(file, "utf8");
    assert.equal(
      hasDetachedNoWindowConflict(src),
      false,
      `${path.relative(REPO_ROOT, file)} 混用了互斥标志 DETACHED_PROCESS 与 CREATE_NO_WINDOW，请改用 CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`
    );
  }
});

test("Windows Winsock2：非阻塞 TcpListener 的 accept() 必须对已接受连接显式调用 set_nonblocking(false)", () => {
  const files = [
    ...walkRsFiles(path.join(REPO_ROOT, "crates")),
    ...walkRsFiles(path.join(REPO_ROOT, "src-tauri")),
  ];
  for (const file of files) {
    const src = fs.readFileSync(file, "utf8");
    assert.equal(
      hasNonblockingAcceptWithoutReset(src),
      false,
      `${path.relative(REPO_ROOT, file)} 对监听套接字调用了 set_nonblocking(true) 与 accept()，但未调用 set_nonblocking(false)；Windows 下新连接会继承非阻塞模式导致首读 WouldBlock / ECONNRESET`
    );
  }
});
