import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { until } from './rules-matrix-runtime.mjs';

export async function assistantPropose(rig, kind) {
  const id = randomUUID();
  rig.db.prepare('INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?,?,?,?)').run(id, 'claude', 'Matrix proposer', new Date().toISOString());
  const ws = new WebSocket(rig.base.replace('http:', 'ws:') + `/ws/project/__assistant__/chat/${id}?providerId=claude&token=${encodeURIComponent(rig.token)}`);
  const frames = [];
  ws.onmessage = event => frames.push(JSON.parse(String(event.data)));
  try {
    await until('Assistant proposer socket', () => ws.readyState === WebSocket.OPEN);
    ws.send(JSON.stringify({ type: 'message', content: `MATRIX_PROPOSE ${kind}` }));
    return await until('Assistant creates real proposal', () => {
      const error = frames.find(f => f.type === 'error');
      assert.ok(!error, error?.message);
      return rig.db.prepare("SELECT id,payload_json,title FROM assistant_cards WHERE kind='rules_change' AND status='open' AND json_extract(payload_json,'$.rulesProposer')='assistant' ORDER BY created_at DESC LIMIT 1").get();
    }, 30000);
  } finally { ws.send(JSON.stringify({ type: 'cancel' })); ws.close(); }
}

export async function assistantDecide(rig, item, action) {
  const id = randomUUID();
  rig.db.prepare('INSERT INTO assistant_sessions(id,provider,title,created) VALUES(?,?,?,?)').run(id, 'claude', 'Matrix tool caller', new Date().toISOString());
  const ws = new WebSocket(rig.base.replace('http:', 'ws:') + `/ws/project/__assistant__/chat/${id}?providerId=claude&token=${encodeURIComponent(rig.token)}`);
  const frames = [];
  ws.onmessage = event => frames.push(JSON.parse(String(event.data)));
  try {
    await until('Assistant socket', () => ws.readyState === WebSocket.OPEN);
    ws.send(JSON.stringify({ type: 'message', content: `MATRIX_DECIDE ${item.cardId} ${action}` }));
    const approval = await until('Assistant rules-change approval', () => {
      const error = frames.find(f => f.type === 'error');
      assert.ok(!error, error?.message);
      return frames.find(f => f.type === 'approval_request' && f.tool === 'rules_change_decide');
    }, 30000);
    assert.equal(item.status(), 'open', 'tool must not decide before user approval');
    assert.ok(JSON.stringify(approval.summary).includes('Matrix proposed rule'), 'approval shows actual change');
    ws.send(JSON.stringify({ type: 'approval_response', requestId: approval.requestId, approved: true }));
    await until('Assistant tool decides', () => ['answered', 'resolved'].includes(item.status()));
  } finally {
    ws.send(JSON.stringify({ type: 'cancel' }));
    ws.close();
  }
}
