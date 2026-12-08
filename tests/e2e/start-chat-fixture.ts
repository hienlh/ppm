import {startBashScriptApi} from "./fixtures/bash-script-anthropic-api";
import { startFakeAnthropicApi } from "./fixtures/fake-anthropic-api";
const api = startFakeAnthropicApi({firstToken:"fixture-only-key",slowChunkDelayMs:["p5-chat","p8-schedules","basic-sessions","basic-chat","basic-chat-ws-fields"].includes(process.env.PPM_CONTRACT??"")?450:undefined,keepBodies:process.env.PPM_CONTRACT==="basic-chat-ws-fields"});
const contract = process.env.PPM_CONTRACT ?? "";
const bashScript = ["p10-settings","p8-notification-producers","p8-gate-e2e","p10-vault","p8-vault-redaction","p8-assistant-persona","p8-permission-policy","p8-allowed-tools","p8-remembered-approvals","p8-ppm-task-tools","p9-design-mcp","p9-db-mcp","p8-spec-mcp","p8-settings-mcp","p7-http","p5-approval","p5-mcp","p5-stop","p8-tab-tools","p8-tab-terminal","p8-telegram-cards","p8-telegram-cards-rest","p8-telegram-notices","p8-telegram-path-links","p8-telegram-bonus","basic-chat-ws-answers"].includes(contract) || contract.startsWith("p8-assistant-tools-") || contract.startsWith("p15-assistant-delta-") ? startBashScriptApi() : null;
const target = bashScript ?? api;
await Bun.write("/scratch/fixture-url", target.url);
// Expose only a boolean about the synthetic marker, never the staged prompt.
Bun.serve({hostname:"127.0.0.1", port:8295, async fetch(req) {
  const path = new URL(req.url).pathname;
  if (path === "/requests" && bashScript) {
    return Response.json({ requests: bashScript.requests });
  }
  if (path === "/prompts" && bashScript) {
    return Response.json({ prompts: bashScript.prompts });
  }
  if (path === "/next-reply" && req.method === "POST" && bashScript) {
    const body = await req.json();
    bashScript.nextReplies.push({ ...(body.match ? { match: String(body.match) } : {}), text: String(body.text ?? "") });
    return Response.json({ ok: true });
  }
  if (path === "/script-rule" && req.method === "POST" && bashScript) {
    const body = await req.json();
    bashScript.scriptRules.push({ match: String(body.match ?? ""), script: String(body.script ?? "") });
    return Response.json({ ok: true });
  }
  if (path === "/reset" && bashScript) {
    bashScript.requests.length = 0;
    bashScript.prompts.length = 0;
    bashScript.nextReplies.length = 0;
    bashScript.scriptRules.length = 0;
    return Response.json({ ok: true });
  }
  // What the model was asked, for basic-chat-ws-fields: read, then cleared with ?clear=1.
  if (path === "/bodies" && !bashScript) {
    const out = Response.json({ bodies: api.bodies });
    if (new URL(req.url).searchParams.get("clear") === "1") api.bodies.length = 0;
    return out;
  }
  const seenPrompts = bashScript?.prompts ?? api.prompts;
  return Response.json({
    decisionTurns:seenPrompts.filter(p=>p.includes('Decision on new-project/1 "Choose": B — blue')).length,
    // The text of each "tell the manager now" wake the synthetic API received, from its header to the end of the message.
    wakes:seenPrompts.filter(p=>p.includes("PPM Tasks — You asked PPM to tell you now")).map(p=>p.slice(p.indexOf("PPM Tasks — You asked PPM to tell you now"))),
  rulesChecks:api.prompts.filter(p=>p.includes("Approved rules (JSON string):")).length,
  bgBlockedHits:api.prompts.filter(p=>p.includes("bg-blocked-marker")).length,
  attendedQuietHits:api.prompts.filter(p=>p.includes("attended-quiet-ok")).length,
  attendedSecretHits:api.prompts.filter(p=>p.includes("attended-secret-approved")).length,
    redacted:api.prompts.some(p=>p.includes("api_key=[REDACTED]")),
    leaked:api.prompts.some(p=>p.includes("fixture-secret-marker"))
  });
}});
