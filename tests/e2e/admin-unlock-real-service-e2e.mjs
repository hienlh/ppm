// Windows only. A real Rust PPM (a console-host-test-pipes build; own HOME, USERPROFILE, PPM_RS_HOME) talking to the REAL
// Console Host core in developer mode (phase 2: loopback, synthetic screen, no input injected, no live capture) over its
// control pipe, and real Chrome on the service's own page (built from this branch). No stand-in service.
//   PLAYWRIGHT_MODULE=<index.mjs> PPM_CONSOLE_HOST_EXE=<ppm-console-host.exe> \
//     node tests/e2e/admin-unlock-real-service-e2e.mjs <out> <package> <ui> [shots]
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdirSync, openSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { DatabaseSync } from 'node:sqlite';
import { createServer } from 'node:net';
import { until } from './fixtures/rd-touch-scratch.mjs';
import { startControlProxy, startRealConsoleHost } from './fixtures/real-console-host.mjs';

assert.equal(process.platform, 'win32');
const [outArg, packageDir, uiDirArg, shotsArg] = process.argv.slice(2);
const exe = process.env.PPM_CONSOLE_HOST_EXE ?? assert.fail('PPM_CONSOLE_HOST_EXE required');
const out = resolve(outArg); mkdirSync(out, { recursive: true });
const ui = resolve(uiDirArg);
const shots = resolve(shotsArg ?? 'plans/reports/ppm382-p3-shots');
mkdirSync(shots, { recursive: true });
const freePort = () => new Promise((r) => { const s = createServer(); s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)); }); });
const results = [];
const record = (name) => { results.push({ name, pass: true }); console.log('PASS', name); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function run(label, viewport, touch, number) {
  const work = join(out, label);
  const home = join(work, 'home'), data = join(work, 'rust');
  mkdirSync(home, { recursive: true }); mkdirSync(data, { recursive: true });
  const prefix = `\\\\.\\pipe\\ppm382p3real-${process.pid}-${label}`;
  const port = await freePort(), svcPort = await freePort();
  const host = await startRealConsoleHost({ exe, stateRoot: join(work, 'state'), port: svcPort, ui, pipePrefix: prefix });
  const proxy = await startControlProxy({ listenPath: `${prefix}-control`, host });
  const env = { SystemRoot: process.env.SystemRoot, WINDIR: process.env.WINDIR, PATH: process.env.PATH, TEMP: work, TMP: work, HOME: home,
    USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home, PPM_HOME: join(work, 'ts'), PPM_RS_HOME: data, PPM_CONSOLE_HOST_TEST_PIPES: prefix,
    REMOTE_DESKTOP_ENABLED: '1' };
  const server = spawn(join(packageDir, 'ppm.exe'), ['__serve__', String(port), '127.0.0.1'], { cwd: work, env, windowsHide: true,
    stdio: ['ignore', openSync(join(work, 'server.stdout.log'), 'w'), openSync(join(work, 'server.stderr.log'), 'w')] });
  const base = `http://127.0.0.1:${port}`;
  let browser;
  try {
    await until(() => fetch(base + '/api/health').then((r) => r.ok, () => false), 'scratch PPM');
    const db = new DatabaseSync(join(data, 'ppm-rs.db'), { readOnly: true });
    const token = db.prepare('SELECT token FROM auth').get().token; db.close();
    const call = async (path, init = {}) => {
      const { noOrigin, ...rest } = init;
      const r = await fetch(base + path, { ...rest, headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json', ...(noOrigin ? {} : { Origin: base }) } });
      return { status: r.status, body: await r.json().catch(() => null) };
    };
    const put = (body, opts = {}) => call('/api/console-host/admin-unlock', { method: 'PUT', body: JSON.stringify(body), ...opts });

    // PPM's own reading of the real service's answers
    const st = (await call('/api/console-host/status')).body.data;
    assert.equal(st.service, 'on', JSON.stringify(st));
    assert.deepEqual(st.adminUnlock, { ceiling: 'tailscale-device', preference: 'passkey', effective: 'passkey' });
    assert.equal(st.relayRights, 'user');
    record(`${label}: PPM reads adminUnlock from the real core's own state (the control proxy only adds hello and status)`);

    const { chromium } = await import(pathToFileURL(process.env.PLAYWRIGHT_MODULE).href);
    browser = await chromium.launch({ executablePath: process.env.CHROME || 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true });
    const ctx = await browser.newContext({ viewport, hasTouch: touch, isMobile: touch, deviceScaleFactor: 1 });
    await ctx.addInitScript(({ t }) => {
      try { localStorage.setItem('ppm-auth-token', t); localStorage.setItem('ppm-settings', JSON.stringify({ remoteDesktopWarningDismissed: true })); } catch { /* no storage */ }
    }, { t: token });
    const settings = await ctx.newPage();
    await settings.goto(`${base}/?openSettings=remote-desktop`);
    const row = settings.getByTestId('admin-unlock-row');
    await row.waitFor({ timeout: 25000 });
    assert.equal(await row.getAttribute('data-effective'), 'passkey');
    await settings.getByTestId('admin-unlock-tailscale-device').click();
    await settings.getByTestId('admin-unlock-confirm-yes').click();
    await until(async () => (await row.getAttribute('data-effective')) === 'tailscale-device', 'the real service reports it in force');
    await settings.screenshot({ path: join(shots, `real-${label}-01-settings.png`) });
    record(`${label}: the Settings row switches the REAL service to Tailscale devices (PPM -> control pipe -> service)`);

    // The service's own page, top level: one tap, no scan
    const page = await ctx.newPage();
    await page.goto(host.origin + '/');
    await page.getByTestId('console-host-device-signin').waitFor({ timeout: 25000 });
    await page.screenshot({ path: join(shots, `real-${label}-02-gate.png`) });
    await page.getByTestId('console-host-signin-device').click();
    await page.getByTestId('console-host-signed-in-device').waitFor({ timeout: 20000 });
    assert.match(await page.getByTestId('console-host-signed-in-device').innerText(), /^Signed in as this Tailscale device/);
    assert.equal(await page.getByTestId('console-host-add-device').count(), 0, 'no Add a device for a passkey-less session');
    assert.equal(await page.getByTestId('console-host-scan').count() + await page.getByTestId('console-host-scan-enrolled').count(), 0);
    await page.screenshot({ path: join(shots, `real-${label}-03-session.png`) });
    record(`${label}: on the real service one tap signs in with no scan, names the device, and offers no Add a device`);

    // Back to passkey through PPM: the real service ends the session
    await settings.bringToFront();
    await settings.getByTestId('admin-unlock-passkey').click();
    await until(async () => (await row.getAttribute('data-effective')) === 'passkey', 'back to passkey');
    await page.getByTestId('console-host-gate').waitFor({ timeout: 20000 });
    assert.equal(await page.getByTestId('console-host-gate').getAttribute('data-gate-state'), 'closed');
    await page.screenshot({ path: join(shots, `real-${label}-04-ended.png`) });
    await page.getByTestId('console-host-reconnect').click();
    await page.locator('[data-testid="console-host-gate"][data-gate-state="needs-enroll"],[data-testid="console-host-gate"][data-gate-state="ready-to-scan"]').first().waitFor({ timeout: 20000 });
    assert.equal(await page.getByTestId('console-host-device-signin').count(), 0, 'no device sign-in once the preference is passkey');
    assert.equal(await page.getByTestId('console-host-viewer').count(), 0, 'no session came back');
    record(`${label}: back to passkey through PPM ends the real session, and Try again offers the scan, not the device sign-in`);

    // The refusals, against the real service
    assert.equal((await put({ mode: 'tailscale-device' }, { noOrigin: true })).status, 403);
    const stale = await put({ mode: 'passkey', expect: 'tailscale-device' });
    assert.equal(stale.status, 409);
    const raise = await put({ mode: 'tailscale-device', expect: 'passkey' });
    assert.equal(raise.status, 200);
    assert.equal(raise.body.data.previous, 'passkey');
    assert.equal(raise.body.data.adminUnlock.effective, 'tailscale-device');
    assert.equal((await put({ mode: 'passkey' })).body.data.previous, 'tailscale-device');
    record(`${label}: against the real service PPM refuses an Origin-less change and a stale Undo, and reports previous`);
  } finally {
    await browser?.close();
    if (server.exitCode === null) server.kill();
    host.stop();
    await proxy.close();
    await sleep(1500);
  }
}

await run('desktop', { width: 1280, height: 900 }, false, 1);
await run('phone', { width: 390, height: 844 }, true, 2);
writeFileSync(join(out, 'results.json'), JSON.stringify(results, null, 2));
console.log(`${results.length} checks passed`);
