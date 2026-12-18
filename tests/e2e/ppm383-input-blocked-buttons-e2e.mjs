// Windows only. Real Rust HTTP/web served from a scratch PPM (own HOME, USERPROFILE and PPM_RS_HOME), real Chrome.
// ALL WebSockets end in Playwright: the "elevated window in front" state is a stubbed `inputBlocked` message, nothing
// minimises a window, captures a screen or sends OS input.
//   PLAYWRIGHT_MODULE=<index.mjs> node tests/e2e/ppm383-input-blocked-buttons-e2e.mjs <out> <package> [shots]
// <package> holds ppm.exe and web\ (the web under test). <shots> defaults to plans/reports/ppm383-shots.
import assert from 'node:assert/strict';
import { mkdirSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { boot, until } from './fixtures/rd-touch-scratch.mjs';

const [outArg, packageDir, shotsArg] = process.argv.slice(2);
const shots = resolve(shotsArg ?? 'plans/reports/ppm383-shots');
mkdirSync(shots, { recursive: true });
const SERVICE = 'https://e2e-pc.tail0.ts.net:8444';
const BLOCKED = { type: 'inputBlocked', blocked: { reason: 'elevated-window', app: 'wireguard.exe' } };
const CLEARED = { type: 'inputBlocked', blocked: null };
const SETTINGS = { remoteDesktopWarningDismissed: true, remoteDesktopClipboardSync: false };
let showDesktopAvailable = true;
let serviceState = 'on';
const record = (name) => console.log('PASS', name);
const status = () => ({
  supported: true, service: serviceState, relayEnabled: true, directOrigin: SERVICE, directListening: true,
  paths: { counts: {}, fallbacks: 0 },
});
const onContext = async (ctx, { caps }) => {
  await ctx.route(`${SERVICE}/**`, (r) => r.fulfill({
    contentType: 'text/html',
    body: '<body style="margin:0;background:#0b1620" data-testid="stub-service-page"><script>parent.postMessage({type:"ppm-console-host",event:"ready"},"*")</script></body>',
  }));
  await ctx.route('**/api/remote-desktop/capabilities', (r) => r.fulfill({
    json: { ok: true, data: { ...caps, requirements: [], videoReady: true, inputReady: true, showDesktop: { available: showDesktopAvailable } } },
  }));
};
/** The buttons, as a group, sit in the middle of the banner (within 2px), one button or two. */
async function assertCentred(page) {
  const bb = await box(page.getByTestId('remote-desktop-input-blocked'));
  const boxes = [];
  for (const id of ['remote-desktop-show-desktop', 'remote-desktop-input-blocked-unlock']) {
    const l = page.getByTestId(id);
    if (await l.count()) boxes.push(await box(l));
  }
  const left = Math.min(...boxes.map((b) => b.x)); const right = Math.max(...boxes.map((b) => b.x + b.width));
  const off = (left + right) / 2 - (bb.x + bb.width / 2);
  assert.ok(Math.abs(off) <= 2, `buttons centred in the banner: off by ${off}px`);
}
async function box(loc) { const b = await loc.boundingBox(); assert.ok(b, 'visible box'); return b; }

async function run(label, opts, body) {
  const env = await boot(join(resolve(outArg), label), packageDir, opts.port, { waitForViewer: false, status, onContext, ...opts.boot });
  env.page.on('pageerror', (e) => console.log(`[${label} pageerror]`, String(e).slice(0, 300)));
  try {
    await env.page.locator(`[data-testid="${opts.viewer}"][data-conn-state="streaming"]`).waitFor({ timeout: 25000 });
    await env.page.getByTestId('remote-desktop-canvas').evaluate((c) => {
      c.width = 1920; c.height = 1080; const g = c.getContext('2d'); g.fillStyle = '#102b3b'; g.fillRect(0, 0, 1920, 1080);
    });
    await body(env);
  } finally { await env.stop(); }
}
const shot = (env, name) => env.page.screenshot({ path: join(shots, name) });

async function scenarios(env, { width, tag }) {
  const { page } = env;
  const h = width < 500 ? 26 : 28;
  const banner = page.getByTestId('remote-desktop-input-blocked');
  const showBtn = page.getByTestId('remote-desktop-show-desktop');
  const unlockBtn = page.getByTestId('remote-desktop-input-blocked-unlock');
  const socket = () => env.sockets.at(-1);

  // ---- the banner with both buttons ------------------------------------------------------------------------------
  assert.equal(await banner.count(), 0, 'no banner while input gets through');
  await socket().send(BLOCKED);
  await banner.waitFor({ timeout: 10000 });
  assert.match(await banner.innerText(), /wireguard\.exe runs as administrator/);
  assert.equal(await showBtn.innerText(), 'Show desktop');
  assert.equal(await unlockBtn.innerText(), 'Unlock admin screens');
  const [bb, sb, ub] = [await box(banner), await box(showBtn), await box(unlockBtn)];
  for (const [name, b] of [['Show desktop', sb], ['Unlock admin screens', ub]]) {
    assert.ok(Math.abs(b.height - h) <= 1, `${name} is ${h}px tall, got ${b.height}`);
  }
  assert.ok(bb.x >= 0 && bb.x + bb.width <= width, `banner inside the ${width}px viewport: ${bb.x}..${bb.x + bb.width}`);
  assert.ok(sb.x + sb.width <= ub.x + 0.5 || ub.x + ub.width <= sb.x + 0.5 || sb.y + sb.height <= ub.y || ub.y + ub.height <= sb.y, 'buttons do not overlap');
  assert.ok(sb.y >= bb.y && ub.y + ub.height <= bb.y + bb.height + 0.5, 'buttons are inside the banner');
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true, 'no horizontal page scroll');
  await assertCentred(page);
  await shot(env, `${tag}-01-banner-both-buttons.png`);
  record(`${tag}: the ignoring-input banner carries Show desktop and Unlock admin screens at ${h}px, inside the viewport`);

  // ---- Show desktop: one message, then the host's answer clears the banner -----------------------------------------
  await showBtn.click();
  await until(() => env.wire.some((m) => m.type === 'showDesktop'), 'the viewer asked the host to show its desktop');
  assert.equal(env.wire.filter((m) => m.type === 'showDesktop').length, 1);
  assert.equal(await showBtn.isDisabled(), true, 'waits while the host works');
  assert.equal(await showBtn.innerText(), 'Showing…');
  await socket().send({ type: 'showDesktop', ok: true });
  await socket().send(CLEARED);
  await banner.waitFor({ state: 'detached', timeout: 10000 });
  record(`${tag}: Show desktop sends one showDesktop message and the banner clears when the host says input gets through`);

  // ---- a refusal is said under the buttons -------------------------------------------------------------------------
  await socket().send(BLOCKED);
  await banner.waitFor({ timeout: 10000 });
  assert.equal(await showBtn.isDisabled(), false, 'a new block shows a fresh button');
  await showBtn.click();
  await until(() => env.wire.filter((m) => m.type === 'showDesktop').length === 2, 'second ask');
  await socket().send({ type: 'showDesktop', ok: false, error: 'The taskbar is not running on this PC.' });
  const err = page.getByTestId('remote-desktop-show-desktop-error');
  await err.waitFor({ timeout: 10000 });
  assert.equal(await err.innerText(), 'The taskbar is not running on this PC.');
  assert.equal(await showBtn.isDisabled(), false, 'a refusal frees the button for another try');
  assert.equal(await showBtn.innerText(), 'Show desktop');
  await shot(env, `${tag}-02-banner-refusal.png`);
  record(`${tag}: a refusal from the host shows under the buttons`);

  // ---- Unlock admin screens opens the admin door ---------------------------------------------------------------------
  await unlockBtn.click();
  await page.getByTestId('console-host-frame').waitFor({ timeout: 15000 });
  record(`${tag}: Unlock admin screens opens the Console Host's admin door`);
}

