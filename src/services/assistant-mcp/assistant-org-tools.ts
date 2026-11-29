import { textResult, type Json } from "../mcp-http-endpoint.ts";
import { ORG_OVERVIEW_TOOL } from "../../shared/assistant-org-tool-names.ts";
import type { OrgView } from "../../shared/org.ts";
import { buildOrgView, liveOrgViewEnv } from "../org/org-view.ts";
import { countMergedRuleLines } from "../org-rules/org-rules-entry.ts";
import { teamRows, type TeamRow } from "../assistant-telegram/assistant-telegram-team-list.ts";
import { teamDetail } from "../assistant-telegram/assistant-telegram-team-facts.ts";
import type { RouteRule } from "./assistant-route-rules.ts";
import type { AssistantToolDefinition, FamilyHandlers } from "./assistant-tool-family.ts";
import { clip, errorResult } from "./assistant-tool-output.ts";

/**
 * `org_overview`: the agent org chart as text, per project in chart order: who each agent is, what
 * state it is in, whom it reports to and its department. It reads PPM's own tables and calls no
 * route, so `ORG_ROUTES` is empty, and it only reads, so it never asks.
 *
 * What it says about a project follows that project's Telegram detail setting, because the
 * Assistant relays what it reads to the user's phone: a project set to "title" shows only an agent's
 * name, state and place in the chart — never a chat title, a task or a schedule — exactly as `/team`
 * does. The setting is applied in every turn, not only the ones that came from Telegram, since the
 * model's answer is what travels.
 */
export const ORG_ROUTES: readonly RouteRule[] = [];

/** Characters of text one answer holds; the rest says it was cut. */
const MAX_OVERVIEW_CHARS = 30_000;
const TITLE_MAX = 80;

const STATE_WORD = { working: "working", needs: "waiting for the user", idle: "idle" } as const;

export interface OrgOverviewDeps {
  view(project: string | undefined): Promise<OrgView>;
  /** "title" or "full": how much of a project's detail may reach a phone. */
  detail(projectPath: string): "title" | "full";
  ruleLines(sessionId: string): number;
}

export const liveOrgOverviewDeps: OrgOverviewDeps = {
  view: async (project) => buildOrgView(await liveOrgViewEnv(), project ? { project } : undefined),
  detail: teamDetail,
  ruleLines: countMergedRuleLines,
};

/** Text one line long, however the AI or the user wrote it. */
const flat = (text: string, max: number): string => {
  const one = text.replace(/\s+/g, " ").trim();
  return one.length > max ? `${one.slice(0, max - 1)}…` : one;
};

function rowLines(row: TeamRow, n: number, full: boolean, rules: number): string[] {
  const indent = row.depth > 0 ? `${"  ".repeat(row.depth - 1)}└ ` : "";
  const head = [`${indent}${n}. ${flat(row.role, TITLE_MAX)}`, STATE_WORD[row.state], `session ${row.sessionId}`];
  const lines = [head.join(" · ")];
  const pad = " ".repeat(indent.length + String(n).length + 2);
  const facts = [`reports to ${flat(row.reportsTo, TITLE_MAX)}`];
  if (row.departmentName) facts.push(`department ${flat(row.departmentName, TITLE_MAX)}`);
  facts.push(`${rules} rule line${rules === 1 ? "" : "s"}`);
  if (row.childChats > 0) facts.push(`${row.childChats} chat${row.childChats === 1 ? "" : "s"} it started`);
  lines.push(`${pad}${facts.join(" · ")}`);
  if (full) {
    const detail: string[] = [];
    if (row.chatTitle) detail.push(`chat "${flat(row.chatTitle, TITLE_MAX)}"`);
    detail.push(row.currentTask ? `working on ${flat(row.currentTask.ref, 40)} ${flat(row.currentTask.title, 120)}` : "no task right now");
    detail.push(`${row.schedules} schedule${row.schedules === 1 ? "" : "s"}`);
    lines.push(`${pad}${detail.join(" · ")}`);
  }
  return lines;
}

/** The chart as text; `project` limits it to one registered project. */
export async function orgOverview(args: Record<string, unknown>, deps: OrgOverviewDeps = liveOrgOverviewDeps): Promise<Json> {
  if (args.project !== undefined && (typeof args.project !== "string" || !args.project.trim())) return errorResult("`project` must be a registered project's name.");
  const project = typeof args.project === "string" ? args.project.trim() : undefined;
  const view = await deps.view(project);
  if (!view.enabled) return errorResult("The agent org chart is turned off.");
  const shown = view.projects.filter((p) => p.manager || p.members.some((m) => m.archivedAt === null));
  if (project && view.projects.length === 0) return errorResult(`No project named "${project.slice(0, 100)}" has a team.`);
  if (shown.length === 0) return textResult("The agent org chart has no agents yet: no project has a manager chat or an agent.");

  const out: string[] = [`Agent org chart. Root: PPM Assistant${view.assistant.sessionId ? ` (session ${view.assistant.sessionId})` : ""}.`];
  for (const p of shown) {
    const full = deps.detail(p.path) === "full";
    out.push("", `Project ${flat(p.name, TITLE_MAX)}${full ? "" : " (Telegram detail is \"title\": names and states only)"}`);
    const departments = p.departments.map((d) => flat(d.name, TITLE_MAX));
    if (departments.length > 0) out.push(`Departments: ${departments.join(", ")}`);
    const rows = teamRows({ ...view, projects: [p] }, p.name);
    rows.forEach((row, i) => out.push(...rowLines(row, i + 1, full, deps.ruleLines(row.sessionId))));
    const archived = p.members.filter((m) => m.archivedAt !== null).length;
    if (archived > 0) out.push(`(${archived} archived agent${archived === 1 ? "" : "s"} not listed)`);
  }
  return textResult(clip(out.join("\n"), MAX_OVERVIEW_CHARS));
}

export const ORG_TOOL_DEFINITIONS: readonly AssistantToolDefinition[] = [
  {
    name: ORG_OVERVIEW_TOOL,
    title: "Show the agent team",
    description: "The agent org chart as text, per project in chart order: each agent's title, state (working, waiting for the "
      + "user, idle), session id, whom it reports to, its department, how many rule lines apply to it and how many chats it "
      + "started, and — for a project whose Telegram detail is \"full\" — its chat, current task and schedules. A project "
      + "whose Telegram detail is \"title\" shows names and states only. Use the session ids with org_member_update (to "
      + "change an agent, which asks the user on a card) and the chat tools. Only while the agent org chart is on. Asks nothing.",
    inputSchema: {
      type: "object",
      properties: { project: { type: "string", description: "Only this registered project, as projects_list gives it." } },
      required: [],
      additionalProperties: false,
    },
    annotations: { readOnlyHint: true, openWorldHint: false },
  },
];

export const ORG_TOOL_HANDLERS: FamilyHandlers = {
  [ORG_OVERVIEW_TOOL]: async (_ctx, args) => {
    try {
      return await orgOverview(args);
    } catch (e) {
      return errorResult(`The tool failed: ${(e as Error).message}.`);
    }
  },
};
