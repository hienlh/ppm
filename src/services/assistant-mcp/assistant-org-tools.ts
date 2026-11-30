import { textResult, type Json } from "../mcp-http-endpoint.ts";
import { ORG_OVERVIEW_TOOL } from "../../shared/assistant-org-tool-names.ts";
import type { OrgView } from "../../shared/org.ts";
import { buildOrgView, liveOrgViewEnv } from "../org/org-view.ts";
import { countMergedRuleLines } from "../org-rules/org-rules-entry.ts";
import { teamRows, type TeamRow } from "../assistant-telegram/assistant-telegram-team-list.ts";
import { teamDetail } from "../assistant-telegram/assistant-telegram-team-facts.ts";
import { canSendTo } from "../assistant-telegram/assistant-telegram-access.ts";
import { telegramChatsBoundTo } from "../assistant-hub/assistant-hub-db.ts";
import { chatControl } from "../chat-control/chat-control.ts";
import { createLogger } from "../logger.ts";
import type { RouteRule } from "./assistant-route-rules.ts";
import type { AssistantToolDefinition, FamilyHandlers } from "./assistant-tool-family.ts";
import { clip, errorResult } from "./assistant-tool-output.ts";

/**
 * `org_overview`: the agent org chart as text, per project in chart order: who each agent is, what
 * state it is in, whom it reports to and its department. It reads PPM's own tables and calls no
 * route, so `ORG_ROUTES` is empty, and it only reads, so it never asks.
 *
 * What it says about a project follows that project's Telegram detail setting only when the
 * answer is going to Telegram (`answersOnTelegram`): then a project set to "title" shows only an
 * agent's name, state and place in the chart — never a chat title, a task or a schedule — exactly as
 * `/team` does. A turn whose answer stays in PPM sees everything.
 *
 * Where the answer goes is not where the turn came from: the Telegram bridge mirrors every answer of
 * the Assistant session it is bound to, a turn typed in PPM included. So the answer goes to Telegram
 * when the session is bound to a connected Telegram chat, or when the turn itself came from Telegram.
 * When that cannot be read, the details stay hidden.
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
  /** Whether this Assistant session's answer reaches Telegram; true when that cannot be told. */
  answersOnTelegram(sessionId: string | null): boolean;
}

const log = createLogger("assistant-org");

/**
 * Whether the answer of `sessionId`'s turn reaches a Telegram chat: the session is bound to one that
 * is connected (the bridge mirrors every answer of a bound session), or the turn came from Telegram.
 */
export function liveAnswersOnTelegram(sessionId: string | null): boolean {
  if (!sessionId) return true;
  try {
    if (telegramChatsBoundTo(sessionId).some(canSendTo)) return true;
    return chatControl()?.liveState(sessionId)?.turnOrigin === "telegram";
  } catch (e) {
    log.warn(`org_overview: could not tell whether ${sessionId} answers on Telegram, so title projects stay hidden: ${(e as Error).message}`);
    return true;
  }
}

export const liveOrgOverviewDeps: OrgOverviewDeps = {
  view: async (project) => buildOrgView(await liveOrgViewEnv(), project ? { project } : undefined),
  detail: teamDetail,
  ruleLines: countMergedRuleLines,
  answersOnTelegram: liveAnswersOnTelegram,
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

/** The chart as text; `project` limits it to one registered project. `sessionId` is the Assistant session asking. */
export async function orgOverview(args: Record<string, unknown>, deps: OrgOverviewDeps = liveOrgOverviewDeps, sessionId: string | null = null): Promise<Json> {
  if (args.project !== undefined && (typeof args.project !== "string" || !args.project.trim())) return errorResult("`project` must be a registered project's name.");
  const project = typeof args.project === "string" ? args.project.trim() : undefined;
  const view = await deps.view(project);
  if (!view.enabled) return errorResult("The agent org chart is turned off.");
  const shown = view.projects.filter((p) => p.manager || p.members.some((m) => m.archivedAt === null));
  if (project && view.projects.length === 0) return errorResult(`No project named "${project.slice(0, 100)}" has a team.`);
  if (shown.length === 0) return textResult("The agent org chart has no agents yet: no project has a manager chat or an agent.");

  const out: string[] = [`Agent org chart. Root: PPM Assistant${view.assistant.sessionId ? ` (session ${view.assistant.sessionId})` : ""}.`];
  // Asked once: what Telegram may see only matters when the answer goes there.
  const onTelegram = deps.answersOnTelegram(sessionId);
  for (const p of shown) {
    const full = !onTelegram || deps.detail(p.path) === "full";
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
      + "whose Telegram detail is \"title\" shows names and states only while your answer goes to Telegram (this session is "
      + "connected to a Telegram chat, or the user wrote from there); in PPM alone everything shows. Use the session ids with "
      + "org_member_update (to change an agent; it applies at once and the user is told) and the chat tools. Only while the "
      + "agent org chart is on. Asks nothing.",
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
  [ORG_OVERVIEW_TOOL]: async (ctx, args) => {
    try {
      return await orgOverview(args, liveOrgOverviewDeps, ctx.sessionId);
    } catch (e) {
      return errorResult(`The tool failed: ${(e as Error).message}.`);
    }
  },
};
