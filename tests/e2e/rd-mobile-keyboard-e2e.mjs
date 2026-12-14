// Windows only. Rust-served web, 390px Chrome, recording-only sockets; simulated IME.
// PLAYWRIGHT_MODULE=<index.mjs> node tests/e2e/rd-mobile-keyboard-e2e.mjs <out> <package>
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { boot, until } from './fixtures/rd-touch-scratch.mjs';

const env = await boot(process.argv[2], process.argv[3], 8419);
const { page, touch, out } = env;
const results = [];
const input = page.getByTestId('remote-desktop-virtual-keyboard-input');
const bar = page.getByTestId('remote-desktop-mobile-key-bar');
const pad = '\u200b'.repeat(8);
const sent = () => page.evaluate(() => window.__rdSent);
const clear = () => page.evaluate(() => { window.__rdSent = []; });
const focused = () => input.evaluate(el => document.activeElement === el);
const recordedText = async () => {
  let value = '';
  for (const m of await sent()) {
    if (m.type === 'text') value += m.text;
    if (m.type === 'key' && m.down && m.code === 'Backspace') value = Array.from(value).slice(0, -1).join('');
    if (m.type === 'key' && m.down && m.code === 'Enter') value += '\n';
  }
  return value;
};
const record = name => { results.push({ name, pass: true }); console.log('PASS', name); };
async function value(next, composing) {
  await input.evaluate((el, { next, composing }) => {
    el.value = next;
    el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: composing ? 'insertCompositionText' : 'insertText', isComposing: composing }));
  }, { next, composing });
}
async function reset() {
  await page.getByRole('button', { name: 'Keyboard', exact: true }).click();
  await until(focused, 'keyboard focus');
  await clear();
}
try {
  await reset();
  assert.equal(await input.evaluate(el => getComputedStyle(el).fontSize), '16px');
  assert.equal(await input.getAttribute('enterkeyhint'), 'enter');
  await input.dispatchEvent('compositionstart', { data: '' });
  for (const word of ['v', 'vi', 'vie', 'viê', 'viêt', 'việt']) {
    await value(pad + word, true);
    assert.equal(await recordedText(), word, 'every composition rewrite is sent immediately');
  }
  const beforeEnd = await sent();
  await input.dispatchEvent('compositionend', { data: 'việt' });
  assert.deepEqual(await sent(), beforeEnd, 'compositionend must not duplicate the final word');
  record('Vietnamese composition sent before compositionend');

  await reset();
  for (let n = 0; n < 10; n++) {
    await input.evaluate(el => {
      el.value = el.value.slice(0, -1);
      el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'deleteContentBackward' }));
    });
  }
  assert.equal((await sent()).filter(m => m.code === 'Backspace' && m.down).length, 10);
  assert.equal(await recordedText(), '');
  assert.ok((await input.inputValue()).length >= 4, 'zero-width padding is replenished');
  record('Ten empty-field Backspaces forwarded without exhausting padding');

  await clear();
  await input.dispatchEvent('keydown', { key: 'Enter', code: '', bubbles: true });
  assert.equal(await recordedText(), '\n');
  assert.deepEqual(await sent(), [{ type: 'key', code: 'Enter', down: true }, { type: 'key', code: 'Enter', down: false }]);
  record('Code-empty Enter sends one down/up pair');

  await reset();
  await value(pad + 'abc', false);
  assert.equal(await recordedText(), 'abc');
  await clear();
  await bar.getByRole('button', { name: 'Ctrl', exact: true }).click();
  assert.ok(await focused(), 'Ctrl retains input focus');
  await value(pad + 'abca', false);
  await bar.getByRole('button', { name: 'Ctrl', exact: true }).click();
  await bar.getByRole('button', { name: 'Esc', exact: true }).click();
  assert.ok(await focused(), 'Esc retains input focus');
  assert.ok(await bar.isVisible());
  const keys = await sent();
  assert.ok(keys.some(m => m.code === 'KeyA' && m.down));
  assert.ok(keys.some(m => m.code === 'Escape' && m.down));
  assert.ok(!keys.some(m => m.type === 'text'), 'sticky combo sends keys, not text');
  assert.deepEqual(keys, [
    { type: 'key', code: 'ControlLeft', down: true },
    { type: 'key', code: 'KeyA', down: true }, { type: 'key', code: 'KeyA', down: false },
    { type: 'key', code: 'ControlLeft', down: false },
    { type: 'key', code: 'Escape', down: true }, { type: 'key', code: 'Escape', down: false },
  ]);
  record('Ctrl+A and Esc send ordered keys; key bar preserves focus');
  await page.screenshot({ path: join(out, 'keyboard-390.png') });

  await input.evaluate(el => el.blur());
  const box = await page.getByTestId('remote-desktop-mobile-stage-container').boundingBox();
  const x = box.x + box.width / 2, y = box.y + box.height / 2;
  const transform = () => page.getByTestId('remote-desktop-canvas').evaluate(el => {
    const m = new DOMMatrix(getComputedStyle(el.parentElement).transform);
    return { scale: m.a, panX: m.e, panY: m.f };
  });
  await touch('touchStart', [{ x: x - 40, y }, { x: x + 40, y }]);
  await touch('touchMove', [{ x: x - 120, y }, { x: x + 120, y }]);
  await touch('touchEnd', []);
  await until(async () => (await transform()).scale > 2, 'pinch zoom');
  const initial = await transform();
  await clear();
  for (let n = 0; n < 6; n++) {
    await touch('touchStart', [{ x: x - 100, y }]);
    for (let dx = -60; dx <= 150; dx += 30) await touch('touchMove', [{ x: x + dx, y }]);
    await touch('touchEnd', []);
    await page.waitForTimeout(320); // separate gestures, avoiding double-tap-drag
    if (n === 0) {
      const cursor = await page.getByTestId('remote-desktop-virtual-cursor').boundingBox();
      assert.ok(Math.abs(cursor.x + cursor.width / 2 - (box.x + box.width - 48)) < 2,
        'cursor stays 48px inside the edge while more host content remains');
    }
  }
  await until(async () => (await transform()).panX < initial.panX - 10, 'cursor edge follows');
  const final = await transform();
  const moves = (await sent()).filter(m => m.type === 'pointer');
  assert.ok(moves.some(m => m.xFrac >= 0.99), 'cursor reaches host right edge');
  const limit = (box.width * final.scale - box.width) / 2;
  assert.ok(Math.abs(final.panX + limit) < 2, 'view stops exactly at host right edge');
  record('Zoomed Mouse view follows cursor and stops at host edge');
  await page.screenshot({ path: join(out, 'zoom-follow-390.png') });
} catch (error) {
  results.push({ name: 'failure', pass: false, error: String(error) });
  await page.screenshot({ path: join(out, 'failure-390.png') }).catch(() => {});
  throw error;
} finally {
  writeFileSync(join(out, 'keyboard-results.json'), JSON.stringify({ mode: 'recording-only WebSocket; no native input', serverPid: env.serverPid, browserPid: env.browserPid, results }, null, 2));
  await env.stop();
}
