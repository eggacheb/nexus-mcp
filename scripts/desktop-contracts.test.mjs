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
