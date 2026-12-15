// Deterministic provider boundary. PPM still mints MCP access, runs rules_change_decide,
// presents the approval, and applies the real rules write. No external model or credentials.
import { createInterface } from 'node:readline';
import { readFileSync } from 'node:fs';
const args = process.argv.slice(2);
if (args.includes('--version')) { console.log('2.1.0 (matrix fixture)'); process.exit(0); }
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
let sid = args[args.indexOf('--session-id') + 1] || 'matrix-fixture';
function mcpAccess() {
  for (let i = 0; i < args.length; i++) {
    if (args[i] !== '--mcp-config') continue;
    const raw = args[i + 1];
    const cfg = JSON.parse(raw.startsWith('{') ? raw : readFileSync(raw, 'utf8'));
    if (cfg.mcpServers?.['ppm-assistant']) return cfg.mcpServers['ppm-assistant'];
  }
  throw Error('Fixture received no Assistant MCP access');
}
// SDK host removes its temporary MCP config after initialize; the CLI reads it at startup.
const access = mcpAccess();
for await (const line of createInterface({ input: process.stdin })) {
  const frame = JSON.parse(line);
  if (frame.type === 'control_request') {
    emit({ type: 'control_response', response: { subtype: 'success', request_id: frame.request_id, response: {} } });
  } else if (frame.type === 'user') {
    const content = frame.message?.content;
    const text = typeof content === 'string' ? content : (content ?? []).map(p => p.text ?? '').join('\n');
    const match = /MATRIX_DECIDE ([a-f0-9-]+) (approve|revert)/.exec(text);
    const proposal = /MATRIX_PROPOSE (global|project)/.exec(text);
    if (!match && !proposal) continue;
    sid = frame.session_id || sid;
    emit({ type: 'system', subtype: 'init', session_id: sid, tools: [], mcp_servers: [] });
    try {
      const response = await fetch(access.url, { method: 'POST', headers: { ...access.headers, 'Content-Type': 'application/json' },
        body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: proposal
          ? { name: 'manager_rules_propose', arguments: { scope: proposal[1], project: 'matrix', text: '- Matrix proposed rule', reason: 'Matrix Assistant proposal', mode: 'append' } }
          : { name: 'rules_change_decide', arguments: { card: match[1], decision: match[2] } } }) });
      const result = await response.json();
      const resultText = JSON.stringify(result);
      emit({ type: 'assistant', session_id: sid, message: { id: 'matrix-result', role: 'assistant', content: [{ type: 'text', text: resultText }] } });
      emit({ type: 'result', subtype: 'success', session_id: sid, is_error: false, result: resultText, num_turns: 1 });
    } catch (error) {
      emit({ type: 'result', subtype: 'error_during_execution', session_id: sid, is_error: true, errors: [error.message], num_turns: 1 });
    }
  }
}
