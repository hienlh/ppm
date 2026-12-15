// Real session-scoped MCP entry; replace only the external Claude model.
import { createInterface } from 'node:readline';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
const args = process.argv.slice(2);
if (args.includes('--version')) { console.log('2.1.0 (matrix fixture)'); process.exit(0); }
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const servers = {};
let promptHook;
const pendingHooks = new Map();
let running = false;
for (let i = 0; i < args.length; i++) if (args[i] === '--mcp-config') {
  const raw = args[++i];
  Object.assign(servers, JSON.parse(raw.startsWith('{') ? raw : readFileSync(raw, 'utf8')).mcpServers);
}
async function handleFrame(frame) {
  if (frame.type === 'control_request') {
    promptHook = frame.request?.hooks?.UserPromptSubmit?.[0]?.hookCallbackIds?.[0] ?? promptHook;
    emit({ type: 'control_response', response: { subtype: 'success', request_id: frame.request_id, response: {} } });
  } else if (frame.type === 'control_response') {
    const done = pendingHooks.get(frame.response?.request_id);
    pendingHooks.delete(frame.response?.request_id);
    done?.();
  } else if (frame.type === 'user') {
    // prompt_turn_binder.rs:4-9: a push into an active turn does not open a new prompt/turn.
    if (running) return;
    running = true;
    try {
    const content = frame.message?.content;
    const text = typeof content === 'string' ? content : (content ?? []).map(p => p.text ?? '').join('\n');
    const match = /MATRIX_SESSION_TOOL ([A-Za-z0-9+/=]+)/.exec(text);
    const sid = frame.session_id || args[args.indexOf('--session-id') + 1];
    emit({ type: 'system', subtype: 'init', session_id: sid, tools: [], mcp_servers: [] });
    if (!promptHook) throw Error('Fixture requires the real UserPromptSubmit callback');
    const requestId = randomUUID();
    await new Promise(resolve => {
      pendingHooks.set(requestId, resolve);
      emit({type:'control_request',request_id:requestId,request:{subtype:'hook_callback',callback_id:promptHook,
        input:{hook_event_name:'UserPromptSubmit',session_id:sid,prompt_id:randomUUID(),prompt:text,cwd:process.cwd(),transcript_path:''}}});
    });
    if (!match) {
      emit({ type: 'result', subtype: 'success', session_id: sid, is_error: false, result: 'Scratch child completed', num_turns: 1 });
      return;
    }
    let result;
    try {
      const access = servers['ppm-sessions'];
      if (!access) throw Error('No session MCP access configured');
      const params = JSON.parse(Buffer.from(match[1], 'base64').toString());
      writeFileSync(join(process.env.PPM_MATRIX_OUTPUT, 'entry-ready'), 'ready');
      const until = Date.now() + 15000;
      while (!existsSync(join(process.env.PPM_MATRIX_OUTPUT, 'entry-go'))) {
        if (Date.now() > until) throw Error('Fixture setup handshake timed out');
        await new Promise(resolve => setTimeout(resolve, 50));
      }
      const response = await fetch(access.url, { method: 'POST', headers: { ...access.headers, 'Content-Type': 'application/json' },
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params }) });
      result = await response.json();
    } catch (error) { result = { error: { message: error.message } }; }
    // Tool result has no MCP credentials. Never persist or print access config.
    writeFileSync(join(process.env.PPM_MATRIX_OUTPUT, 'entry-result.json'), JSON.stringify(result));
    emit({ type: 'result', subtype: 'success', session_id: sid, is_error: false, result: 'Matrix session tool completed', num_turns: 1 });
    } finally { running = false; }
  }
}
// Keep reading control replies and pushes while a turn awaits its hook/tool.
createInterface({ input: process.stdin }).on('line', line => {
  void handleFrame(JSON.parse(line)).catch(() => { console.error('Session fixture protocol failed'); process.exitCode = 1; });
});
