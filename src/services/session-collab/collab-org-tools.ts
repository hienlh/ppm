/**
 * `org_rules_propose` and `org_member_update`, for the chat the token names (or the PPM Assistant,
 * for the second). Both are inert while the agent org chart is off.
 *
 * - `org_rules_propose` never waits on the user: the change is in force at once and the user is told
 *   on a card; only new lines that order an action, in a layer other chats read, are held for the
 *   user (`org-rules-propose.ts`), and the call answers which.
 * - `org_member_update` never waits on the user either: the change (a title, an icon, a superior, a
 *   department, or archiving the agent) applies at once and the user is told after on a note card
 *   in PPM and on Telegram that names the chat that made it (`org-change-events.ts`).
 */
import { textResult, type Json } from "../mcp-http-endpoint.ts";
import { createLogger } from "../logger.ts";
import { ORG_OFF_MESSAGE } from "../../shared/org-tools.ts";
import { ORG_DEFAULT_ICON } from "../../shared/org.ts";
import { OrgError } from "../org/org-checks.ts";
import type { UpdateMemberInput } from "../org/org.service.ts";
import { orgChangeEvents, type OrgFieldChange } from "../org/org-change-events.ts";
import { ProposeRefusal, type ProposeOutcome } from "../org-rules/org-rules-propose.ts";
import type { CollabCaller, CollabEnv } from "./collab-context.ts";
import type { OrgMemberFacts } from "./collab-org-hooks.ts";

const log = createLogger("org");

const json = (value: unknown, isError = false): Json => textResult(JSON.stringify(value, null, 1), isError);
const fail = (message: string): Json => textResult(message, true);

/** Said when this change withdrew one that waited on the layer: its lines are in no card now. */
const WITHDREW = (withdrew: boolean | undefined): string => withdrew
  ? " A change that was waiting for the user on this layer was withdrawn by this one: if its lines are still wanted, propose them again."
  : "";

function proposeAnswer(o: ProposeOutcome): Json {
  switch (o.status) {
    case "applied":
      return json({
        applied: true, layer: o.layer, added: o.added.length, removed: o.removed.length,
        note: `The change is in force from your next turn. The user was told on a card and can restore an earlier version from the layer's history.${WITHDREW(o.withdrew)}`,
      });
    case "held":
      return json({
        applied: o.added.length > 0 || o.removed.length > 0, held: true, layer: o.layer, reason: o.reason,
        waiting: o.lines, added: o.added.length, removed: o.removed.length,
        note: (o.reason === "duty"
          ? "The lines in `waiting` order an action, and other chats read this layer as PPM's own rules, so they wait for the user, who got a card. New lines that do not are in force; lines you removed stay until the user decides. Do not propose those lines again while the card waits."
          : o.reason === "approval_required"
          ? "Nothing of this change is in force: the user asked to approve every rule change an AI makes, and got a card with the whole change. Carry on under the rules you have; do not propose it again while the card waits."
          : o.reason === "hidden_characters"
          ? "The lines in `waiting` hold characters nobody can see, so they wait for the user, who got a card. Write rules as plain text."
          : "PPM could not check whether the new lines order an action, so they wait for the user, who got a card; lines you removed stay until the user decides. Do not propose them again while the card waits.") + WITHDREW(o.withdrew),
      });
    case "already_held":
      return json({ applied: false, held: true, layer: o.layer, note: "This very change already waits for the user's decision. Nothing new was sent." });
    default:
      return json({ applied: false, layer: o.layer, note: "That text changes nothing in the layer." });
  }
}

export async function orgRulesProposeTool(env: CollabEnv, caller: CollabCaller, args: Json): Promise<Json> {
  const org = env.org;
  if (!org || !org.enabled()) return fail(ORG_OFF_MESSAGE);
  try {
    return proposeAnswer(await org.propose({ sessionId: caller.sessionId, kind: caller.kind }, args));
  } catch (e) {
    if (e instanceof ProposeRefusal || e instanceof OrgError) return fail(e.message);
    log.warn(`org_rules_propose from ${caller.sessionId} failed: ${(e as Error).message}`);
    return fail("The rules could not be changed: PPM hit an error. Nothing was changed; tell the user.");
  }
}

/** Who a chat is, in words a card can show. */
function nameOf(env: CollabEnv, sessionId: string | null, managerId: string | null): string {
  if (!sessionId) return managerId ? "The project's manager chat" : "PPM Assistant";
  const id = env.canonical(sessionId);
  if (id === managerId) return "The project's manager chat";
  if (env.isAssistantSession?.(id)) return "PPM Assistant";
  return env.org?.member(id)?.title ?? env.title(id) ?? `Session ${id.slice(0, 8)}`;
}

/** The department named `asked` (null for none), or why it cannot be. */
function departmentArg(env: CollabEnv, member: OrgMemberFacts, asked: unknown): { id: string | null } | string {
  if (asked === null || asked === "") return { id: null };
  if (typeof asked !== "string") return "`department` must be a department's name, or null for none.";
  const wanted = asked.trim().toLowerCase();
  const all = env.org!.departments(member.projectKey);
  const found = all.find((d) => d.name.toLowerCase() === wanted);
  if (found) return { id: found.id };
  return all.length > 0
    ? `${member.projectName} has no department "${asked.trim().slice(0, 60)}". Its departments: ${all.map((d) => d.name).join(", ")}.`
    : `${member.projectName} has no departments yet; the user makes them.`;
}

