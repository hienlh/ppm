// Windows only. A real Rust PPM (a build with the console-host-test-pipes feature, own HOME, USERPROFILE and
// PPM_RS_HOME) talking over a real named pipe to a stand-in Console Host (fixtures/fake-console-host.mjs) that
// speaks PPM's protocol, and real Chrome. No service, no screen capture, no OS input.
//   PLAYWRIGHT_MODULE=<index.mjs> node tests/e2e/admin-unlock-e2e.mjs <out> <package> <ui> [shots]
// <package> holds ppm.exe (test-pipes build) and web\ (the web under test); <ui> is the service's viewer page
// (vite.console-host.config.ts output). <shots> defaults to plans/reports/ppm382-p3-shots.
import assert from 'node:assert/strict';
import { mkdirSync, readFileSync, writeFileSync, existsSync } from 'node:fs';
import { extname, join, resolve } from 'node:path';
import { boot, until } from './fixtures/rd-touch-scratch.mjs';
import { startFakeConsoleHost } from './fixtures/fake-console-host.mjs';

const [outArg, packageDir, uiDirArg, shotsArg] = process.argv.slice(2);
const uiDir = resolve(uiDirArg);
const shots = resolve(shotsArg ?? 'plans/reports/ppm382-p3-shots');
mkdirSync(shots, { recursive: true });
const ORIGIN = 'https://e2e-pc.tail0.ts.net:8444';
// PPM as the owner reaches it from outside: an https hostname that is not the service's MagicDNS name (the admin-set
// PPM origin, https://pc.hienle.tech on HIEN-PC).
const PPM_ALIAS = 'https://pc-e2e.example.test';
const COMMAND = 'update.ps1 -AdminUnlock tailscale-device';
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2', '.json': 'application/json' };
const results = [];
const record = (name) => { results.push({ name, pass: true }); console.log('PASS', name); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const SETTINGS = { remoteDesktopWarningDismissed: true, remoteDesktopClipboardSync: false };
let capsMode = 'ready';

async function box(loc) { const b = await loc.boundingBox(); assert.ok(b, 'visible box'); return b; }

async function run(label, { port, fake: fakeOpts, viewport, touch, screen, noFrame }, body) {
  const prefix = `\\\\.\\pipe\\ppm382-p3-${process.pid}-${label}`;
  const fake = startFakeConsoleHost({ prefix, origin: ORIGIN, ...fakeOpts });
  await fake.listen();
  const env_base = { value: '' };
  const onContext = async (ctx, { caps, base }) => {
    env_base.value = base;
    await ctx.route(`${ORIGIN}/**`, (r) => {
      const path = new URL(r.request().url()).pathname;
      const file = join(uiDir, path === '/' || path === '/embed' ? 'index.html' : path.slice(1));
      if (!file.startsWith(uiDir) || !existsSync(file)) return r.fulfill({ status: 404, body: 'not found' });
      // `noFrame`: the installed service's page with no PPM origin set (frame-ancestors 'none'): the browser refuses the frame.
      return r.fulfill({ contentType: TYPES[extname(file)] ?? 'application/octet-stream', body: readFileSync(file), ...(noFrame ? { headers: { 'content-security-policy': "frame-ancestors 'none'" } } : {}) });
    });
    await ctx.route(`${PPM_ALIAS}/**`, async (r) => {
      const u = new URL(r.request().url());
      // The opening report goes where every other run's goes (the fixture's own route records it).
      if (u.pathname === '/api/console-host/path-used') return r.fallback();
      const res = await r.fetch({ url: `${env_base.value}${u.pathname}${u.search}`, headers: { ...r.request().headers(), host: 'pc-e2e.example.test' } });
      return r.fulfill({ response: res });
    });
    await ctx.routeWebSocket(/^wss:\/\/e2e-pc\.tail0\.ts\.net:8444\/ws/, (socket) => fake.socketHandler(socket));
    await ctx.route('**/api/remote-desktop/capabilities', (r) => r.fulfill({
      json: { ok: true, data: { ...caps, requirements: [], videoReady: capsMode === 'ready', inputReady: true } },
    }));
  };
  const env = await boot(join(resolve(outArg), label), packageDir, port, {
    waitForViewer: false, status: null, onContext, viewport, touchDevice: touch,
    settings: { ...SETTINGS, remoteDesktopViewerScreen: screen, ...(touch ? { remoteDesktopTouchInputMode: 'mouse' } : {}) },
    env: { PPM_CONSOLE_HOST_TEST_PIPES: prefix },
  });
  env.page.on('pageerror', (e) => console.log(`[${label} pageerror]`, String(e).slice(0, 300)));
  env.fake = fake;
  try { await body(env); } finally { await env.stop(); await fake.close(); }
}

const shot = (env, name) => env.page.screenshot({ path: join(shots, name) });
const api = (env) => async (path, init = {}) => {
  const { noOrigin, ...rest } = init;
  const r = await fetch(env.base + path, { ...rest, headers: { Authorization: `Bearer ${env.token}`, 'Content-Type': 'application/json', ...(noOrigin ? {} : { Origin: env.base }), ...(rest.headers ?? {}) } });
  return { status: r.status, body: await r.json().catch(() => null) };
};

async function openSettings(env) {
  await env.page.goto(`${env.base}/?openSettings=remote-desktop`);
  await env.page.getByTestId('admin-unlock-row').or(env.page.getByTestId('console-host-settings')).first().waitFor({ timeout: 20000 });
}

async function unlockFromSecureScreen(env, viewer, pageBase = PPM_ALIAS) {
  await env.page.goto(`${pageBase}/?remoteDesktopWindow=1`);
  await env.page.locator(`[data-testid="${viewer}"][data-conn-state="streaming"]`).waitFor({ timeout: 25000 });
  await env.page.getByTestId('remote-desktop-canvas').evaluate((c) => {
    c.width = 1920; c.height = 1080; const g = c.getContext('2d'); g.fillStyle = '#102b3b'; g.fillRect(0, 0, 1920, 1080);
  });
  await env.sockets.at(-1).send({ type: 'secureScreen', active: true });
  await env.page.getByTestId('remote-desktop-unlock-admin').click();
  await env.page.getByTestId('console-host-frame').waitFor({ timeout: 15000 });
}

async function scenarios(env, { viewer, width, height, tag }) {
  const { page, fake } = env;
  const call = api(env);
  const h = width < 500 ? 26 : 28;

  // ---- ceiling allows Tailscale devices, preference starts at passkey -------------------------------------------
  await openSettings(env);
  const row = page.getByTestId('admin-unlock-row');
  await row.waitFor({ timeout: 20000 });
  assert.equal(await row.getAttribute('data-ceiling'), 'tailscale-device');
  assert.equal(await row.getAttribute('data-effective'), 'passkey');
  assert.equal(await page.getByTestId('admin-unlock-needs-admin').count(), 0);
  const tsBtn = page.getByTestId('admin-unlock-tailscale-device');
  assert.equal(await tsBtn.isEnabled(), true);
  assert.ok(Math.abs((await box(tsBtn)).height - h) <= 1, `choice button ${h}px`);
  await shot(env, `${tag}-01-settings-row.png`);
  record(`${tag}: Settings shows "Admin screens" with the Tailscale choice open when the ceiling allows it`);

  await tsBtn.click();
  const confirm = page.getByTestId('admin-unlock-confirm');
  await confirm.waitFor();
  assert.match(await confirm.innerText(), /without a passkey/);
  assert.deepEqual(fake.log.control.filter((c) => c.startsWith('admin-unlock')), [], 'nothing sent before the confirmation');
  await shot(env, `${tag}-02-settings-confirm.png`);
  await page.getByTestId('admin-unlock-confirm-no').click();
  await confirm.waitFor({ state: 'detached' });
  await tsBtn.click();
  await page.getByTestId('admin-unlock-confirm-yes').click();
  await until(() => fake.state.preference === 'tailscale-device', 'the service stored the preference');
  await until(async () => (await row.getAttribute('data-effective')) === 'tailscale-device', 'row shows it in force');
  assert.deepEqual(fake.log.control.filter((c) => c.startsWith('admin-unlock')), ['admin-unlock:tailscale-device']);
  assert.match(await page.getByTestId('admin-unlock-summary').innerText(), /without a passkey/);
  await shot(env, `${tag}-03-settings-on.png`);
  record(`${tag}: choosing Tailscale devices asks first, then the service's own pipe stores it and the row shows it in force`);

  // ---- Unlock: no scan, Control on ---------------------------------------------------------------------------------
  await unlockFromSecureScreen(env, viewer);
  const frame = page.frameLocator('[data-testid="console-host-frame"]');
  await frame.getByTestId('console-host-signed-in-device').waitFor({ timeout: 20000 });
  assert.match(await frame.getByTestId('console-host-signed-in-device').innerText(), /Signed in as this Tailscale device \(e2e-phone\)/);
  await until(async () => (await frame.getByTestId('console-host-control-toggle').getAttribute('aria-pressed')) === 'true', 'control on');
  assert.equal(await frame.getByTestId('console-host-scan').count() + await frame.getByTestId('console-host-scan-enrolled').count(), 0, 'no scan button was ever shown');
  assert.equal(fake.log.signedInAs.length, 1);
  assert.equal(fake.log.passkeyAttempts, 0, 'no passkey was asked for');
  assert.ok(fake.log.viewer.some((v) => v.messages.includes('auth-tailscale') && v.messages.includes('control')), 'auth-tailscale, then Control on');
  await shot(env, `${tag}-04-unlock-no-scan.png`);
  record(`${tag}: Unlock from PPM on an https name of its own signs in as the Tailscale device with no scan, shows the device's name and lands with Control on`);

  // ---- a PPM page that is not https (a tailnet address over http) cannot say who it is: one tap, never automatic ------
  const signed = fake.log.signedInAs.length;
  await unlockFromSecureScreen(env, viewer, env.base);
  const f3 = page.frameLocator('[data-testid="console-host-frame"]');
  await f3.getByTestId('console-host-device-signin').waitFor({ timeout: 20000 });
  await sleep(1000);
  assert.equal(fake.log.signedInAs.length, signed, 'no automatic sign-in from a plain-http PPM page');
  assert.equal(await f3.getByTestId('console-host-signed-in-device').count(), 0);
  await shot(env, `${tag}-04b-other-name-one-tap.png`);
  await f3.getByTestId('console-host-signin-device').click();
  await until(() => fake.log.signedInAs.length === signed + 1, 'the tap signs in');
  record(`${tag}: a PPM page over plain http does not sign the frame in by itself; its one-tap button does`);

  // ---- preference back to passkey: the scan returns -----------------------------------------------------------------
  await openSettings(env);
  await page.getByTestId('admin-unlock-passkey').click();
  await until(() => fake.state.preference === 'passkey', 'preference back to passkey');
  await until(async () => (await row.getAttribute('data-effective')) === 'passkey', 'row shows passkey');
  await unlockFromSecureScreen(env, viewer);
  const f2 = page.frameLocator('[data-testid="console-host-frame"]');
  await f2.getByTestId('console-host-gate').waitFor({ timeout: 20000 });
  await f2.getByTestId('console-host-scan').or(f2.getByTestId('console-host-scan-enrolled')).first().waitFor();
  assert.equal(await f2.getByTestId('console-host-device-signin').count(), 0, 'the service did not offer the no-passkey sign-in');
  assert.equal(fake.log.signedInAs.length, signed + 1, 'no new device sign-in');
  await shot(env, `${tag}-05-passkey-scan-again.png`);
  record(`${tag}: with the preference on passkey the framed page asks for a scan again and offers no device sign-in`);

  // ---- through HTTP: the owner may, an AI chat may not, an unknown mode is refused ------------------------------------
  const mode = (m, headers) => call('/api/console-host/admin-unlock', { method: 'PUT', body: JSON.stringify({ mode: m }), headers });
  const sentBefore = fake.log.control.filter((c) => c.startsWith('admin-unlock')).length;
  assert.equal((await mode('tailscale-device', { 'x-ppm-ai-chat': '1' })).status, 403);
  // No Origin (the ppm CLI, a bare curl) is refused too, owner token or not.
  const bare = await call('/api/console-host/admin-unlock', { method: 'PUT', body: JSON.stringify({ mode: 'tailscale-device' }), noOrigin: true });
  assert.equal(bare.status, 403);
  assert.match(bare.body.error, /PPM's own page/);
  assert.equal(fake.log.control.filter((c) => c.startsWith('admin-unlock')).length, sentBefore, 'nothing reached the service from a refused request');
  // An Undo that expects what the setting no longer is changes nothing.
  const stale = await call('/api/console-host/admin-unlock', { method: 'PUT', body: JSON.stringify({ mode: 'passkey', expect: 'tailscale-device' }) });
  assert.equal(stale.status, 409);
  assert.match(stale.body.error, /changed since/);
  assert.equal((await mode('root')).status, 400);
  assert.equal((await fetch(`${env.base}/api/console-host/admin-unlock`, { method: 'PUT', body: '{"mode":"passkey"}' })).status, 401);
  assert.equal(fake.state.preference, 'passkey');
  const up = await mode('tailscale-device');
  assert.equal(up.status, 200);
  assert.equal(up.body.data.previous, 'passkey');
  assert.equal(up.body.data.adminUnlock.effective, 'tailscale-device');
  const down = await mode('passkey');
  assert.equal(down.body.data.previous, 'tailscale-device');
  record(`${tag}: PUT /api/console-host/admin-unlock needs the owner and PPM's own page (no Origin, an AI chat, an unknown mode and a stale Undo are refused) and reports the previous mode`);
}

// ---------------------------------------------------------------------------------------------- desktop 1280x900
await run('desktop', { port: 8441, fake: { ceiling: 'tailscale-device', preference: 'passkey' }, viewport: { width: 1280, height: 900 }, touch: false, screen: 'desktop' },
  (env) => scenarios(env, { viewer: 'remote-desktop-window', width: 1280, height: 900, tag: 'desktop' }));

// ---------------------------------------------------------------------------------------------- phone 390x844
await run('phone', { port: 8442, fake: { ceiling: 'tailscale-device', preference: 'passkey' }, viewport: { width: 390, height: 844 }, touch: true, screen: 'touch' },
  (env) => scenarios(env, { viewer: 'remote-desktop-mobile-view', width: 390, height: 844, tag: 'phone' }));

// ---------------------------------------------------------------------------------------------- ceiling below
for (const [label, viewport, touch, screen] of [['ceiling-desktop', { width: 1280, height: 900 }, false, 'desktop'], ['ceiling-phone', { width: 390, height: 844 }, true, 'touch']]) {
  await run(label, { port: label.endsWith('desktop') ? 8443 : 8444, fake: { ceiling: 'passkey', preference: 'passkey' }, viewport, touch, screen }, async (env) => {
    const { page, fake } = env;
    await openSettings(env);
    const ts = page.getByTestId('admin-unlock-tailscale-device');
    await ts.waitFor();
    assert.equal(await ts.isDisabled(), true);
    assert.ok((await page.getByTestId('admin-unlock-needs-admin').innerText()).includes(COMMAND));
    await ts.click({ force: true }).catch(() => {});
    assert.equal(await page.getByTestId('admin-unlock-confirm').count(), 0);
    await shot(env, `${label}-01-settings-needs-admin.png`);
    const r = await api(env)('/api/console-host/admin-unlock', { method: 'PUT', body: JSON.stringify({ mode: 'tailscale-device' }) });
    assert.equal(r.status, 409);
    assert.ok(r.body.error.includes(COMMAND));
    assert.deepEqual(fake.log.control.filter((c) => c.startsWith('admin-unlock')), [], 'nothing reached the service above the ceiling');
    record(`${label}: below the ceiling the choice is off with the elevated command, and the endpoint answers 409 without asking the service`);
  });
}

// ---------------------------------------------------------------------------------------------- older service
await run('old-service', { port: 8445, fake: { old: true }, viewport: { width: 1280, height: 900 }, touch: false, screen: 'desktop' }, async (env) => {
  const { page } = env;
  await openSettings(env);
  await page.getByTestId('console-host-service-state').waitFor();
  assert.equal(await page.getByTestId('admin-unlock-row').count(), 0, 'no setting row for a service that has no setting');
  const r = await api(env)('/api/console-host/admin-unlock', { method: 'PUT', body: JSON.stringify({ mode: 'passkey' }) });
  assert.equal(r.status, 409);
  assert.match(r.body.error, /older than this setting/);
  await unlockFromSecureScreen(env, 'remote-desktop-window');
  const frame = page.frameLocator('[data-testid="console-host-frame"]');
  await frame.getByTestId('console-host-gate').waitFor({ timeout: 20000 });
  assert.equal(await frame.getByTestId('console-host-device-signin').count(), 0);
  await shot(env, 'old-service-01-passkey-only.png');
  record('old service: no setting row, the endpoint says to update the service, and Unlock still asks for a passkey');
});

// ---------------------------------------------------------------------------------------------- off the tailnet
for (const [label, viewport, touch, screen, viewer] of [['offnet-desktop', { width: 1280, height: 900 }, false, 'desktop', 'remote-desktop-window'], ['offnet-phone', { width: 390, height: 844 }, true, 'touch', 'remote-desktop-mobile-view']]) {
  await run(label, { port: label.endsWith('desktop') ? 8446 : 8447, fake: { ceiling: 'tailscale-device', preference: 'tailscale-device', noDirect: true }, viewport, touch, screen }, async (env) => {
    const { page } = env;
    await page.goto(`${env.base}/?remoteDesktopWindow=1`);
    await page.locator(`[data-testid="${viewer}"][data-conn-state="streaming"]`).waitFor({ timeout: 25000 });
    await page.getByTestId('remote-desktop-canvas').evaluate((c) => { c.width = 1920; c.height = 1080; });
    await env.sockets.at(-1).send({ type: 'secureScreen', active: true });
    await page.getByTestId('remote-desktop-unlock-admin').click();
    const panel = page.getByTestId('console-host-blocked');
    await panel.waitFor({ timeout: 15000 });
    assert.match(await panel.innerText(), /only from a device on your Tailscale/);
    assert.equal(await page.getByTestId('console-host-viewer').count(), 0, 'the capped relay was not opened for admin screens');
    assert.equal(await page.locator('iframe').count(), 0);
    await until(() => env.pathUsed.some((p) => p.reason === 'tailscale-only' && p.path === 'blocked'), 'reported as tailscale-only');
    await shot(env, `${label}-01-tailscale-only.png`);
    record(`${label}: off the tailnet the admin door says it opens only from a device on the user's Tailscale and does not open the relay`);
  });
}

// ---------------------------------------------------------------------------------------------- the page cannot be framed
for (const [label, viewport, touch, screen, viewer] of [['noframe-desktop', { width: 1280, height: 900 }, false, 'desktop', 'remote-desktop-window'], ['noframe-phone', { width: 390, height: 844 }, true, 'touch', 'remote-desktop-mobile-view']]) {
  await run(label, { port: label.endsWith('desktop') ? 8448 : 8449, fake: { ceiling: 'tailscale-device', preference: 'tailscale-device' }, viewport, touch, screen, noFrame: true }, async (env) => {
    const { page, fake } = env;
    await unlockFromSecureScreen(env, viewer).catch(() => {});
    const panel = page.getByTestId('console-host-blocked');
    await panel.waitFor({ timeout: 20000 });
    assert.match(await panel.innerText(), /own window/);
    const open = page.getByTestId('console-host-tailscale-open');
    await open.waitFor();
    assert.ok((await open.getAttribute('href')).startsWith(ORIGIN), 'Open goes to the service page on its own');
    assert.equal(fake.log.signedInAs.length, 0, 'nothing signed in: the page never ran inside PPM');
    await shot(env, `${label}-01-cannot-be-framed.png`);
    record(`${label}: a service page that cannot be framed leaves PPM's box saying so, with Open for the page in its own window`);
  });
}

writeFileSync(join(resolve(outArg), 'results.json'), JSON.stringify(results, null, 2));
console.log(`${results.length} checks passed`);
