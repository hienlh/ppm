/**
 * The header line of the agent org chart's tools, read from the call's arguments and from what
 * they answer (`collab-org-tools.ts`, `assistant-org-tools.ts`): `org_rules_propose`,
 * `org_member_update` and the PPM Assistant's `org_overview`.
 *
 * Everything comes from an AI or from a tool's output, so every field is checked; a plain-text
 * refusal (which is how the tools say no) has no JSON in it and gives a line from the input alone.
 */
import {
  isObj, joinParts, jsonAnswer, labelFor, oneLine, plural, posInt, str, type PpmToolContext, type PpmToolSummary,
} from "./ppm-tool-summary-types";

const SCOPE_WORDS: Record<string, string> = {
  project: "project rules", dept: "department rules", reports: "rules for its reports", self: "its own rules",
};

/** A scope as the AI asked for it, in words. */
function scopeWords(v: unknown): string | undefined {
  const scope = str(v);
  return scope ? SCOPE_WORDS[scope] ?? oneLine(scope, 20) : undefined;
}

function propose(ctx: PpmToolContext): PpmToolSummary {
  const answer = jsonAnswer(ctx.text);
  const layer = str(answer?.layer);
  const where = layer ? oneLine(layer, 40) : scopeWords(ctx.args.scope);
  if (answer?.applied === true) {
    const lines = posInt(answer.lines);
    return { label: "Added rules", detail: where, badge: lines ? plural(lines, "line") : undefined };
  }
  if (answer?.held === true) return { label: "Proposed a rule change", detail: where, badge: "waits for the user" };
  if (answer && answer.applied === false) return { label: "Proposed rules", detail: where, badge: "no change" };
  return { label: labelFor(ctx, "Propose rules", "Proposed rules"), detail: where };
}

const FIELDS = new Set(["Title", "Icon", "Reports to", "Department"]);

function memberUpdate(ctx: PpmToolContext): PpmToolSummary {
  // Read on an error too: a refused or stale card answers `{ done: false, outcome }` as an error.
  const answer = jsonAnswer(ctx.text);
  const agent = isObj(answer?.agent) ? answer.agent : null;
  const sessionId = str(agent?.session) ?? str(ctx.args.session);
  const session = sessionId ? { sessionId } : undefined;
  if (answer?.updated === true && agent) {
    const changed = Array.isArray(agent.changed) ? agent.changed.filter((c): c is string => typeof c === "string" && FIELDS.has(c)) : [];
    return {
      label: "Changed agent",
      detail: joinParts(str(agent.title) && `“${oneLine(str(agent.title)!, 50)}”`, changed.length ? changed.join(", ").toLowerCase() : undefined),
      ...(session ? { session } : {}),
    };
  }
  const outcome = answer?.done === false ? str(answer.outcome) : undefined;
  const asked = ["title", "icon", "superior", "department"].filter((k) => ctx.args[k] !== undefined);
  return {
    label: labelFor(ctx, "Change agent", "Changed agent"),
    detail: joinParts(str(ctx.args.title) && `“${oneLine(str(ctx.args.title)!, 50)}”`, asked.length ? asked.join(", ") : undefined),
    badge: outcome && oneLine(outcome.replace(/_/g, " "), 20),
    ...(session ? { session } : {}),
  };
}

/** One agent line of the overview: `<n>. <title> · <state> · session <id>`. */
const AGENT_LINE = /^\s*(?:└ )?\d+\. .+ · session \S+/;

function overview(ctx: PpmToolContext): PpmToolSummary {
  const project = str(ctx.args.project);
  if (!ctx.ok) return { label: "Show agent team", detail: project && oneLine(project, 40) };
  const agents = ctx.text.split("\n").filter((l) => AGENT_LINE.test(l)).length;
  const none = /has no agents yet/.test(ctx.text);
  return {
    label: "Showed agent team",
    detail: project && oneLine(project, 40),
    badge: agents || none ? plural(agents, "agent") : undefined,
  };
}

export function orgToolSummary(ctx: PpmToolContext): PpmToolSummary | null {
  switch (ctx.tool) {
    case "org_rules_propose": return propose(ctx);
    case "org_member_update": return memberUpdate(ctx);
    case "org_overview": return overview(ctx);
    default: return null;
  }
}
