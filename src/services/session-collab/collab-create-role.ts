import { cleanOrgLabel, isOrgIcon, ORG_DEFAULT_ICON, ORG_ICONS, ORG_TITLE_MAX } from "../../shared/org.ts";
import { ORG_OFF_MESSAGE, ORG_ROLE_RULES_MAX_BYTES } from "../../shared/org-tools.ts";
import { OrgError } from "../org/org-checks.ts";
import { projectKey as keyOfPath } from "../project-name-for-path.ts";
import { orgChangeEvents, type OrgFieldChange } from "../org/org-change-events.ts";
import type { CollabCaller, CollabEnv } from "./collab-context.ts";

/**
 * `create_session`'s `role`: the new chat is an agent (a lasting role in the project's team), not a
 * one-off helper. The user chose not to be asked: the agent and the rules it starts with are made
 * at once, whatever Settings say about creating chats, and the user is told after on a note card
 * (in PPM and on Telegram) that names the chat that did it and states the whole role — title,
 * department, whom it reports to, what it runs on and its first rules (`announceAgentCreated`).
 *
 * The caller becomes the new agent's superior (an agent, or the project's manager; `orgService`
 * refuses any other chat). The PPM Assistant names the project and leaves the superior open, which
 * reads as the project's manager, else the Assistant. Everything is checked before anything is
 * asked, so a role the chart would refuse never reaches a card.
 */

export interface RolePlan {
  title: string;
  icon: string;
  departmentId: string | null;
  departmentName: string | null;
  /** The rules the agent starts with in its own layer. */
  rules: string | null;
  /** The explicit superior: the calling chat; null for the Assistant's creates. */
  superiorSessionId: string | null;
  createdBy: { kind: "session" | "assistant"; sessionId: string };
  /** Whom the chart will show it reporting to, in words. */
  reportsTo: string;
  /** Who made it, as a rules history row names an AI: `manager`, `agent` or `assistant`. */
  actor: string;
  /** The creating chat, in words, for the note the user gets. */
  byChat: string;
}

const ROLE_KEYS = new Set(["title", "icon", "department", "rules"]);

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);

/** The role a create asked for, checked against the chart, or why it cannot be (written for the AI). */
export function parseRole(env: CollabEnv, caller: CollabCaller, project: { name: string; path: string }, raw: unknown): RolePlan | string {
  const org = env.org;
  if (!org || !org.enabled()) return ORG_OFF_MESSAGE;
  if (!isObj(raw)) return "`role` must be an object: { title, icon?, department?, rules? }.";
  const extra = Object.keys(raw).filter((k) => !ROLE_KEYS.has(k));
  if (extra.length > 0) return `\`role\` has no field ${extra.slice(0, 3).map((k) => `"${k.slice(0, 40)}"`).join(", ")}; it takes title, icon, department and rules.`;
  const title = cleanOrgLabel(raw.title, ORG_TITLE_MAX);
  if (!title) return `\`role.title\` is required: the agent's job in a few words, one line of at most ${ORG_TITLE_MAX} characters ("Mail manager").`;
  if (raw.icon !== undefined && !isOrgIcon(raw.icon)) return `\`role.icon\` must be one of: ${ORG_ICONS.join(", ")}.`;
  const icon: string = isOrgIcon(raw.icon) ? raw.icon : ORG_DEFAULT_ICON;

  let departmentId: string | null = null;
  let departmentName: string | null = null;
  if (raw.department !== undefined) {
    if (typeof raw.department !== "string" || !raw.department.trim()) return "`role.department` must be the name of one of the project's departments.";
    const wanted = raw.department.trim().toLowerCase();
    const departments = org.departments(keyOfPath(project.path));
    const found = departments.find((d) => d.name.toLowerCase() === wanted);
    if (!found) {
      return departments.length > 0
        ? `${project.name} has no department "${raw.department.trim().slice(0, 60)}". Its departments: ${departments.map((d) => d.name).join(", ")}. Departments are made by the user: leave \`department\` out, or pick one of these.`
        : `${project.name} has no departments yet (the user makes them), so leave \`role.department\` out.`;
    }
    departmentId = found.id;
    departmentName = found.name;
  }

  let rules: string | null = null;
  if (raw.rules !== undefined) {
    if (typeof raw.rules !== "string") return "`role.rules` must be text: the rules the new agent starts with, one per line.";
    if (Buffer.byteLength(raw.rules) > ORG_ROLE_RULES_MAX_BYTES) return `\`role.rules\` may be at most ${ORG_ROLE_RULES_MAX_BYTES / 1024} KB: a layer of rules holds no more.`;
    rules = raw.rules.trim() ? raw.rules.trim() : null;
  }

  const assistant = caller.kind === "assistant";
  const superiorSessionId = assistant ? null : caller.sessionId;
  try {
    org.checkNewAgent({ project: project.name, title, icon, superiorSessionId, departmentId });
  } catch (e) {
    if (e instanceof OrgError) return `An agent cannot be created: ${e.message}.`;
    throw e;
  }
  const managerId = env.managerOf?.(project.path) ?? null;
  const reportsTo = assistant
    ? (managerId ? "The project's manager chat" : "PPM Assistant")
    : managerId === caller.sessionId ? "The project's manager chat" : org.member(caller.sessionId)?.title ?? caller.title;
  const actor = assistant ? "assistant" : managerId === caller.sessionId ? "manager" : "agent";
  // The chart's title, never the chat's: the note reaches Telegram, where a "title" project hides chat titles.
  const byChat = assistant ? "PPM Assistant" : org.member(caller.sessionId)?.title ?? (actor === "manager" ? "The project's manager chat" : "An agent");
  return {
    title, icon, departmentId, departmentName, rules, superiorSessionId, reportsTo, actor, byChat,
    createdBy: { kind: assistant ? "assistant" : "session", sessionId: caller.sessionId },
  };
}

