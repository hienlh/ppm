// Windows only. The PPM Assistant's two admin-unlock tools through a real Assistant session of a scratch Rust PPM
// (a console-host-test-pipes build; own HOME, USERPROFILE, PPM_RS_HOME), a deterministic model boundary and a
// stand-in Console Host on its control pipe. Full mode is ON throughout: it must not skip the card.
//   node tests/e2e/admin-unlock-assistant-e2e.mjs <out> <package>
import assert from 'node:assert/strict';
import { spawn, execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { startFakeConsoleHost } from './fixtures/fake-console-host.mjs';
import { until } from './fixtures/rd-touch-scratch.mjs';

assert.equal(process.platform, 'win32');
const [outArg, packageDir] = process.argv.slice(2);
const out = resolve(outArg); mkdirSync(out, { recursive: true });
const memory = () => Number(execFileSync('powershell.exe', ['-NoProfile', '-Command', '(Get-CimInstance Win32_OperatingSystem).FreeVirtualMemory'], { encoding: 'utf8', windowsHide: true }).trim()) / 1024 ** 2;
assert.ok(memory() > 10, 'more than 10 GB free commit required');
const home = join(out, 'home'), data = join(out, 'rust');
mkdirSync(home, { recursive: true }); mkdirSync(data, { recursive: true });
// The Assistant's chat runs in its own folder under the data dir; the scratch home has none yet.
mkdirSync(join(data, 'assistant', 'ppm'), { recursive: true });
const cli = join(out, 'scratch-model.cmd');
writeFileSync(cli, `@echo off\r\n"${process.execPath}" "${resolve(import.meta.dirname, 'fixtures/admin-unlock-assistant-cli.mjs')}" %*\r\n`);
// The model boundary writes each tool answer here: the chat socket does not carry a fixture's text.
const answers = join(out, 'tool-answers.jsonl');
const prefix = `\\\\.\\pipe\\ppm382-p3-assistant-${process.pid}`;
const fake = startFakeConsoleHost({ prefix, origin: 'https://e2e-pc.tail0.ts.net:8444', ceiling: 'tailscale-device', preference: 'passkey' });
await fake.listen();
const port = 8451, base = `http://127.0.0.1:${port}`;
const env = { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH, TEMP: out, TMP: out,
  HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home, PPM_HOME: join(out, 'ts'), PPM_RS_HOME: data,
  PPM_CONSOLE_HOST_TEST_PIPES: prefix, PPM_RS_CLAUDE_SDK_HOST: '0', PPM_RS_CLAUDE_CLI: cli, ADMIN_UNLOCK_ANSWERS: answers,
  HTTP_PROXY: 'http://127.0.0.1:9', HTTPS_PROXY: 'http://127.0.0.1:9', NO_PROXY: 'localhost,127.0.0.1' };
const server = spawn(join(packageDir, 'ppm.exe'), ['__serve__', String(port), '127.0.0.1'], { cwd: out, env, windowsHide: true,
  stdio: ['ignore', openSync(join(out, 'server.stdout.log'), 'w'), openSync(join(out, 'server.stderr.log'), 'w')] });
console.log('scratch server PID', server.pid);
const allFrames = [];
const sockets = [];
const results = [];
const check = (ok, label) => { assert.ok(ok, label); results.push(label); console.log('PASS ' + label); };
try {
  await until(() => fetch(base + '/api/health').then((r) => r.ok, () => false), 'scratch server');
  const db = new DatabaseSync(join(data, 'ppm-rs.db'));
  db.exec('PRAGMA busy_timeout=5000; UPDATE extension_catalog SET enabled=0');
  const token = db.prepare('SELECT token FROM auth').get().token;
  db.prepare('INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)').run('assistant', JSON.stringify({ permission_mode: 'full', settings_tools: true }));
  const answerLines = () => (existsSync(answers) ? readFileSync(answers, 'utf8').split(/\r?\n/).filter(Boolean) : []);
  const lineCount = () => answerLines().length;
  // The tool's own answer (the text inside the MCP reply): a JSON object, or plain text for a refusal.
  const textSince = (n) => answerLines().slice(n.l).map((l) => JSON.parse(l).result?.content?.[0]?.text ?? '').join(' ');
  const jsonSince = (n) => JSON.parse(textSince(n));
  // One Assistant session per request: the deterministic model boundary answers one message per session.
  const ask = async (content) => {
    const id = crypto.randomUUID();
    db.prepare('INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?,?,?,?)').run(id, 'claude', 'Admin unlock scratch', new Date().toISOString());
    const frames = [];
    const sock = new WebSocket(base.replace('http:', 'ws:') + `/ws/project/__assistant__/chat/${id}?providerId=claude&token=${encodeURIComponent(token)}`);
    sock.onmessage = (e) => { const f = JSON.parse(String(e.data)); frames.push(f); allFrames.push(f); };
    sockets.push(sock);
    await until(() => sock.readyState === WebSocket.OPEN, 'Assistant socket');
    const n = { frames, ws: sock, l: lineCount() };
    sock.send(JSON.stringify({ type: 'message', content }));
    return n;
  };
  const card = (n) => n.frames.find((f) => f.type === 'approval_request' && f.tool === 'remote_desktop_admin_unlock_set');
  const control = () => fake.log.control.filter((c) => c.startsWith('admin-unlock'));

  // 1. Read: direct, no card.
  let n = await ask('ADMINUNLOCK_GET');
  await until(() => textSince(n).includes('effective'), 'the read answer');
  assert.equal(card(n), undefined);
  check(jsonSince(n).adminUnlock.effective === 'passkey' && jsonSince(n).adminUnlock.ceiling === 'tailscale-device' && jsonSince(n).canTurnOn === true, 'remote_desktop_admin_unlock_get answers at once with the ceiling, the preference and what is in force');

  // 2. Set above nothing, Full mode: a card is still shown; nothing changes before approval; a denial changes nothing.
  n = await ask('ADMINUNLOCK_SET tailscale-device');
  const c1 = await until(() => card(n), 'the admin-unlock card', 60000);
  check(!c1.remember, 'the card offers no remembered approval');
  check(/without a passkey/.test(c1.summary.warning) && JSON.stringify(c1.summary.facts).includes('Tailscale devices'), 'the card says what changes and the risk');
  writeFileSync(join(out, 'admin-unlock-card.json'), JSON.stringify(c1, null, 2));
  check(fake.state.preference === 'passkey' && control().length === 0, 'Full mode has not changed anything before approval');
  n.ws.send(JSON.stringify({ type: 'approval_response', requestId: c1.requestId, approved: false }));
  await until(() => textSince(n).length > 0, 'the denial answer');
  await sleep(300);
  check(fake.state.preference === 'passkey' && control().length === 0, 'a denied card changes nothing');

  // 3. Approved: the service stores it; the answer carries the previous mode for the card's Undo.
  n = await ask('ADMINUNLOCK_SET tailscale-device');
  const c2 = await until(() => card(n), 'the second card', 60000);
  n.ws.send(JSON.stringify({ type: 'approval_response', requestId: c2.requestId, approved: true }));
  await until(() => fake.state.preference === 'tailscale-device', 'the service stored the preference');
  await until(() => textSince(n).includes('outcome'), 'the change answer');
  check(jsonSince(n).previous === 'passkey' && jsonSince(n).undo.mode === 'passkey' && jsonSince(n).adminUnlock.effective === 'tailscale-device', 'the change answers with previous and an undo that sets the previous mode back');
  check(JSON.stringify(control()) === JSON.stringify(['admin-unlock:tailscale-device']), 'one admin-unlock request reached the service');

  // 4. Lowering protection is a card too, and an unchanged mode is not.
  n = await ask('ADMINUNLOCK_SET tailscale-device');
  await until(() => textSince(n).includes('unchanged'), 'the unchanged answer');
  assert.equal(card(n), undefined);
  check(true, 'asking for the mode already in force shows no card and changes nothing');
  n = await ask('ADMINUNLOCK_SET passkey');
  const c3 = await until(() => card(n), 'the lowering card', 60000);
  check(/ask for a passkey/.test(c3.summary.warning), 'going back to a passkey also waits for a card');
  n.ws.send(JSON.stringify({ type: 'approval_response', requestId: c3.requestId, approved: true }));
  await until(() => fake.state.preference === 'passkey', 'back to passkey');

  // 5. Above the ceiling: no card, the answer is the command, nothing reaches the service.
  fake.state.ceiling = 'passkey';
  const before = control().length;
  n = await ask('ADMINUNLOCK_SET tailscale-device');
  await until(() => textSince(n).includes('update.ps1'), 'the refusal');
  assert.equal(card(n), undefined);
  check(textSince(n).includes('update.ps1 -AdminUnlock tailscale-device') && control().length === before && fake.state.preference === 'passkey', 'above the ceiling the Assistant is told what an administrator must run, with no card and no request');
  n = await ask('ADMINUNLOCK_GET');
  await until(() => textSince(n).includes('howToAllow'), 'the read below the ceiling');
  check(jsonSince(n).canTurnOn === false && jsonSince(n).howToAllow.includes('update.ps1'), 'a read below the ceiling says it cannot be turned on');
  // 6. An older service has no setting: a change is an error, never "changed"; the read says what to do.
  fake.state.old = true;
  n = await ask('ADMINUNLOCK_SET passkey');
  await until(() => textSince(n).includes('older than this setting'), 'the older-service refusal');
  assert.equal(card(n), undefined);
  const lastReply = JSON.parse(answerLines().at(-1));
  check(lastReply.result.isError === true && !textSince(n).includes('changed'), 'on an older service a change is an error with no card, never "changed"');
  n = await ask('ADMINUNLOCK_GET');
  await until(() => textSince(n).includes('needsUpdate'), 'the read on an older service');
  check(jsonSince(n).needsUpdate === true && jsonSince(n).adminUnlock === null, 'the read on an older service says it needs an update');
  writeFileSync(join(out, 'results.json'), JSON.stringify(results, null, 2));
  console.log(`${results.length} checks passed`);
} finally {
  writeFileSync(join(out, 'frames.json'), JSON.stringify(allFrames, null, 1));
  for (const sock of sockets) try { sock.close(); } catch { /* done */ }
  if (server.exitCode === null) server.kill();
  await fake.close();
}
function sleep(ms) { return new Promise((r) => setTimeout(r, ms)); }
