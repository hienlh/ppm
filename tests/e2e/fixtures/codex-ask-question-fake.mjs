// A fake Codex app-server that asks the user questions, for codex-ask-question-e2e.mjs. What the turn does is chosen by
// the first word of the user's message:
//   ASK_BLOCKING  `item/tool/requestUserInput` (Codex's `request_user_input`), waits for PPM's answer, then ends the turn;
//   ASK_EMPTY     the same request with no readable question, which PPM must refuse with an error;
//   ASK_ASYNC     `request_user_input_async`: an agent message completed with `questions` (Codex 0.177.4's shape).
// Every thread/start|resume params and every answer to a request it sent are appended to <PPM_MATRIX_OUTPUT>/codex-ask.jsonl.
import { appendFileSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { randomUUID } from 'node:crypto';

if (process.argv.includes('--version')) { console.log('codex-cli ask-fixture'); process.exit(0); }
const log = value => appendFileSync(join(process.env.PPM_MATRIX_OUTPUT, 'codex-ask.jsonl'), JSON.stringify(value) + '\n');
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const waiting = new Map();
let thread;

function words(input) {
  return (Array.isArray(input) ? input : []).map(part => part?.text ?? '').join(' ');
}
function finish(turn, text) {
  const item = { type: 'agentMessage', id: randomUUID(), text };
  emit({ method: 'item/agentMessage/delta', params: { threadId: thread, turnId: turn.id, itemId: item.id, delta: text } });
  emit({ method: 'item/completed', params: { threadId: thread, turnId: turn.id, item } });
  emit({ method: 'turn/completed', params: { threadId: thread, turn: { ...turn, status: 'completed', error: null } } });
}
function ask(turn, questions) {
  const id = 'ask-' + randomUUID();
  waiting.set(id, reply => {
    log({ kind: 'answer', reply });
    finish(turn, reply.error ? 'ASK_FAILED ' + reply.error.message : 'ASK_ANSWERED ' + JSON.stringify(reply.result));
  });
  emit({ id, method: 'item/tool/requestUserInput', params: { threadId: thread, turnId: turn.id, itemId: 'q-' + id, questions } });
}

for await (const line of createInterface({ input: process.stdin })) {
  const message = JSON.parse(line);
  const { id, method, params = {} } = message;
  if (!method && waiting.has(id)) { const done = waiting.get(id); waiting.delete(id); done(message); continue; }
  if (id === undefined || !method) continue;
  let result = {};
  if (method === 'initialize') result = { userAgent: 'ask-fixture', platformFamily: 'windows', platformOs: 'windows' };
  if (method === 'thread/start' || method === 'thread/resume') {
    thread = params.threadId || randomUUID();
    log({ kind: method, params });
    result = { thread: { id: thread, turns: [], cwd: params.cwd }, model: 'ask-fixture', reasoningEffort: 'low' };
  }
  if (method === 'turn/start') result = { turn: { id: randomUUID(), status: 'inProgress', items: [] } };
  if (method === 'account/read') result = { account: { type: 'apiKey' }, requiresOpenaiAuth: false };
  if (method === 'skills/list') result = { data: [] };
  emit({ id, result });
  if (method !== 'turn/start') continue;
  const turn = result.turn;
  emit({ method: 'turn/started', params: { threadId: thread, turn } });
  const said = words(params.input);
  if (said.includes('ASK_BLOCKING')) {
    ask(turn, [
      { id: 'db_auth', header: 'Auth', question: 'Which auth for the database?', isOther: false, isSecret: false,
        options: [{ label: 'IAM (Recommended)', description: 'Short-lived tokens' }, { label: 'Password', description: 'A stored secret' }] },
      { id: 'region', header: 'Region', question: 'Which region?', isOther: true, isSecret: false, options: null },
    ]);
  } else if (said.includes('ASK_EMPTY')) {
    ask(turn, [{ id: 'blank', header: '', question: '   ', options: [] }]);
  } else if (said.includes('ASK_ASYNC')) {
    const item = { type: 'agentMessage', id: 'call_' + randomUUID(), content: [], phase: 'final_answer', delivery: 'async',
      questions: [{ title: 'Ship today?', options: [{ label: 'Yes' }, { label: 'No' }] }] };
    emit({ method: 'item/started', params: { threadId: thread, turnId: turn.id, item: { ...item, questions: undefined } } });
    emit({ method: 'item/completed', params: { threadId: thread, turnId: turn.id, item } });
    emit({ method: 'turn/completed', params: { threadId: thread, turn: { ...turn, status: 'completed', error: null } } });
  } else {
    finish(turn, 'ok');
  }
}
