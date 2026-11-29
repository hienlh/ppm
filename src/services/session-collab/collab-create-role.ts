import { cleanOrgLabel, isOrgIcon, ORG_DEFAULT_ICON, ORG_ICONS, ORG_TITLE_MAX } from "../../shared/org.ts";
import { ORG_OFF_MESSAGE, ORG_ROLE_RULES_MAX_BYTES } from "../../shared/org-tools.ts";
import type { SessionCollabOrgApproval } from "../../shared/session-collab.ts";
import { OrgError } from "../org/org-checks.ts";
import { projectKey as keyOfPath } from "../project-name-for-path.ts";
import { createAgentSummary } from "../org/org-agent-cards.ts";
import type { CollabCaller, CollabEnv } from "./collab-context.ts";

/**
 * `create_session`'s `role`: the new chat is an agent (a lasting role in the project's team), not a
 * one-off helper. Whatever Settings say about creating chats, the user is asked on a card that
 * states the whole role — title, department, whom it reports to and the rules it starts with — and
 * no "allow for this session" is offered: an agent is a standing change to the team.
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
  return {
    title, icon, departmentId, departmentName, rules, superiorSessionId, reportsTo,
    createdBy: { kind: assistant ? "assistant" : "session", sessionId: caller.sessionId },
  };
}

/** The card the user answers before the agent is created: the whole role and the task, in the asking chat. */
export function roleCard(caller: CollabCaller, role: RolePlan, project: { name: string }, input: { providerId: string; permissionMode: string; task: string }): SessionCollabOrgApproval {
  return {
    kind: "org",
    action: "create_agent",
    summary: createAgentSummary({
      projectName: project.name, title: role.title, icon: role.icon, department: role.departmentName, reportsTo: role.reportsTo,
      askedBy: caller.kind === "assistant" ? "PPM Assistant" : caller.title, providerId: input.providerId,
      permissionMode: input.permissionMode, task: input.task, rules: role.rules,
    }),
  };
}

/** Whether the role would still be accepted: the chart may have changed while the card waited. A message when not. */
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
  /** What did not go through (the role or its rules), for the AI to tell the user; absent when everything did. */
  problem?: string;
}

/**
 * Makes the created chat an agent once the user allowed it, then gives it the rules the card
 * showed. A role the chart refuses now (the last place was taken meanwhile) leaves the chat as an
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

/** The rules the card showed, written as the agent's own layer as the user approved them. */
export function saveRoleRules(env: CollabEnv, role: RolePlan, childId: string): BecameAgent {
  if (!role.rules || !env.org) return { ok: true };
  try {
    env.org.saveOwnRules(childId, role.rules);
    return { ok: true };
  } catch (e) {
    return { ok: true, problem: `the agent exists, but its rules were not saved: ${(e as Error).message} Tell the user; they can write them on the Rules screen.` };
  }
}
