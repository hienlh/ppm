import { callText, mcpParts, type SmartCall } from "./smart-call.ts";
import { shellHardLimits } from "./hard-limit-shell.ts";
import { SECRET_PATH, type HardLimitHit } from "./hard-limit-types.ts";

/**
 * The hard limits one call hits (`hard-limit-types.ts`), from fixed rules and what the project
 * declares about its production (keywords, hosts). The judge may add one it recognises; nothing
 * removes one found here. PPM's own MCP servers are left out: their tools that act carry cards of
 * their own (a database change, the vault, a session's message), and none sends to people.
 */

export interface ProductionMarkers {
  /** Words that mean production in this project (`prod`, `live`, a customer's name). */
  keywords: readonly string[];
  /** Hosts of production (`db.example.com`, `api.example.com`). */
  hosts: readonly string[];
}

export interface HardLimitContext {
  projectRoot?: string;
  cwd?: string;
  production?: ProductionMarkers;
}

const PPM_SERVER = /^ppm[-_]/i;
const MESSAGE_SERVICE = /slack|telegram|discord|gmail|mail|outlook|email|whatsapp|teams|twilio|sms|zalo|messenger|intercom|zendesk|linear|jira|github|gitlab|notion|confluence|calendar/i;
const MESSAGE_VERB = /send|post|reply|comment|message|chat_post|forward|invite|notify|publish|share|create_issue|add_comment/i;
const DESTRUCTIVE_VERB = /delete|drop|destroy|purge|truncate|wipe|remove_branch|delete_branch|delete_repo/i;
const MONEY_VERB = /pay|purchase|buy|checkout|charge|invoice|refund|payout|transfer_funds|subscribe|place_order|create_order/i;
const SECRET_VERB = /secret|password|credential|api_key|token/i;

const escapeRe = (s: string): string => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** Whether `text` names one of the project's production keywords (as a word) or hosts. */
export function namesProduction(text: string, markers: ProductionMarkers | undefined): string | null {
  if (!markers) return null;
  for (const host of markers.hosts) {
    const h = host.trim();
    if (h && text.toLowerCase().includes(h.toLowerCase())) return h;
  }
  for (const word of markers.keywords) {
    const w = word.trim();
    if (w && new RegExp(`(^|[^A-Za-z0-9])${escapeRe(w)}($|[^A-Za-z0-9])`, "i").test(text)) return w;
  }
  return null;
}

function toolHardLimits(tool: string, input: Record<string, unknown>): HardLimitHit[] {
  const hits: HardLimitHit[] = [];
  const mcp = mcpParts(tool);
  if (mcp && !PPM_SERVER.test(mcp.server)) {
    const name = mcp.name;
    if ((MESSAGE_SERVICE.test(mcp.server) || MESSAGE_SERVICE.test(name)) && MESSAGE_VERB.test(name) && !/draft/i.test(name)) {
      hits.push({ category: "message", reason: `${mcp.server} ${name} sends to other people` });
    }
    if (DESTRUCTIVE_VERB.test(name)) hits.push({ category: "destructive", reason: `${name} deletes data` });
    if (MONEY_VERB.test(name)) hits.push({ category: "money", reason: `${name} spends money` });
    if (SECRET_VERB.test(name) && /get|read|reveal|show|list|fetch/i.test(name)) hits.push({ category: "secrets", reason: `${name} reads secrets` });
  }
  // Read, Grep, Glob and friends pointed at a credential file.
  const paths = ["file_path", "path", "pattern", "glob", "notebook_path"].map((k) => input[k]).filter((v): v is string => typeof v === "string");
  if (!PPM_SERVER.test(mcp?.server ?? "") && paths.some((p) => SECRET_PATH.test(` ${p} `))) {
    hits.push({ category: "secrets", reason: "it reads a file that holds secrets" });
  }
  return hits;
}

/** Every hard limit the call hits, one per category, in a stable order. */
export function hardLimitsOf(call: SmartCall, ctx: HardLimitContext = {}): HardLimitHit[] {
  const hits = call.kind === "shell"
    ? shellHardLimits(call.command, { projectRoot: ctx.projectRoot, cwd: call.cwd ?? ctx.cwd })
    : call.kind === "tool" ? toolHardLimits(call.tool, call.input) : [];
  const prod = call.kind === "tool" && PPM_SERVER.test(mcpParts(call.tool)?.server ?? "") ? null : namesProduction(callText(call), ctx.production);
  if (prod && !hits.some((h) => h.category === "production")) hits.push({ category: "production", reason: `it names production (${prod})` });
  const order = ["message", "production", "destructive", "money", "secrets"];
  const seen = new Set<string>();
  return hits.filter((h) => (seen.has(h.category) ? false : (seen.add(h.category), true)))
    .sort((a, b) => order.indexOf(a.category) - order.indexOf(b.category));
}
