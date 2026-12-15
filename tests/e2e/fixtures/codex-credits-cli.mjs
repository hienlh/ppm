// Sanitized protocol fixture. No authentication or external network requests.
import { createInterface } from 'node:readline';
import { randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
if (process.argv.includes('--version')) { console.log('codex-cli 0.177.4-fixture'); process.exit(0); }
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const limit = () => ({ limitId: 'codex', planType: 'business', rateLimitReachedType: null, primary: { usedPercent: 2, windowDurationMins: 10080, resetsAt: Math.floor(Date.now()/1000)+604800 }, secondary: null, credits: { hasCredits: false, unlimited: false, balance: null } });
let thread;
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params = {} } = JSON.parse(line);
  if (id === undefined || !method) continue;
  let result = {};
  if (method === 'initialize') result = { userAgent: 'credits-fixture', platformFamily: 'windows', platformOs: 'windows' };
  if (method === 'thread/start' || method === 'thread/resume') {
    thread = params.threadId || randomUUID();
    if (method === 'thread/start') {
      const sessions=join(process.env.CODEX_HOME, 'sessions');
      mkdirSync(sessions,{recursive:true});
      writeFileSync(join(sessions,`rollout-fixture-${thread}.jsonl`),JSON.stringify({type:'session_meta',payload:{id:thread,cwd:params.cwd}})+'\n');
    }
    result = { thread: { id: thread, turns: [], cwd: params.cwd }, model: 'fixture', reasoningEffort: 'low' };
  }
  if (method === 'account/read') result = { account: { type: 'chatgpt', email: 'fixture@example.invalid', planType: 'business' }, requiresOpenaiAuth: false };
  if (method === 'account/rateLimits/read') result = { rateLimits: limit(), rateLimitsByLimitId: { codex: limit() }, ordinaryUsageAllowed: true };
  if (method === 'skills/list' || method === 'model/list') result = { data: [] };
  if (method === 'turn/start') result = { turn: { id: randomUUID(), status: 'inProgress', items: [] } };
  emit({ id, result });
  if (method === 'turn/start') {
    const fail = existsSync(join(process.env.PPM_MATRIX_OUTPUT, 'deplete'));
    emit({ method: 'turn/started', params: { threadId: thread, turn: result.turn } });
    emit({ method: 'account/rateLimits/updated', params: { rateLimits: fail ? { ...limit(), primary: { ...limit().primary, usedPercent: 100 }, rateLimitReachedType: 'workspace_member_credits_depleted' } : limit() } });
    if (!fail) emit({ method: 'item/agentMessage/delta', params: { threadId: thread, delta: 'Fixture success.' } });
    emit({ method: 'turn/completed', params: { threadId: thread, turn: { ...result.turn, status: fail ? 'failed' : 'completed', error: fail ? { message: 'Your workspace is out of credits.', codexErrorInfo: 'usageLimitExceeded' } : null } } });
  }
}
