// Windows scratch-server regression. Same required environment as rules-cards-matrix.mjs.
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { randomUUID } from 'node:crypto';
import { start, until, memoryGate } from './fixtures/rules-matrix-runtime.mjs';
import { launchBrowser } from './fixtures/rules-matrix-web.mjs';
import { evidence } from './fixtures/rules-matrix-evidence.mjs';

let rig, browser, context, page, watchdog;
const sockets = [];
const events = [];
try {
  console.log('Starting scratch fixture');
  rig = await start({ codexFixture: fileURLToPath(new URL('./fixtures/codex-credits-cli.mjs', import.meta.url)) });
  console.log('Scratch fixture ready');
  watchdog = setInterval(() => { try { memoryGate(); } catch { rig.stop(); void browser?.close(); } }, 5000);
  const manifest = await evidence(rig);
  console.log('Artifact hashes recorded');
  const session = randomUUID(), account = 'fixture-business', home = join(rig.rsHome, 'codex-accounts', 'fixture-business');
  mkdirSync(home, { recursive: true });
  const ai = JSON.parse(rig.db.prepare("SELECT value FROM settings WHERE key='ai'").get()?.value ?? '{}');
  ai.providers = { ...ai.providers, codex: {} };
  rig.db.prepare("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)").run(JSON.stringify(ai));
  rig.db.prepare('INSERT INTO projects(path,name,sort_order) VALUES(?,?,0)').run(rig.project, 'matrix');
  rig.db.prepare('INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,?,?)').run(session, 'matrix', 'Credit regression fixture', new Date().toISOString());
  rig.db.prepare('INSERT INTO codex_sessions(id,thread_id) VALUES(?,NULL)').run(session);
  const metadata = { id: account, label: 'Fixture Business', type: 'chatgpt', planType: 'business', home, status: 'active', dailyGuardEnabled: false };
  rig.db.prepare("INSERT INTO managed_accounts(provider,id,metadata,credentials) VALUES('codex',?,?,?)").run(account, JSON.stringify(metadata), 'fixture-not-a-credential');
  rig.db.prepare("INSERT INTO managed_session_accounts(session,provider,account) VALUES(?,'codex',?)").run(session, account);
  const ws = new WebSocket(rig.base.replace('http:', 'ws:') + `/ws/project/matrix/chat/${session}?providerId=codex&token=${encodeURIComponent(rig.token)}`);
  sockets.push(ws);
  ws.addEventListener('message', e => events.push(JSON.parse(e.data)));
  await until('socket open', () => ws.readyState === WebSocket.OPEN);
  writeFileSync(join(rig.out, 'deplete'), 'fixture');
  ws.send(JSON.stringify({ type: 'message', content: 'Fixture depletion.', model: 'fixture', clientMessageId: randomUUID() }));
  await until('persisted stop', () => rig.db.prepare('SELECT stop FROM chat_turn_stops WHERE id=?').get(session), 30000);
  await until('one incident card', () => rig.db.prepare("SELECT count(*) AS n FROM assistant_cards WHERE title='Codex account held'").get().n === 1);
  const card = rig.db.prepare("SELECT id FROM assistant_cards WHERE title='Codex account held'").get();
  browser = await launchBrowser(rig);
  context = await browser.newContext({ viewport: { width: 1440, height: 1000 }, serviceWorkers: 'block' });
  await context.addInitScript(token => {
    localStorage.setItem('ppm-auth-token', token);
    localStorage.setItem('ppm-onboarding-v1', JSON.stringify({ version: 1, status: 'dismissed', completed: [], skipped: [] }));
  }, rig.token);
  page = await context.newPage();
  page.setDefaultTimeout(10000);
  await page.goto(`${rig.base}/waiting?card=${card.id}`);
  await page.getByText('Codex account held', { exact: true }).first().waitFor();
  await page.screenshot({ path: join(rig.out, 'credit-hold-card.png') });
  await page.goto(rig.base + '/?openSettings=accounts');
  await page.getByTestId('accounts-tab-codex').click();
  await page.getByText('Fixture Business', { exact: true }).first().waitFor();
  await page.screenshot({ path: join(rig.out, 'account-credits.png') });
  const closeWindows = async () => {
    const close=page.locator('[data-window-kind]').getByRole('button', {name:'Close window',exact:true});
    for(let i=0;i<5 && await close.count();i++) await close.first().click();
  };
  await closeWindows();
  const chatUrl = `${rig.base}/project/matrix/chat/codex/${session}`;
  await page.goto(chatUrl);
  await closeWindows();
  await page.getByText(/Stopped:/).first().waitFor();
  await page.screenshot({ path: join(rig.out, 'stopped-before-success.png') });
  // Scratch owner explicitly clears the hold; live accounts are never touched.
  await rig.call('PATCH', `/api/codex-accounts/${account}`, { clearCreditHold: true });
  rmSync(join(rig.out, 'deplete'));
  events.length = 0;
  const recovery = new WebSocket(rig.base.replace('http:', 'ws:') + `/ws/project/matrix/chat/${session}?providerId=codex&token=${encodeURIComponent(rig.token)}`);
  sockets.push(recovery);
  recovery.addEventListener('message', e => events.push(JSON.parse(e.data)));
  await until('recovery socket open', () => recovery.readyState === WebSocket.OPEN);
  recovery.send(JSON.stringify({ type: 'message', content: 'Fixture recovery.', model: 'fixture', clientMessageId: randomUUID() }));
  await until('success clears persisted stop', () => !rig.db.prepare('SELECT stop FROM chat_turn_stops WHERE id=?').get(session), 30000);
  await until('live clear event', () => events.some(e => e.type === 'turn_stop' && e.stop === null));
  await page.reload();
  await page.waitForTimeout(1000);
  await closeWindows();
  assert.equal(await page.getByText(/Stopped:/).count(), 0, 'reconnect has no stale stop');
  assert.equal(rig.db.prepare("SELECT count(*) AS n FROM assistant_cards WHERE title='Codex account held'").get().n, 1, 'one incident card');
  await page.screenshot({ path: join(rig.out, 'reconnected-after-success.png') });
  writeFileSync(join(rig.out, 'result.json'), JSON.stringify({ result: 'PASS', manifest, checks: ['depletion hold', 'one card', 'live clear', 'persisted clear', 'reconnect clear'] }, null, 2));
  console.log('PASS Codex credits and stale stop');
} catch (error) {
  if(rig) writeFileSync(join(rig.out,'event-status.json'),JSON.stringify(events.map(e=>({type:e.type,phase:e.phase,message:e.message,stop:e.stop,subtype:e.subtype})),null,2));
  await page?.screenshot({ path: join(rig.out, 'failure.png') }).catch(() => {});
  throw error;
} finally {
  clearInterval(watchdog);
  for (const socket of sockets) socket.close();
  await context?.close(); await browser?.close();
  rig?.db.close(); rig?.stop();
}
