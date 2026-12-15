// A Codex chat asks the user, against a real scratch ppm-rs server on Windows (ppm/326). Codex's `request_user_input`
// was refused ("Unsupported approval request") and its async variant dropped, so a Codex agent told the user it had
// asked while no card ever showed. Checks, with a fake Codex app-server (fixtures/codex-ask-question-fake.mjs):
//   - every thread turns on `features.default_mode_request_user_input`, so Codex offers the tool outside Plan mode;
//   - Default mode: the question becomes PPM's question card on every device, and the answer reaches Codex keyed by
//     Codex's own question ids;
//   - Plan mode: the same card; a skip answers nothing;
//   - a request with no readable question is refused with an error that says nothing was shown;
//   - `request_user_input_async`: the questions show live as an inline card.
//
//   PPM_RS_BINARY=<ppm.exe beside app/ and node_modules/> PPM_RS_WEB=<dist/web> PORT=<scratch port> \
//   node tests/e2e/codex-ask-question-e2e.mjs D:\ppm-wt\<fresh dir>
//
// Needs Node 22.5+ (`node:sqlite`, a global `WebSocket`).
import assert from 'node:assert/strict';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { start, until } from './fixtures/rules-matrix-runtime.mjs';

const results = [];
let rig;
const sockets = [];
function socket(id) {
  const ws = new WebSocket(rig.base.replace('http:', 'ws:') + `/ws/project/matrix/chat/${id}?providerId=codex&token=${encodeURIComponent(rig.token)}`);
  const events = [];
  ws.addEventListener('message', m => { try { events.push(JSON.parse(m.data)); } catch { /* not JSON */ } });
  sockets.push(ws);
  return { ws, events };
}
const log = () => existsSync(join(rig.out, 'codex-ask.jsonl'))
  ? readFileSync(join(rig.out, 'codex-ask.jsonl'), 'utf8').trim().split('\n').map(l => JSON.parse(l)) : [];
const answers = () => log().filter(r => r.kind === 'answer');
const card = events => events.find(e => e.type === 'approval_request' && e.tool === 'AskUserQuestion' && !e.approved);
const dones = events => events.filter(e => e.type === 'done').length;

function seedChat(title) {
  const id = randomUUID();
  rig.db.prepare('INSERT INTO chat_sessions(id,project,title,created) VALUES(?,?,?,?)').run(id, 'matrix', title, new Date().toISOString());
  rig.db.prepare('INSERT INTO codex_sessions(id,thread_id) VALUES(?,NULL)').run(id);
  return id;
}
async function step(name, fn) {
  try { await fn(); results.push({ name, result: 'PASS' }); } catch (error) { results.push({ name, result: 'FAIL', detail: error.message }); }
  console.log(results.at(-1));
}

try {
  rig = await start({ codexFixture: fileURLToPath(new URL('./fixtures/codex-ask-question-fake.mjs', import.meta.url)) });
  rig.db.prepare('INSERT OR IGNORE INTO projects(path,name,sort_order) VALUES(?,?,0)').run(rig.project, 'matrix');

  const chat = seedChat('Default-mode Codex chat');
  const a = socket(chat), b = socket(chat);
  await until('both devices connected', () => a.ws.readyState === WebSocket.OPEN && b.ws.readyState === WebSocket.OPEN);

  await step('default mode: a blocking question is a card on every device and the answer reaches Codex by id', async () => {
    a.ws.send(JSON.stringify({ type: 'message', content: 'ASK_BLOCKING which database auth?', permissionMode: 'default' }));
    const shown = await until('question card on the sending device', () => card(a.events), 30000);
    await until('question card on the other device', () => card(b.events)?.requestId === shown.requestId, 10000);
    assert.deepEqual(shown.questions.map(q => q.id), ['db_auth', 'region']);
    assert.equal(shown.questions[0].question, 'Which auth for the database?');
    assert.deepEqual(shown.questions[0].options.map(o => o.label), ['IAM (Recommended)', 'Password']);
    assert.equal(shown.questions[1].allowsFreeText, true, 'a question with no options takes a typed answer');
    const threadStart = log().find(r => r.kind === 'thread/start');
    assert.equal(threadStart?.params?.config?.['features.default_mode_request_user_input'], true, 'thread turns on default-mode questions');
    a.ws.send(JSON.stringify({ type: 'approval_response', requestId: shown.requestId, approved: true,
      answersById: { db_auth: ['IAM (Recommended)'], region: ['eu-west-2'] } }));
    const [answer] = await until('answer reaches Codex', () => answers().length && answers(), 15000);
    assert.deepEqual(answer.reply.result, { answers: { db_auth: { answers: ['IAM (Recommended)'] }, region: { answers: ['eu-west-2'] } } });
    await until('turn done', () => dones(a.events) >= 1, 15000);
  });

  await step('a request with no readable question is refused with an error, and no card shows', async () => {
    const before = a.events.length, seen = answers().length;
    a.ws.send(JSON.stringify({ type: 'message', content: 'ASK_EMPTY', permissionMode: 'default' }));
    const answer = await until('refusal reaches Codex', () => answers()[seen], 30000);
    assert.equal(answer.reply.result, undefined);
    assert.match(answer.reply.error?.message ?? '', /Nothing was shown/);
    await until('turn done', () => dones(a.events) >= 2, 15000);
    assert.equal(card(a.events.slice(before)), undefined, 'no card for an unreadable request');
  });

  await step('request_user_input_async shows live as an inline question card', async () => {
    const before = a.events.length;
    a.ws.send(JSON.stringify({ type: 'message', content: 'ASK_ASYNC', permissionMode: 'default' }));
    const inline = await until('inline question', () => a.events.slice(before).find(e => e.type === 'tool_use' && e.tool === 'RequestUserInput'), 30000);
    assert.equal(inline.input.questions[0].question, 'Ship today?');
    assert.deepEqual(inline.input.questions[0].options.map(o => o.label), ['Yes', 'No']);
    await until('turn done', () => dones(a.events) >= 3, 15000);
  });

  const planned = seedChat('Plan-mode Codex chat');
  const p = socket(planned);
  await until('plan chat connected', () => p.ws.readyState === WebSocket.OPEN);
  await step('plan mode: the same card, and a skip answers nothing', async () => {
    const seen = answers().length;
    p.ws.send(JSON.stringify({ type: 'message', content: 'ASK_BLOCKING in plan mode', permissionMode: 'plan' }));
    const shown = await until('question card in plan mode', () => card(p.events), 30000);
    assert.deepEqual(shown.questions.map(q => q.id), ['db_auth', 'region']);
    p.ws.send(JSON.stringify({ type: 'approval_response', requestId: shown.requestId, approved: false }));
    const answer = await until('skip reaches Codex', () => answers()[seen], 15000);
    assert.deepEqual(answer.reply.result, { answers: {} });
    await until('turn done', () => dones(p.events) >= 1, 15000);
  });

  writeFileSync(join(rig.out, 'codex-ask-results.json'), JSON.stringify(results, null, 2));
  process.exitCode = results.length === 4 && results.every(r => r.result === 'PASS') ? 0 : 1;
} finally {
  for (const ws of sockets) { try { ws.close(); } catch { /* closed */ } }
  try { rig?.db.close(); } finally { rig?.stop(); }
}