/** Whether the role would still be accepted, checked again right before the agent is made. A message when not. */
export function roleStillFits(env: CollabEnv, project: { name: string }, role: RolePlan): string | null {
  const org = env.org;
  if (!org || !org.enabled()) return ORG_OFF_MESSAGE;
  try {
    org.checkNewAgent({ project: project.name, title: role.title, icon: role.icon, superiorSessionId: role.superiorSessionId, departmentId: role.departmentId });
    return null;
  } catch (e) {
    if (e instanceof OrgError) return `The agent was not created: ${e.message}.`;
    throw e;
  }
}

export interface BecameAgent {
  ok: boolean;
  /** Its first rules wait for the user's approval on a card (the user asked to approve every rule change). */
  rulesHeld?: boolean;
  /** What did not go through (the role or its rules), for the AI to tell the user; absent when everything did. */
  problem?: string;
}

/**
 * Makes the created chat an agent, then gives it the rules it was asked to start with. A role the chart refuses now (the last place was taken meanwhile) leaves the chat as an
 * ordinary child and says so; rules that cannot be saved leave the agent without them and say so.
 * `rulesNow` is false for a chat whose id may still change (a new Codex chat is renamed during its
 * first turn), whose rules are saved by `saveRoleRules` once the id is settled.
 */
export function becomeAgent(env: CollabEnv, plan: { role: RolePlan; project: { name: string } }, childId: string, providerId: string, rulesNow: boolean): BecameAgent {
  const org = env.org;
  if (!org) return { ok: false, problem: ORG_OFF_MESSAGE };
  const { role } = plan;
  try {
    org.addMember({
      project: plan.project.name, sessionId: childId, title: role.title, icon: role.icon, superiorSessionId: role.superiorSessionId,
      departmentId: role.departmentId, providerId, createdBy: role.createdBy,
    });
  } catch (e) {
    return { ok: false, problem: `the session was created but could not be made an agent: ${(e as Error).message}. It is an ordinary session.` };
  }
  return rulesNow ? saveRoleRules(env, role, childId) : { ok: true };
}

/** The rules the agent starts with, written as its own layer by the AI that made it (the user is told on the note). */
export function saveRoleRules(env: CollabEnv, role: RolePlan, childId: string): BecameAgent {
  if (!role.rules || !env.org) return { ok: true };
  try {
    return env.org.saveOwnRules(childId, role.rules, role.actor) === "held" ? { ok: true, rulesHeld: true } : { ok: true };
  } catch (e) {
    return { ok: true, problem: `the agent exists, but its rules were not saved: ${(e as Error).message} Tell the user; they can write them on the Rules screen.` };
  }
}

const PROVIDER_LABELS: Record<string, string> = { claude: "Claude", codex: "Codex" };
const MODE_LABELS: Record<string, string> = {
  plan: "Plan", default: "Ask", acceptEdits: "Accept edits", bypassPermissions: "Bypass permissions",
};

/** Tells the user, after the fact, that an AI made this agent: the note card in PPM and on Telegram. */
export function announceAgentCreated(
  role: RolePlan, project: { name: string; path: string }, agent: { sessionId: string; providerId: string; permissionMode: string },
  rules: "saved" | "held" | "failed",
): void {
  const unsaved = role.rules && rules === "failed" ? "Its first rules were not saved: write them on the Rules screen." : "";
  const held = role.rules && rules === "held" ? "Its first rules wait for your approval on their own card." : "";
  const bypass = agent.permissionMode === "bypassPermissions" ? "This agent runs every tool without asking." : "";
  const warning = [bypass, unsaved, held].filter(Boolean).join(" ");
  const changes: OrgFieldChange[] = [
    { label: "Title", from: null, to: role.title },
    { label: "Icon", from: null, to: role.icon },
    ...(role.departmentName ? [{ label: "Department", from: null, to: role.departmentName }] : []),
    { label: "Reports to", from: null, to: role.reportsTo },
    { label: "Runs on", from: null, to: `${PROVIDER_LABELS[agent.providerId] ?? agent.providerId} · ${MODE_LABELS[agent.permissionMode] ?? agent.permissionMode}` },
  ];
  orgChangeEvents.emit({
    type: "agent_created", projectName: project.name, projectKey: keyOfPath(project.path),
    agentSessionId: agent.sessionId, agentProviderId: agent.providerId, agentTitle: role.title, byChat: role.byChat,
    changes, rules: rules === "saved" ? role.rules : null,
    ...(warning ? { warning } : {}),
  });
}
