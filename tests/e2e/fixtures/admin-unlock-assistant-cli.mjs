// Deterministic model boundary for the admin-unlock Assistant run: real PPM MCP access and approval, no model
// credentials. `ADMINUNLOCK_GET` reads the setting; `ADMINUNLOCK_SET <passkey|tailscale-device>` asks to change it.
import { createInterface } from 'node:readline';
import { appendFileSync, readFileSync } from 'node:fs';
const args = process.argv.slice(2);
if (args.includes('--version')) { console.log('2.1.0 (scratch fixture)'); process.exit(0); }
const emit = (v) => process.stdout.write(JSON.stringify(v) + '\n');
let access;
for (let i = 0; i < args.length; i++) if (args[i] === '--mcp-config') {
  const raw = args[i + 1], cfg = JSON.parse(raw.startsWith('{') ? raw : readFileSync(raw, 'utf8'));
  access ??= cfg.mcpServers?.['ppm-assistant'];
}
if (!access) throw Error('No Assistant MCP access');
const call = async (id, name, args) => {
  const r = await fetch(access.url, { method: 'POST', headers: { ...access.headers, 'Content-Type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id, method: 'tools/call', params: { name, arguments: args } }) });
  return r.json();
};
for await (const line of createInterface({ input: process.stdin })) {
  const f = JSON.parse(line);
  if (f.type === 'control_request') emit({ type: 'control_response', response: { subtype: 'success', request_id: f.request_id, response: {} } });
  else if (f.type === 'user') {
    const c = f.message?.content, text = typeof c === 'string' ? c : (c ?? []).map((p) => p.text ?? '').join('\n');
    const get = /ADMINUNLOCK_GET/.test(text);
    const set = /ADMINUNLOCK_SET (passkey|tailscale-device)/.exec(text);
    if (!get && !set) continue;
    const sid = f.session_id || args[args.indexOf('--session-id') + 1];
    emit({ type: 'system', subtype: 'init', session_id: sid, tools: [], mcp_servers: [] });
    try {
      const reply = get ? await call(0, 'remote_desktop_admin_unlock_get', {}) : await call(1, 'remote_desktop_admin_unlock_set', { mode: set[1] });
      const result = JSON.stringify(reply);
      if (process.env.ADMIN_UNLOCK_ANSWERS) appendFileSync(process.env.ADMIN_UNLOCK_ANSWERS, result + '\n');
      emit({ type: 'assistant', session_id: sid, message: { id: 'admin-unlock-result', role: 'assistant', content: [{ type: 'text', text: result }] } });
      emit({ type: 'result', subtype: 'success', session_id: sid, is_error: false, result, num_turns: 1 });
    } catch (e) { emit({ type: 'result', subtype: 'error_during_execution', session_id: sid, is_error: true, errors: [e.message], num_turns: 1 }); }
  }
}
