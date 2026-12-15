// Supplementary regression: first project proposal with NULL raw manager baseline.
// Same environment and fresh output directory contract as rules-cards-matrix.mjs.
import assert from 'node:assert/strict';
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { start, until, memoryGate } from './fixtures/rules-matrix-runtime.mjs';
import { seed } from './fixtures/rules-matrix-seed.mjs';
import { evidence } from './fixtures/rules-matrix-evidence.mjs';
import { standingInstructions } from './fixtures/rules-matrix-standing.mjs';

let rig;
let watchdog, memoryFailure;
const results = [];
async function sessionCall(caller, params, beforeCall = () => {}) {
  const output = join(rig.out, 'entry-result.json');
  rmSync(output, { force: true });
  for (const file of ['entry-ready', 'entry-go']) rmSync(join(rig.out, file), { force: true });
  const ws = new WebSocket(rig.base.replace('http:', 'ws:') + `/ws/project/matrix/chat/${caller}?providerId=claude&token=${encodeURIComponent(rig.token)}`);
  try {
    await until('manager socket', () => ws.readyState === WebSocket.OPEN);
    ws.send(JSON.stringify({ type: 'message', content: 'MATRIX_SESSION_TOOL ' + Buffer.from(JSON.stringify(params)).toString('base64') }));
    await until('session fixture ready', () => existsSync(join(rig.out, 'entry-ready')), 30000);
    beforeCall();
    writeFileSync(join(rig.out, 'entry-go'), 'go');
    await until('session MCP result', () => existsSync(output), 30000);
    const result = JSON.parse(readFileSync(output, 'utf8'));
    assert.ok(!result.error && !result.result?.isError, 'real session tool succeeded: ' + JSON.stringify(result));
    return result;
  } finally { if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'cancel' })); ws.close(); }
}
try {
  rig = await start({ sessionTools: true });
  watchdog = setInterval(() => {
    try { memoryGate(); } catch (error) { memoryFailure = error; rig.stop(); }
  }, 5000);
  const manifest = await evidence(rig);
  for (const action of ['approve', 'revert']) {
    const row = { kind: 'project-first-null-baseline', provider: 'claude', surface: 'session-mcp-to-layer-api', action };
    try {
      if (memoryFailure) throw memoryFailure;
      const item = await seed(rig, 'project', 'claude');
      rig.db.exec('DELETE FROM assistant_cards; DELETE FROM org_rules; UPDATE manager_chats SET rules_approved=NULL,rules_accepted=NULL,rules_proposed=NULL,rules_pending_hash=NULL');
      rmSync(join(rig.project, '.ppm', 'manager.md'), { force: true });
      const before = await rig.call('GET', `/api/org/rules/layer?${new URLSearchParams({ kind: 'project', id: rig.project })}`);
      const base = before.detail.layer.accepted ?? '';
      assert.ok(base.length, 'inherited manager template is nonempty');
      const params = { name: 'org_rules_propose', arguments: { scope: 'project', text: '- Ask before publishing.', reason: 'Safe starting rules' } };
      const reply = await sessionCall(item.owner, params, () => {
        // Manager turn preparation can initialize its file. Restore the precise first-proposal
        // precondition after provider startup, immediately before the real MCP request.
        rig.db.exec('DELETE FROM assistant_cards; DELETE FROM org_rules; UPDATE manager_chats SET rules_approved=NULL,rules_accepted=NULL,rules_proposed=NULL,rules_pending_hash=NULL');
        const raw = rig.db.prepare('SELECT rules_approved,rules_accepted FROM manager_chats').get();
        assert.equal(raw.rules_approved, null);
        assert.equal(raw.rules_accepted, null);
      });
      const card = rig.db.prepare("SELECT id,payload_json FROM assistant_cards WHERE kind='rules_change' AND status='open'").get();
      assert.ok(card, 'real proposal created held card');
      const payload = JSON.parse(card.payload_json);
      const heldReply = JSON.parse(reply.result.content[0].text);
      assert.equal(heldReply.cardId, card.id);
      assert.deepEqual(heldReply.appliedCounts, {added:0,removed:0});
      assert.ok(heldReply.pending.added > 0 && heldReply.pending.lines > 0);
      assert.equal(heldReply.added, undefined);
      const state = rig.db.prepare('SELECT rules_proposed FROM manager_chats').get();
      assert.ok(state.rules_proposed.includes('Ask before publishing.'), 'actual proposed line persisted');
      await rig.call('POST', '/api/org/rules/layer/decision', { kind: 'project', id: rig.project, hash: payload.rulesHash, action });
      const final = rig.db.prepare('SELECT rules_accepted,rules_pending_hash FROM manager_chats').get();
      assert.equal(final.rules_accepted?.trim(), (action === 'approve' ? state.rules_proposed : base).trim());
      assert.equal(final.rules_pending_hash, null);
      assert.ok(['answered', 'resolved'].includes(rig.db.prepare('SELECT status FROM assistant_cards WHERE id=?').get(card.id).status));
      results.push({ ...row, result: 'PASS' });
    } catch (error) { results.push({ ...row, result: 'FAIL', detail: error.message }); }
    console.log(results.at(-1));
  }
  for (const provider of ['claude', 'codex']) for (const action of ['approve', 'revert']) {
    const row = { kind: 'create-session-starting', provider, surface: 'session-mcp-to-layer-api', action };
    try {
      if (memoryFailure) throw memoryFailure;
      const item = await seed(rig, 'project', 'claude');
      rig.db.exec('DELETE FROM assistant_cards; DELETE FROM org_rules; UPDATE manager_chats SET rules_proposed=NULL,rules_pending_hash=NULL');
      rig.db.prepare("INSERT OR REPLACE INTO settings(key,value) VALUES('ai',?)").run(JSON.stringify({ ppm_tools: { create_session: true }, session_collab: { askBeforeCreate: false } }));
      await sessionCall(item.owner, { name: 'create_session', arguments: { title: 'Matrix designer', task: 'Stay in the scratch fixture.', provider, role: { title: 'Matrix designer', rules: '- Ask before publishing.' } } });
      const card = rig.db.prepare("SELECT id,payload_json FROM assistant_cards WHERE kind='rules_change' AND status='open' AND json_extract(payload_json,'$.rulesScope.kind')='self'").get();
      assert.ok(card, 'create_session generated starting-rules card');
      const payload = JSON.parse(card.payload_json), owner = payload.rulesScope.id;
      assert.equal(payload.rulesScope.kind, 'self');
      assert.ok(rig.db.prepare('SELECT 1 FROM org_members WHERE session_id=?').get(owner), 'member stored at original PPM ID');
      if (provider === 'codex') await until('real first-turn Codex migration', () => rig.db.prepare('SELECT thread_id FROM codex_sessions WHERE id=?').get(owner)?.thread_id);
      const stored = rig.db.prepare("SELECT accepted,proposed FROM org_rules WHERE scope_kind='self' AND scope_id=?").get(owner);
      assert.ok(stored?.proposed.includes('Ask before publishing.'), 'starting proposal retained original storage ID');
      await rig.call('POST', '/api/org/rules/layer/decision', { kind: 'self', id: owner, hash: payload.rulesHash, action });
      const final = rig.db.prepare("SELECT accepted,pending_hash FROM org_rules WHERE scope_kind='self' AND scope_id=?").get(owner);
      assert.equal(final.accepted ?? '', action === 'approve' ? stored.proposed : stored.accepted ?? '');
      assert.equal(final.pending_hash, null);
      assert.ok(['answered', 'resolved'].includes(rig.db.prepare('SELECT status FROM assistant_cards WHERE id=?').get(card.id).status));
      results.push({ ...row, result: 'PASS' });
    } catch (error) { results.push({ ...row, result: 'FAIL', detail: error.message }); }
    console.log(results.at(-1));
  }
  results.push(...await standingInstructions(rig));
  writeFileSync(join(rig.out, 'entry-paths.json'), JSON.stringify({ manifest, results }, null, 2));
  process.exitCode = results.some(r => r.result === 'FAIL') ? 1 : 0;
} finally { clearInterval(watchdog); try { rig?.db.close(); } finally { rig?.stop(); } }
