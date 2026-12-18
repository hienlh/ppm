// Windows only. Real Rust HTTP/web served from a scratch PPM (own HOME, USERPROFILE and PPM_RS_HOME),
// real Chrome. ALL WebSockets end in Playwright: no capture, no OS input, no live Console Host.
// The service's own page is a stand-in document served at its Tailscale-style address by Playwright.
//   PLAYWRIGHT_MODULE=<index.mjs> node tests/e2e/remote-desktop-two-doors-e2e.mjs <out> <package> [shots]
// <package> holds ppm.exe and web\ (the web under test). <shots> defaults to plans/reports/ppm382-shots.
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { boot, until } from './fixtures/rd-touch-scratch.mjs';

const [outArg, packageDir, shotsArg] = process.argv.slice(2);
const shots = resolve(shotsArg ?? 'plans/reports/ppm382-shots');
mkdirSync(shots, { recursive: true });
const SERVICE = 'https://e2e-pc.tail0.ts.net:8444';
const results = [];
const record = (name) => { results.push({ name, pass: true }); console.log('PASS', name); };
let svc = 'on';
let capsMode = 'ready';
const status = () => ({
  supported: true, service: svc, relayEnabled: true, directOrigin: SERVICE, directListening: true,
  paths: { counts: {}, fallbacks: 0 },
});
const onContext = async (ctx, { caps }) => {
  // The service's own page, as far as PPM's box cares: it loads and says `ready`.
  await ctx.route(`${SERVICE}/**`, (r) => r.fulfill({
    contentType: 'text/html',
    body: '<body style="margin:0;background:#0b1620;color:#cfe8ff;font:16px sans-serif;display:grid;place-items:center;height:100vh" data-testid="stub-service-page">'
      + 'Console Host page (stand-in)<script>parent.postMessage({type:"ppm-console-host",event:"ready"},"*")</script></body>',
  }));
  // The host as the ordinary door needs it: a picture is possible, or (one scenario) it is not.
  // `session-off` is this machine's real state on 18/12: ffmpeg fine, the Windows session disconnected, a
  // button that fixes it. `no-fix` is a failing video row with nothing to press.
  const row = (actions) => ({
    id: 'win-session', ok: false, gates: 'video', title: 'Windows session on screen',
    detail: 'Your Windows session is disconnected, so there is no picture to send here.', actions,
  });
  const requirementsFor = () => (capsMode === 'session-off' ? [row([{ kind: 'host', label: 'Bring session back', action: 'reattach' }])]
    : capsMode === 'no-fix' ? [row([])] : []);
  await ctx.route('**/api/remote-desktop/capabilities', (r) => r.fulfill({
    json: { ok: true, data: { ...caps, requirements: requirementsFor(), videoReady: capsMode === 'ready', inputReady: true } },
  }));
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const lastPath = (env) => env.pathUsed.at(-1);
const shot = (env, name) => env.page.screenshot({ path: join(shots, name) });
async function box(loc) { const b = await loc.boundingBox(); assert.ok(b, 'visible box'); return b; }

async function ordinaryStreaming(env, viewer) {
  await env.page.locator(`[data-testid="${viewer}"][data-conn-state="streaming"]`).waitFor({ timeout: 20000 });
  // A deterministic picture, as the other Remote Desktop e2e do: capture is outside this test.
  await env.page.getByTestId('remote-desktop-canvas').evaluate((canvas) => {
    canvas.width = 1920; canvas.height = 1080;
    const c = canvas.getContext('2d'); c.fillStyle = '#102b3b'; c.fillRect(0, 0, 1920, 1080);
    c.fillStyle = '#e1f6ff'; c.font = '56px sans-serif'; c.fillText('Scratch desktop (ordinary door)', 80, 120);
  });
}

async function run(label, opts, body) {
  const env = await boot(join(resolve(outArg), label), packageDir, opts.port, {
    waitForViewer: false, status, onContext, ...opts.boot,
  });
  env.page.on('console', (m) => { if (m.type() === 'error' || m.type() === 'warning') console.log(`[${label} console.${m.type()}]`, m.text().slice(0, 300)); });
  env.page.on('requestfailed', (r) => console.log(`[${label} requestfailed]`, r.url().slice(0, 120), r.failure()?.errorText));
  try { await body(env); } finally { await env.stop(); }
}

const SETTINGS = { remoteDesktopWarningDismissed: true, remoteDesktopClipboardSync: false };

// ------------------------------------------------------------------ desktop 1280x900
await run('desktop', {
  port: 8431,
  boot: { viewport: { width: 1280, height: 900 }, touchDevice: false, settings: { ...SETTINGS, remoteDesktopViewerScreen: 'desktop' } },
}, async (env) => {
  const { page } = env;
  const t0 = Date.now();
  await ordinaryStreaming(env, 'remote-desktop-window');
  const ms = Date.now() - t0;
  assert.ok(ms < 3000, `opened in ${ms} ms`);
  assert.equal(await page.locator('iframe').count(), 0, 'no frame: the service is not probed');
  assert.equal(await page.getByTestId('console-host-shell').count(), 0);
  await until(() => lastPath(env), 'path-used report');
  assert.deepEqual(lastPath(env), { path: 'legacy', reason: 'ordinary', fallback: false });
  await shot(env, '01-desktop-ordinary-opens-at-once.png');
  record(`desktop: with the service on, PPM's own viewer streams ${ms} ms after load; no passkey, no frame, counted as ordinary`);

  // Secure screen: the card carries the way to admin screens, the toolbar has it too.
  await env.sockets.at(-1).send({ type: 'secureScreen', active: true });
  const unlock = page.getByTestId('remote-desktop-unlock-admin');
  await unlock.waitFor({ timeout: 5000 });
  await page.getByTestId('remote-desktop-unlock-admin-toolbar').waitFor();
  const ub = await box(unlock);
  assert.ok(Math.abs(ub.height - 28) <= 1, `unlock button ${ub.height}px tall`);
  await shot(env, '02-desktop-secure-screen-unlock.png');
  record('desktop: secure-screen card and toolbar both offer Unlock admin screens (28px button)');

  const oldSocket = env.sockets.at(-1);
  await unlock.click();
  await page.getByTestId('console-host-frame').waitFor({ timeout: 10000 });
  await page.getByTestId('console-host-back-to-ordinary').waitFor();
  assert.equal(await page.getByTestId('remote-desktop-canvas').count(), 0, 'the ordinary viewer is gone');
  assert.ok(oldSocket.closed, "the ordinary viewer's socket was closed before the admin door");
  const back = page.getByTestId('console-host-back-to-ordinary');
  assert.ok(Math.abs((await box(back)).height - 28) <= 1);
  // The report goes out once the service page has said `ready`, a moment after the frame is there.
  await until(() => lastPath(env)?.path === 'direct', 'admin path-used report').catch(async (e) => {
    console.log('pathUsed', JSON.stringify(env.pathUsed), 'container', await page.getByTestId('console-host-container').getAttribute('data-path').catch(() => null));
    throw e;
  });
  assert.deepEqual(lastPath(env), { path: 'direct', reason: 'tailscale', fallback: false });
  await shot(env, '03-desktop-admin-door.png');
  record('desktop: Unlock closes the ordinary session first, then shows the service page with Back to normal view');

  const before = env.sockets.length;
  await back.click();
  await ordinaryStreaming(env, 'remote-desktop-window');
  assert.ok(env.sockets.length > before, 'a new ordinary session');
  assert.equal(await page.locator('iframe').count(), 0);
  await shot(env, '04-desktop-back-to-normal-view.png');
  record('desktop: Back to normal view returns to the ordinary viewer');

  await page.getByTestId('remote-desktop-unlock-admin-toolbar').click();
  await page.getByTestId('console-host-frame').waitFor({ timeout: 10000 });
  await page.getByTestId('console-host-back-to-ordinary').click();
  await ordinaryStreaming(env, 'remote-desktop-window');
  record('desktop: the toolbar item reaches the admin door and back');

  // No service: no admin door offered, today's text on the card, counted as before.
  svc = 'absent';
  await page.reload();
  await ordinaryStreaming(env, 'remote-desktop-window');
  assert.equal(await page.getByTestId('remote-desktop-unlock-admin-toolbar').count(), 0);
  await env.sockets.at(-1).send({ type: 'secureScreen', active: true });
  await page.getByTestId('remote-desktop-secure-screen').waitFor();
  assert.equal(await page.getByTestId('remote-desktop-unlock-admin').count(), 0);
  assert.match(await page.getByTestId('remote-desktop-secure-screen').innerText(), /set up the sign-in screen service/);
  assert.deepEqual(lastPath(env), { path: 'legacy', reason: 'not-installed', fallback: true });
  await shot(env, '05-desktop-no-service-unchanged.png');
  record('desktop: without the service nothing offers Unlock and the card keeps its old text');

  // The live bug: the Windows session is disconnected (videoReady false), the service is on. The checklist,
  // with its fix, is the answer: the opening must NOT leave for the service's passkey page.
  svc = 'on'; capsMode = 'session-off';
  await page.reload();
  await page.getByTestId('remote-desktop-readiness-gate').waitFor({ timeout: 15000 });
  await page.getByRole('button', { name: /Bring session back/ }).waitFor();
  await sleep(4000);
  assert.equal(await page.locator('iframe').count(), 0, 'no frame: the opening stayed on the ordinary door');
  assert.equal(await page.getByTestId('console-host-shell').count(), 0);
  assert.deepEqual(env.pathUsed.at(-1), { path: 'legacy', reason: 'ordinary', fallback: false });
  assert.ok(!env.pathUsed.some((p) => p.reason === 'ordinary-unavailable'), 'not counted as unavailable');
  await shot(env, '07-desktop-session-disconnected-checklist.png');
  record('desktop: a disconnected Windows session with the service on shows the checklist and its Bring session back button, not the passkey page');

  // A failing video row with nothing to press: the checklist cannot help, so the service's paths take the opening.
  capsMode = 'no-fix';
  await page.reload();
  await page.getByTestId('console-host-frame').waitFor({ timeout: 15000 });
  assert.equal(await page.getByTestId('console-host-back-to-ordinary').count(), 0, 'no door to go back to');
  await until(() => env.pathUsed.some((p) => p.reason === 'ordinary-unavailable'), 'fallback path-used report');
  assert.ok(env.pathUsed.some((p) => p.reason === 'ordinary-unavailable' && p.path === 'direct' && p.fallback === false), 'counted as ordinary-unavailable');
  await shot(env, '06-desktop-fallback-no-picture.png');
  record('desktop: a failing video row with no action falls back to the service page, counted as ordinary-unavailable');
  capsMode = 'ready';
});

// ------------------------------------------------------------------ phone 390x844
await run('phone', {
  port: 8432,
  boot: { viewport: { width: 390, height: 844 }, touchDevice: true, settings: { ...SETTINGS, remoteDesktopViewerScreen: 'touch', remoteDesktopTouchInputMode: 'mouse' } },
}, async (env) => {
  const { page } = env;
  svc = 'on'; capsMode = 'ready';
  await ordinaryStreaming(env, 'remote-desktop-mobile-view');
  assert.equal(await page.locator('iframe').count(), 0);
  assert.deepEqual(lastPath(env), { path: 'legacy', reason: 'ordinary', fallback: false });
  await shot(env, '10-phone-ordinary-opens-at-once.png');
  record('phone 390: PPM\'s own touch viewer opens with no frame, counted as ordinary');

  // Ctrl+Alt+Del: Windows ignores it from here, so the key offers the way to a real one.
  await page.getByRole('button', { name: 'Keyboard', exact: true }).click();
  await page.getByTestId('remote-desktop-mobile-key-bar').waitFor();
  await page.getByRole('button', { name: 'Ctrl+Alt+Del', exact: true }).click();
  const prompt = page.getByTestId('remote-desktop-cad-prompt');
  await prompt.waitFor({ timeout: 5000 });
  const pb = await box(page.getByTestId('remote-desktop-cad-unlock'));
  assert.ok(pb.y > 844 * 2 / 3 - 60, `unlock sits in the lower part of the screen (y=${pb.y})`);
  assert.ok(Math.abs(pb.height - 26) <= 1, `phone button ${pb.height}px tall`);
  assert.equal(env.wire.filter((m) => m.type === 'key' && m.code === 'Delete').length, 0, 'no useless chord sent');
  await shot(env, '11-phone-ctrl-alt-del-prompt.png');
  record('phone 390: Ctrl+Alt+Del offers Unlock admin screens in the thumb zone (26px button), sends no dead chord');

  await page.getByTestId('remote-desktop-cad-unlock').click();
  await page.getByTestId('console-host-frame').waitFor({ timeout: 10000 });
  const backBtn = page.getByTestId('console-host-back-to-ordinary');
  await backBtn.waitFor();
  assert.ok(Math.abs((await box(backBtn)).height - 26) <= 1);
  await shot(env, '12-phone-admin-door.png');
  await backBtn.click();
  await ordinaryStreaming(env, 'remote-desktop-mobile-view');
  record('phone 390: Unlock reaches the admin door; Back to normal view returns');

  await env.sockets.at(-1).send({ type: 'secureScreen', active: true });
  const cardBtn = page.getByTestId('remote-desktop-unlock-admin');
  await cardBtn.waitFor({ timeout: 5000 });
  const cb = await box(cardBtn);
  assert.ok(cb.y > 844 / 2, `secure-screen unlock is in the lower half (y=${cb.y})`);
  await shot(env, '13-phone-secure-screen-unlock.png');
  await cardBtn.click();
  await page.getByTestId('console-host-frame').waitFor({ timeout: 10000 });
  record('phone 390: the secure-screen card offers Unlock low on the screen and it works');
});

writeFileSync(join(resolve(outArg), 'results.json'), JSON.stringify(results, null, 2));
console.log(`${results.length} checks passed`);
