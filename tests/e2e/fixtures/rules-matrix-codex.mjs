// Deterministic Codex app-server boundary for real create_session starting-rules regression.
import { createInterface } from 'node:readline';
import { randomUUID } from 'node:crypto';
if (process.argv.includes('--version')) { console.log('codex-cli matrix-fixture'); process.exit(0); }
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
let thread;
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params = {} } = JSON.parse(line);
  if (id === undefined || !method) continue;
  let result = {};
  if (method === 'initialize') result = { userAgent: 'matrix', platformFamily: 'windows', platformOs: 'windows' };
  if (method === 'thread/start' || method === 'thread/resume') {
    thread = params.threadId || randomUUID();
    result = { thread: { id: thread, turns: [], cwd: params.cwd }, model: 'matrix', reasoningEffort: 'low' };
  }
  if (method === 'turn/start') result = { turn: { id: randomUUID(), status: 'inProgress', items: [] } };
  if (method === 'account/read') result = { account: { type: 'apiKey' }, requiresOpenaiAuth: false };
  if (method === 'skills/list') result = { data: [] };
  emit({ id, result });
  if (method === 'turn/start') {
    emit({ method: 'turn/started', params: { threadId: thread, turn: result.turn } });
    emit({ method: 'turn/completed', params: { threadId: thread, turn: { ...result.turn, status: 'completed', error: null } } });
  }
}
