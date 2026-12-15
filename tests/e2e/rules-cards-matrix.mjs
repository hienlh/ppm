// Windows installer gate. Node >=22 with node:sqlite; Bun runs the fake Telegram API.
// PORT=39439 PPM_RS_BINARY=<staged/ppm.exe> PPM_RS_WEB=<staged/web>
// PPM_PLAYWRIGHT_MODULE=<playwright-core/index.mjs> node --max-old-space-size=4096
// tests/e2e/rules-cards-matrix.mjs D:/ppm-wt/<fresh-output-folder>
// RULES_MATRIX_FILTER is diagnostic only: filtered runs are never a complete installer gate.
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { start, memoryGate } from './fixtures/rules-matrix-runtime.mjs';
import { kinds, surfaces, seed, unavailable } from './fixtures/rules-matrix-seed.mjs';
import { launchBrowser, webDecide } from './fixtures/rules-matrix-web.mjs';
import { prepareTelegram, telegram } from './fixtures/rules-matrix-telegram.mjs';
import { assistantDecide } from './fixtures/rules-matrix-assistant.mjs';
import { evidence } from './fixtures/rules-matrix-evidence.mjs';
import assert from 'node:assert/strict';

const results = [];
let rig, browser;
let watchdog, memoryFailure, manifest;
const filter = process.env.RULES_MATRIX_FILTER ? new RegExp(process.env.RULES_MATRIX_FILTER) : null;
try {
  rig = await start();
  manifest = await evidence(rig);
  browser = await launchBrowser(rig);
  watchdog = setInterval(() => {
    try { memoryGate(); } catch (error) {
      memoryFailure = error;
      rig.stop();
      void browser.close().catch(() => {});
    }
  }, 5000);
  const telegramDecide = await telegram(rig);
  for (const kind of kinds) for (const provider of ['claude', 'codex']) {
    const migrations = provider === 'codex' && ['agent-own', 'agent-starting', 'reports'].includes(kind)
      ? ['before-original', 'before-thread', 'after-original', 'after-thread'] : ['before-original'];
    for (const migration of migrations) for (const surface of surfaces) for (const action of ['approve', 'revert']) {
      const row = { kind, provider, migration, surface, action };
      if (filter && !filter.test(Object.values(row).join(' '))) continue;
      const reason = unavailable(kind, surface);
      if (reason) results.push({ ...row, result: 'N/A', detail: reason });
      else {
        if (memoryFailure) throw memoryFailure;
        memoryGate();
        try {
          if (surface === 'telegram') await prepareTelegram(rig);
          const item = await seed(rig, kind, provider, migration);
          if (surface === 'telegram') await telegramDecide(item, action);
          else if (surface === 'layer-api') {
            await rig.call('POST', '/api/org/rules/layer/decision', { kind: item.scopeKind, id: item.requestId, hash: item.hash, action });
          }
          else if (surface === 'assistant-tool') await assistantDecide(rig, item, action);
          else await webDecide(rig, browser, item, surface, action);
          item.check(action);
          if (provider === 'codex' && ['self', 'reports'].includes(item.scopeKind)) {
            for (const id of [item.owner, item.thread]) {
              const { detail } = await rig.call('GET', `/api/org/rules/layer?${new URLSearchParams({ kind: item.scopeKind, id })}`);
              assert.equal(detail.layer.accepted ?? '', action === 'approve' ? item.proposed : item.base, 'both aliases read decided text');
              assert.equal(detail.layer.held, null, 'both aliases have no held change');
            }
          }
          results.push({ ...row, result: 'PASS', detail: '' });
        } catch (error) {
          results.push({ ...row, result: 'FAIL', detail: error.message });
        }
      }
      console.log(Object.values(results.at(-1)).join(' | '));
      writeFileSync(join(rig.out, 'matrix.json'), JSON.stringify({ manifest, complete: false, results }, null, 2));
    }
  }
  const gaps = filter ? [] : kinds.flatMap(kind => ['claude', 'codex'].filter(provider => !results.some(r =>
    r.kind === kind && r.provider === provider && ['phone-390', 'telegram'].includes(r.surface) && r.action === 'approve' && r.result === 'PASS')).map(provider => `${kind}/${provider}`));
  const complete = !filter;
  writeFileSync(join(rig.out, 'matrix.json'), JSON.stringify({ manifest, complete, phoneApprovalGaps: gaps, results }, null, 2));
  console.table(results);
  console.log(`PASS ${results.filter(r => r.result === 'PASS').length}; FAIL ${results.filter(r => r.result === 'FAIL').length}; N/A ${results.filter(r => r.result === 'N/A').length}; complete=${complete}`);
  if (gaps.length) console.log('Phone approval gaps: ' + gaps.join(', '));
  process.exitCode = results.some(r => r.result === 'FAIL') || !complete ? 1 : 0;
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
} finally {
  clearInterval(watchdog);
  try { await browser?.close(); }
  finally { try { rig?.db.close(); } finally { rig?.stop(); } }
}
