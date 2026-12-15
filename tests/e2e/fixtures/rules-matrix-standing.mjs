// Real direct-user turn -> approval-only rules suggestion. Scratch state supplied by matrix runtime.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { seed } from './rules-matrix-seed.mjs';
import { until, memoryGate } from './rules-matrix-runtime.mjs';
import { launchBrowser } from './rules-matrix-web.mjs';

export async function standingInstructions(rig) {
  const results = [];
  memoryGate();
  const browser = await launchBrowser(rig);
  try {
    for (const kind of ['project', 'agent-own']) for (const action of ['approve', 'revert']) {
      const row = { kind: `standing-${kind}`, provider: 'claude', surface: 'direct-user-to-card', action };
      let ws, context;
      try {
        memoryGate();
        const item = await seed(rig, kind, 'claude');
        rig.db.exec('DELETE FROM assistant_cards; DELETE FROM org_rules; UPDATE manager_chats SET rules_proposed=NULL,rules_pending_hash=NULL');
        const settings = JSON.parse(rig.db.prepare("SELECT value FROM settings WHERE key='assistant'").get()?.value ?? '{}');
        settings.rule_changes_need_approval = false;
        settings.permission_mode = 'full';
        rig.db.prepare("INSERT OR REPLACE INTO settings(key,value) VALUES('assistant',?)").run(JSON.stringify(settings));
        const messageId = randomUUID();
        ws = new WebSocket(rig.base.replace('http:', 'ws:') + `/ws/project/matrix/chat/${item.owner}?providerId=claude&token=${encodeURIComponent(rig.token)}`);
        await until('standing instruction socket', () => ws.readyState === WebSocket.OPEN);
        ws.send(JSON.stringify({type:'message', clientMessageId:messageId, content:'From now on, always report failures briefly.'}));
        const card = await until('standing instruction review card', () => rig.db.prepare(
          "SELECT id,payload_json FROM assistant_cards WHERE kind='rules_change' AND status='open' AND json_extract(payload_json,'$.sourceMessage.messageId')=?"
        ).get(messageId), 30000);
        const payload = JSON.parse(card.payload_json);
        assert.equal(payload.sourceMessage.sessionId, item.owner);
        assert.equal(payload.rulesScope.kind, 'self');
        assert.ok(payload.baseHash);
        await until('source turn persisted for history link', () => {
          const saved = JSON.parse(rig.db.prepare('SELECT payload_json FROM assistant_cards WHERE id=?').get(card.id).payload_json);
          return typeof saved.sourceMessage.turnId === 'string' && saved.sourceMessage.turnId.length > 0;
        }, 30000);
        const held = rig.db.prepare("SELECT accepted,proposed FROM org_rules WHERE scope_kind='self' AND scope_id=?").get(payload.rulesScope.id);
        assert.equal(held.accepted ?? '', '', 'Full mode did not apply suggested rules');
        assert.ok(held.proposed.includes('report failures briefly'));
        context = await browser.newContext({viewport:{width:1440,height:1000},serviceWorkers:'block'});
        await context.addInitScript(token => {
          localStorage.setItem('ppm-auth-token', token);
          localStorage.setItem('ppm-onboarding-v1', JSON.stringify({version:1,status:'dismissed',completed:[],skipped:[]}));
        }, rig.token);
        const page = await context.newPage();
        await page.goto(rig.base + '/waiting');
        const shown = page.locator('[data-assistant-card="rules_change"][data-card-status="open"]:visible')
          .filter({hasText:'report failures briefly'}).first();
        await shown.getByRole('button', {name:'View source message',exact:true}).waitFor();
        if (kind === 'project' && action === 'approve') await page.screenshot({path:join(rig.out,'standing-instruction-card.png')});
        await shown.getByRole('button',{name:action === 'approve' ? 'Approve change' : 'Revert',exact:true}).click();
        await until('standing card decided', () => rig.db.prepare('SELECT status FROM assistant_cards WHERE id=?').get(card.id)?.status === 'answered');
        const final = rig.db.prepare("SELECT accepted,pending_hash FROM org_rules WHERE scope_kind='self' AND scope_id=?").get(payload.rulesScope.id);
        assert.equal(final.pending_hash,null);
        assert.equal(final.accepted ?? '', action === 'approve' ? held.proposed : '');
        results.push({...row,result:'PASS'});
      } catch (error) { results.push({...row,result:'FAIL',detail:error.message}); }
      finally {
        await context?.close();
        if (ws?.readyState === WebSocket.OPEN) ws.send(JSON.stringify({type:'cancel'}));
        ws?.close();
      }
    }
  } finally { await browser.close(); }
  return results;
}
