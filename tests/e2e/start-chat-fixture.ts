import {startBashScriptApi} from "./fixtures/bash-script-anthropic-api";
import { startFakeAnthropicApi } from "./fixtures/fake-anthropic-api";
const api = startFakeAnthropicApi({firstToken:"fixture-only-key",slowChunkDelayMs:["p5-chat","p8-schedules","basic-sessions","basic-chat"].includes(process.env.PPM_CONTRACT??"")?450:undefined});
const contract = process.env.PPM_CONTRACT ?? "";
const bashScript = ["p10-settings","p8-notification-producers","p10-vault","p8-vault-redaction","p8-assistant-persona","p8-permission-policy","p8-remembered-approvals","p9-design-mcp","p9-db-mcp","p8-spec-mcp","p8-settings-mcp","p7-http","p5-approval","p5-mcp","p5-stop","p8-tab-tools"].includes(contract) || contract.startsWith("p8-assistant-tools-") ? startBashScriptApi() : null;
const target = bashScript ?? api;
await Bun.write("/scratch/fixture-url", target.url);
// Expose only a boolean about the synthetic marker, never the staged prompt.
Bun.serve({hostname:"127.0.0.1", port:8295, fetch:(req) => {
  const path = new URL(req.url).pathname;
  if (path === "/requests" && bashScript) {
    return Response.json({ requests: bashScript.requests });
  }
  if (path === "/reset" && bashScript) {
    bashScript.requests.length = 0;
    return Response.json({ ok: true });
  }
  return Response.json({
    decisionTurns:api.prompts.filter(p=>p.includes('Decision on new-project/1 "Choose": B — blue')).length,
    // The text of each "tell the manager now" wake the synthetic API received, from its header to the end of the message.
    wakes:api.prompts.filter(p=>p.includes("PPM Tasks — You asked PPM to tell you now")).map(p=>p.slice(p.indexOf("PPM Tasks — You asked PPM to tell you now"))),
  rulesChecks:api.prompts.filter(p=>p.includes("Approved rules (JSON string):")).length,
  bgBlockedHits:api.prompts.filter(p=>p.includes("bg-blocked-marker")).length,
  attendedQuietHits:api.prompts.filter(p=>p.includes("attended-quiet-ok")).length,
  attendedSecretHits:api.prompts.filter(p=>p.includes("attended-secret-approved")).length,
    redacted:api.prompts.some(p=>p.includes("api_key=[REDACTED]")),
    leaked:api.prompts.some(p=>p.includes("fixture-secret-marker"))
  });
}});
