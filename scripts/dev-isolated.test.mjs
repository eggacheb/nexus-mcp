import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import net from 'node:net';
import { spawn, execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';

const execFileAsync = promisify(execFile);
const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '..');
const SCRIPT_PATH = path.join(REPO_ROOT, 'scripts', 'dev-isolated.mjs');

async function getFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      srv.close(() => resolve(port));
    });
  });
}

async function waitForHealth(port, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  let lastErr = null;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`http://127.0.0.1:${port}/health`, {
        signal: AbortSignal.timeout(1500),
      });
      if (res.ok) {
        return await res.json();
      }
      lastErr = new Error(`HTTP ${res.status}`);
    } catch (err) {
      lastErr = err;
    }
    await new Promise((r) => setTimeout(r, 200));
  }
  throw lastErr ?? new Error('health check timed out');
}

test('buildIsolatedSpec 默认将运行态数据限定在 .scratch/isolated-run 并注入隔离环境变量', async () => {
  const mod = await import('./dev-isolated.mjs');
  const spec = mod.buildIsolatedSpec({ repoRoot: REPO_ROOT, env: {}, argv: [] });

  const expectedDir = path.join(REPO_ROOT, '.scratch', 'isolated-run');
  assert.equal(spec.workdir, expectedDir);
  assert.equal(spec.configPath, path.join(expectedDir, 'config.json'));
  assert.equal(spec.sandboxDir, path.join(expectedDir, 'sandbox'));
  assert.equal(spec.mcpPort, 18787);
  assert.equal(spec.panelPort, 18788);

  assert.equal(spec.childEnv.NEXUS_MCP_CONFIG, path.join(expectedDir, 'config.json'));
  assert.equal(spec.childEnv.NEXUS_TRAY_WORKDIR, expectedDir);
  assert.equal(spec.childEnv.NEXUS_TUNNEL_EXTERNAL, 'off');
  assert.equal(spec.childEnv.NEXUS_TRAY_MCP_PORT, '18787');
  assert.equal(spec.childEnv.NEXUS_TRAY_PANEL_PORT, '18788');
  assert.ok(
    spec.childEnv.NEXUS_TRAY_MUTEX && spec.childEnv.NEXUS_TRAY_MUTEX.includes('18787'),
    'NEXUS_TRAY_MUTEX 应包含隔离标识与端口'
  );
  assert.notEqual(
    path.resolve(spec.configPath),
    path.resolve(REPO_ROOT, 'config.json'),
    '绝不能指向仓库根 config.json'
  );
});

test('buildIsolatedSpec 拦截端口冲突与指向仓库根 config.json（含 Windows 大小写变体）', async () => {
  const mod = await import('./dev-isolated.mjs');
  assert.throws(
    () =>
      mod.buildIsolatedSpec({
        repoRoot: REPO_ROOT,
        env: {},
        argv: ['--port', '18787', '--panel-port', '18787'],
      }),
    /不能相同/
  );
  const rootVariant = process.platform === 'win32' ? REPO_ROOT.toLowerCase() : REPO_ROOT;
  assert.throws(
    () =>
      mod.buildIsolatedSpec({
        repoRoot: REPO_ROOT,
        env: {},
        argv: ['--workdir', rootVariant],
      }),
    /仓库根 config\.json/
  );
});

test('ensureIsolatedConfig 生成独立配置，并在未显式覆盖端口时保留手动修改的端口', async () => {
  const mod = await import('./dev-isolated.mjs');
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nexus-iso-cfg-'));
  try {
    const spec = mod.buildIsolatedSpec({
      repoRoot: REPO_ROOT,
      env: {},
      argv: ['--workdir', tmpDir, '--port', '28787', '--panel-port', '28788'],
    });
    mod.ensureIsolatedConfig(spec);

    const cfg = JSON.parse(fs.readFileSync(spec.configPath, 'utf8'));
    assert.equal(cfg.root, spec.sandboxDir);
    assert.equal(cfg.port, 28787);
    assert.equal(cfg.panelPort, 28788);
    assert.ok(typeof cfg.token === 'string' && cfg.token.length >= 24, '应生成随机隔离令牌');

    // 未显式传参时不应覆盖已有手动端口
    const rerunSpec = mod.buildIsolatedSpec({
      repoRoot: REPO_ROOT,
      env: {},
      argv: ['--workdir', tmpDir],
    });
    mod.ensureIsolatedConfig(rerunSpec);
    const cfgAfter = JSON.parse(fs.readFileSync(spec.configPath, 'utf8'));
    assert.equal(cfgAfter.port, 28787);
    assert.equal(cfgAfter.panelPort, 28788);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('桌面端 --dry-run 模式输出完整隔离契约（含 NEXUS_TRAY_SERVER_BIN 与互斥锁）', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nexus-iso-dry-'));
  try {
    const { stdout } = await execFileAsync(
      process.execPath,
      [SCRIPT_PATH, '--dry-run', '--workdir', tmpDir],
      { cwd: REPO_ROOT, timeout: 15000 }
    );
    const parsed = JSON.parse(stdout);
    assert.equal(parsed.mode, 'desktop');
    assert.equal(parsed.workdir, tmpDir);
    assert.ok(parsed.targetBin.includes('nexus-mcp'));
    assert.ok(parsed.serverBin.includes('nexus-server'));
    assert.ok(parsed.mutex.includes('18787'));
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('dev-isolated.mjs 不包含本机绝对路径硬编码、私密令牌或术语禁用词', () => {
  const src = fs.readFileSync(SCRIPT_PATH, 'utf8');
  assert.doesNotMatch(src, /[A-Z]:\\\\(?:code|Users|Program Files)/i);
  assert.doesNotMatch(src, /\/Users\/[A-Za-z0-9._-]+/);
  assert.doesNotMatch(src, /LOCALAPPDATA.*Programs.*nexus-mcp/i);
  assert.doesNotMatch(src, /\b(sk-|ghp_|github_pat_|nxp1_)[A-Za-z0-9_-]{8,}/);
  for (const forbidden of ['控制台', '控制面板', 'dashboard', '托盘客户端', '启动器']) {
    assert.equal(src.includes(forbidden), false, `不应包含术语禁用词: ${forbidden}`);
  }
});

test('实测 --server-only 在隔离临时目录与独立端口拉起服务并响应 /health', async () => {
  const mod = await import('./dev-isolated.mjs');
  const mcpPort = await getFreePort();
  const panelPort = await getFreePort();
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nexus-iso-live-'));

  const child = spawn(
    process.execPath,
    [
      SCRIPT_PATH,
      '--server-only',
      '--workdir',
      tmpDir,
      '--port',
      String(mcpPort),
      '--panel-port',
      String(panelPort),
    ],
    {
      cwd: REPO_ROOT,
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
      detached: process.platform !== 'win32',
    }
  );

  let stderr = '';
  child.stderr.on('data', (chunk) => {
    stderr += chunk.toString('utf8');
  });

  try {
    const health = await waitForHealth(mcpPort, 15000);
    assert.equal(typeof health.version, 'string');
    assert.equal(typeof health.pid, 'number');
    assert.equal(fs.existsSync(path.join(tmpDir, 'config.json')), true);
  } catch (err) {
    throw new Error(`隔离实例 /health 失败: ${err.message}\nstderr:\n${stderr}`);
  } finally {
    await mod.killProcessTree(child.pid);
    await new Promise((resolve) => {
      if (child.exitCode !== null || child.signalCode !== null) return resolve();
      const timer = setTimeout(resolve, 3000);
      child.once('exit', () => {
        clearTimeout(timer);
        resolve();
      });
    });
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