await run('desktop', {
  port: 8441, viewer: 'remote-desktop-window',
  boot: { viewport: { width: 1280, height: 900 }, touchDevice: false, settings: { ...SETTINGS, remoteDesktopViewerScreen: 'desktop' } },
}, (env) => scenarios(env, { width: 1280, tag: 'desktop' }));

await run('phone', {
  port: 8442, viewer: 'remote-desktop-mobile-view',
  boot: { viewport: { width: 390, height: 844 }, touchDevice: true, settings: { ...SETTINGS, remoteDesktopViewerScreen: 'touch', remoteDesktopTouchInputMode: 'mouse' } },
}, (env) => scenarios(env, { width: 390, tag: 'phone' }));

// ---- a host that cannot minimise: only the admin door is offered; no admin door: only Show desktop -----------------
showDesktopAvailable = false;
await run('no-show-desktop', {
  port: 8443, viewer: 'remote-desktop-window',
  boot: { viewport: { width: 1280, height: 900 }, touchDevice: false, settings: { ...SETTINGS, remoteDesktopViewerScreen: 'desktop' } },
}, async (env) => {
  await env.sockets.at(-1).send(BLOCKED);
  await env.page.getByTestId('remote-desktop-input-blocked').waitFor({ timeout: 10000 });
  assert.equal(await env.page.getByTestId('remote-desktop-show-desktop').count(), 0);
  assert.equal(await env.page.getByTestId('remote-desktop-input-blocked-unlock').count(), 1);
  await assertCentred(env.page);
  await shot(env, 'desktop-03-no-show-desktop.png');
  record('desktop: a host without Show desktop offers only Unlock admin screens, centred');
});
await run('no-show-desktop-phone', {
  port: 8445, viewer: 'remote-desktop-mobile-view',
  boot: { viewport: { width: 390, height: 844 }, touchDevice: true, settings: { ...SETTINGS, remoteDesktopViewerScreen: 'touch', remoteDesktopTouchInputMode: 'mouse' } },
}, async (env) => {
  await env.sockets.at(-1).send(BLOCKED);
  await env.page.getByTestId('remote-desktop-input-blocked').waitFor({ timeout: 10000 });
  assert.equal(await env.page.getByTestId('remote-desktop-show-desktop').count(), 0);
  await assertCentred(env.page);
  await shot(env, 'phone-03-no-show-desktop.png');
  record('phone: a host without Show desktop offers only Unlock admin screens, centred');
});
showDesktopAvailable = true;
serviceState = 'absent';
await run('no-admin-door', {
  port: 8444, viewer: 'remote-desktop-window',
  boot: { viewport: { width: 1280, height: 900 }, touchDevice: false, settings: { ...SETTINGS, remoteDesktopViewerScreen: 'desktop' } },
}, async (env) => {
  await env.sockets.at(-1).send(BLOCKED);
  await env.page.getByTestId('remote-desktop-input-blocked').waitFor({ timeout: 10000 });
  assert.equal(await env.page.getByTestId('remote-desktop-show-desktop').count(), 1);
  assert.equal(await env.page.getByTestId('remote-desktop-input-blocked-unlock').count(), 0);
  await assertCentred(env.page);
  await shot(env, 'desktop-04-no-admin-door.png');
  record('desktop: with no Console Host service only Show desktop is offered, centred');
});
await run('no-admin-door-phone', {
  port: 8446, viewer: 'remote-desktop-mobile-view',
  boot: { viewport: { width: 390, height: 844 }, touchDevice: true, settings: { ...SETTINGS, remoteDesktopViewerScreen: 'touch', remoteDesktopTouchInputMode: 'mouse' } },
}, async (env) => {
  await env.sockets.at(-1).send(BLOCKED);
  await env.page.getByTestId('remote-desktop-input-blocked').waitFor({ timeout: 10000 });
  assert.equal(await env.page.getByTestId('remote-desktop-input-blocked-unlock').count(), 0);
  await assertCentred(env.page);
  await shot(env, 'phone-04-no-admin-door.png');
  record('phone: with no Console Host service only Show desktop is offered, centred');
});
console.log('ALL PASS');