/** The chat that made a change, in words for the note: its agent title, else its chat title. */
function callerName(env: CollabEnv, caller: CollabCaller, managerId: string | null): string {
  if (caller.kind === "assistant") return "PPM Assistant";
  // The chart's title, never the chat's: the note reaches Telegram, where a "title" project hides chat titles.
  return env.org?.member(caller.sessionId)?.title ?? (caller.sessionId === managerId ? "The project's manager chat" : "An agent");
}

export async function orgMemberUpdateTool(env: CollabEnv, caller: CollabCaller, args: Json): Promise<Json> {
  const org = env.org;
  if (!org || !org.enabled()) return fail(ORG_OFF_MESSAGE);
  if (typeof args.session !== "string" || !args.session.trim()) return fail("`session` is required: the agent's session id.");
  const id = env.canonical(args.session.trim());
  const member = org.member(id);
  if (!member || member.archived) return fail("That chat is not an active agent of a team.");
  const memberId = env.canonical(member.sessionId);
  if (args.archive !== undefined && args.archive !== true) return fail("`archive` takes only true: to archive the agent.");
  const archive = args.archive === true;
  if (caller.kind === "session") {
    const self = memberId === caller.sessionId;
    if (!self && !org.oversees(caller.sessionId, memberId)) return fail("You may change only agents that report to you, directly or through others, and your own title and icon.");
    if (self && (args.superior !== undefined || args.department !== undefined || archive)) {
      return fail("An agent cannot change its own place in the chart or archive itself: ask the agent it reports to, or tell the user.");
    }
  }
  const managerId = (env.managers?.() ?? []).find((m) => m.projectName === member.projectName)?.sessionId ?? null;
  const announce = (changes: OrgFieldChange[]) => orgChangeEvents.emit({
    type: "agent_changed", projectName: member.projectName, projectKey: member.projectKey,
    agentSessionId: memberId, agentProviderId: member.providerId, agentTitle: member.title, byChat: callerName(env, caller, managerId), changes,
  });

  if (archive) {
    if (args.title !== undefined || args.icon !== undefined || args.superior !== undefined || args.department !== undefined) {
      return fail("`archive` goes alone: archive the agent, or change its fields, in separate calls.");
    }
    try {
      org.archiveMember(memberId);
    } catch (e) {
      return fail(e instanceof OrgError ? e.message : "The agent could not be archived.");
    }
    log.info(`chat ${caller.sessionId} archived agent ${memberId}`);
    announce([{ label: "Status", from: "Active", to: "Archived (restore it on the chart; those who reported to it stay with its superior)" }]);
    return json({
      updated: true, agent: { session: memberId, title: member.title, changed: ["Archived"] },
      note: "The agent is archived: off the active team, its chat kept. Those who reported to it now report to its superior. The user was told and can restore it on the chart.",
    });
  }

  const input: UpdateMemberInput = {};
  if (args.title !== undefined) input.title = args.title;
  if (args.icon !== undefined) input.icon = args.icon;
  if (args.superior !== undefined) {
    if (args.superior !== null && typeof args.superior !== "string") return fail("`superior` must be a session id, or null.");
    input.superiorSessionId = typeof args.superior === "string" && args.superior.trim() ? env.canonical(args.superior.trim()) : null;
  }
  if (args.department !== undefined) {
    const dept = departmentArg(env, member, args.department);
    if (typeof dept === "string") return fail(dept);
    input.departmentId = dept.id;
  }
  if (Object.keys(input).length === 0) return fail("Give at least one of title, icon, superior or department to change, or archive: true.");

  let plan: ReturnType<typeof org.planMemberUpdate>;
  try {
    plan = org.planMemberUpdate(memberId, input);
  } catch (e) {
    return fail(e instanceof OrgError ? e.message : "The agent could not be changed.");
  }
  const deptName = (deptId: string | null) => (deptId ? org.departments(member.projectKey).find((d) => d.id === deptId)?.name ?? "a department" : "none");
  const changes: OrgFieldChange[] = [];
  const { patch } = plan;
  if (patch.title !== undefined && patch.title !== member.title) changes.push({ label: "Title", from: member.title, to: patch.title });
  if (patch.icon !== undefined && patch.icon !== member.icon) changes.push({ label: "Icon", from: member.icon || ORG_DEFAULT_ICON, to: patch.icon });
  if (patch.superiorSessionId !== undefined && (patch.superiorSessionId ? env.canonical(patch.superiorSessionId) : null) !== (member.superiorSessionId ? env.canonical(member.superiorSessionId) : null)) {
    changes.push({ label: "Reports to", from: nameOf(env, member.superiorSessionId, managerId), to: nameOf(env, patch.superiorSessionId, managerId) });
  }
  if (patch.departmentId !== undefined && patch.departmentId !== member.departmentId) {
    changes.push({ label: "Department", from: deptName(member.departmentId), to: deptName(patch.departmentId) });
  }
  if (changes.length === 0) return json({ updated: false, note: "The agent already has exactly that; nothing to change." });

  try {
    org.updateMember(memberId, input);
  } catch (e) {
    return fail(e instanceof OrgError ? e.message : "The agent could not be changed.");
  }
  log.info(`chat ${caller.sessionId} changed agent ${memberId} (${changes.map((c) => c.label).join(", ")})`);
  announce(changes);
  return json({
    updated: true,
    agent: { session: memberId, title: patch.title ?? member.title, changed: changes.map((c) => c.label) },
    note: "The chart now shows the change. The user was told on a card and can change it back on the chart.",
  });
}
