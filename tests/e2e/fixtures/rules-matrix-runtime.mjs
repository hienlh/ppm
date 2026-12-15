import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { copyFileSync, cpSync, mkdirSync, openSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';
import { createServer } from 'node:net';

export const need = key => process.env[key] || assert.fail(`${key} is required`);
export const delay = ms => new Promise(r => setTimeout(r, ms));
export async function until(label, fn, timeout = 15000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) { const value = await fn(); if (value) return value; await delay(150); }
  throw Error(`Timed out: ${label}`);
}
export function memoryGate() {
  const minimum = Number(process.env.RULES_MATRIX_MIN_FREE_GB ?? 10);
  assert.ok(Number.isFinite(minimum) && minimum >= 2, 'memory floor must be at least 2 GB');
  const kb = Number(execFileSync('powershell.exe', ['-NoProfile', '-Command', '(Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory'], { encoding: 'utf8', windowsHide: true }).trim());
  assert.ok(kb / 1024 ** 2 > minimum, `MEMORY_GATE: ${Math.round(kb / 1024 ** 2 * 10) / 10} GB free commit; require >${minimum} GB`);
}
async function freePort(port) {
  const s = createServer();
  await new Promise((ok, no) => { s.once('error', no); s.listen(port, '127.0.0.1', ok); });
  await new Promise(r => s.close(r));
}
export async function start({ sessionTools = false, codexFixture } = {}) {
  assert.equal(process.platform, 'win32', 'Run browser matrix on Windows');
  memoryGate();
  const out = resolve(process.argv[2] ?? assert.fail('fresh output directory required'));
  assert.match(out, /^D:\\/i, 'Scratch output must be on D:');
  // mkdir without recursive refuses reuse, including a live or previously seeded database.
  mkdirSync(out);
  const port = Number(need('PORT'));
  assert.ok(Number.isInteger(port) && port > 1024 && port < 65535 && ![3210, 3214, 8080, 8081, 8097].includes(port) && !(port >= 8471 && port <= 8479), 'safe scratch port');
  await freePort(port);
  const home = join(out, 'home'), rsHome = join(out, 'rust'), bin = join(out, 'bin'), project = join(out, 'matrix');
  for (const path of [home, rsHome, bin, project, join(out, 'tmp')]) mkdirSync(path);
  mkdirSync(join(rsHome, 'assistant', 'ppm'), { recursive: true });
  const exe = join(bin, 'ppm.exe');
  copyFileSync(need('PPM_RS_BINARY'), exe);
  cpSync(need('PPM_RS_WEB'), join(bin, 'web'), { recursive: true });
  for (const folder of ['app', 'node_modules']) cpSync(join(dirname(need('PPM_RS_BINARY')), folder), join(bin, folder), { recursive: true });
  const env = { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH,
    HOME: home, USERPROFILE: home, APPDATA: join(home, 'AppData'), LOCALAPPDATA: join(home, 'Local'),
    TEMP: join(out, 'tmp'), TMP: join(out, 'tmp'), PPM_HOME: rsHome, PPM_RS_HOME: rsHome,
    PPM_RS_PORT: String(port), NODE_OPTIONS: '--max-old-space-size=4096',
    PPM_RS_CLAUDE_CLI: fileURLToPath(new URL(sessionTools ? './rules-matrix-session-cli.mjs' : './rules-matrix-claude.mjs', import.meta.url)),
    PPM_MATRIX_OUTPUT: out,
    PPM_RS_CLAUDE_SDK_HOST: '1',
    HTTP_PROXY: 'http://127.0.0.1:9', HTTPS_PROXY: 'http://127.0.0.1:9', NO_PROXY: '127.0.0.1,localhost' };
  if (sessionTools || codexFixture) {
    const fixture = codexFixture ?? fileURLToPath(new URL('./rules-matrix-codex.mjs', import.meta.url));
    env.PPM_RS_CODEX_CLI = join(bin, 'matrix-codex.cmd');
    writeFileSync(env.PPM_RS_CODEX_CLI, `@echo off\r\n"${process.execPath}" "${fixture}" %*\r\n`);
  }
  const children = [];
  let stopped = false;
  const stop = () => {
    if (stopped) return;
    stopped = true;
    // Capture descendants while their parent IDs are still available. No name/pattern kills.
    const roots = children.filter(c => c.exitCode === null && c.signalCode === null).map(c => c.pid).filter(Boolean);
    if (!roots.length) return;
    let owned = [...roots];
    try {
      const rows = JSON.parse(execFileSync('powershell.exe', ['-NoProfile', '-Command',
        'Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId | ConvertTo-Json -Compress'], { encoding: 'utf8', windowsHide: true }));
      for (let i = 0; i < owned.length; i++) for (const row of rows) {
        if (row.ParentProcessId === owned[i] && !owned.includes(row.ProcessId)) owned.push(row.ProcessId);
      }
      writeFileSync(join(out, 'cleanup-pids.json'), JSON.stringify(owned));
    } catch { /* Root handles remain available even if process enumeration fails. */ }
    for (const pid of owned.reverse()) { try { process.kill(pid); } catch {} }
  };
  process.on('exit', stop);
  const fixture = new URL('./telegram-bridge-peer.ts', import.meta.url).href;
  const tg = spawn('bun', ['-e', `const {peer}=await import(${JSON.stringify(fixture)}); console.log(peer().port);`], { env, windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'] });
  children.push(tg);
  const tgPort = await new Promise((ok, no) => {
    let buffer = ''; const timer = setTimeout(() => no(Error('Telegram fixture startup timed out')), 10000);
    tg.stdout.on('data', b => { buffer += b; if (buffer.includes('\n')) { clearTimeout(timer); ok(Number(buffer.trim())); } });
    tg.on('error', no); tg.on('exit', () => no(Error('Telegram fixture exited')));
  });
  env.PPM_TELEGRAM_API_BASE = `http://127.0.0.1:${tgPort}`;
  const log = openSync(join(out, 'server.log'), 'a');
  const server = spawn(exe, ['__serve__', String(port), '127.0.0.1'], { cwd: out, env, windowsHide: true, stdio: ['ignore', log, log] });
  children.push(server);
  writeFileSync(join(out, 'pids.json'), JSON.stringify(children.map(c => c.pid)));
  const base = `http://127.0.0.1:${port}`;
  await until('scratch server health', async () => {
    assert.equal(server.exitCode, null, 'scratch server still running');
    return fetch(base + '/api/health').then(r => r.ok, () => false);
  }, 30000);
  const db = new DatabaseSync(join(rsHome, 'ppm-rs.db'));
  db.exec('PRAGMA busy_timeout=5000');
  // Extensions are outside this rules gate; do not launch unrelated extension workers.
  db.exec('UPDATE extension_catalog SET enabled=0');
  const token = db.prepare('SELECT token FROM auth').get().token;
  const call = async (method, path, body) => {
    const response = await fetch(base + path, { method, headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json', 'Sec-Fetch-Site': 'same-origin' }, body: body === undefined ? undefined : JSON.stringify(body) });
    const json = await response.json();
    assert.ok(response.ok, `${method} ${path}: ${response.status} ${json.error ?? ''}`);
    return json.data;
  };
  for (const intro of (await call('GET', '/api/feature-intros')).pending ?? []) await call('POST', `/api/feature-intros/${intro.id}/answer`, { answer: 'off' });
  return { out, home, rsHome, env, db, token, base, project, call, tgApi: env.PPM_TELEGRAM_API_BASE, stop, children };
}
