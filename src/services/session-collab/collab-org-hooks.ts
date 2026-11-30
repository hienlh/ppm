/**
 * What the session tools need from the agent org chart: creating a chat as an agent
 * (`create_session` with a `role`), `org_member_update` and `org_rules_propose`. One object, so the
 * tools' rules are tested against a real database with a fake switch and no server; the production
 * one is {@link liveOrgCollabHooks}. Every method that refuses throws an `OrgError` (or a
 * `ProposeRefusal`) whose message is written for the AI.
 */
import { orgService, type AddMemberInput, type OrgService, type UpdateMemberInput } from "../org/org.service.ts";
import { OrgError } from "../org/org-checks.ts";
import { listOrgDepartmentRows, type OrgMemberPatch } from "../org/org-db.ts";
import { isOrgEnabled } from "../org/org-settings.ts";
import { managerChats } from "../assistant-managers/manager-chats.service.ts";
import { managerRulesGuard, UNTRACK_MESSAGE } from "../assistant-managers/manager-rules-guard.ts";
import { managerRulesEvents } from "../assistant-managers/manager-rules-events.ts";
import { rulesFileTracked } from "../assistant-managers/manager-rules-file.ts";
import { liveOrgRulesEnv, subjectOf, type OrgRulesEnv } from "../org-rules/org-rules-layers.ts";
import { checkOrgRulesLimits, OrgRulesLimitError } from "../org-rules/org-rules-limits.ts";
import { createRulesProposer, type ProposeArgs, type ProposeCaller, type ProposeOutcome, type RulesProposer } from "../org-rules/org-rules-propose.ts";
import { scopeKey, writeOrgRules } from "../org-rules/org-rules-store.ts";
import { proposalHash } from "../org-rules/org-rules-proposal-hash.ts";
import { layerLabel, projectNameOfKey } from "../org-rules/org-rules-compose.ts";
import { heldChangeLines } from "../org-rules/org-rules-diff.ts";
import { aiRuleChangesWaitForApproval } from "../assistant/assistant-settings.service.ts";

/** An agent's row as the tools read it. */
export interface OrgMemberFacts {
  sessionId: string;
  providerId: string;
  title: string;
  icon: string;
  projectKey: string;
  projectName: string;
  superiorSessionId: string | null;
  departmentId: string | null;
  updatedAt: number;
  archived: boolean;
}

export interface OrgCollabHooks {
  /** The agent org chart's switch. */
  enabled(): boolean;
  /** Throws when an agent with these details would be refused (headcount, title, icon, superior, department). */
  checkNewAgent(input: { project: string; title: unknown; icon?: unknown; superiorSessionId: string | null; departmentId: string | null }): void;
  addMember(input: AddMemberInput): void;
  /** The project's active departments, by project key. */
  departments(projectKey: string): Array<{ id: string; name: string }>;
  member(sessionId: string): OrgMemberFacts | null;
  /** The changes `updateMember` would make, every check run and nothing written. */
  planMemberUpdate(sessionId: string, input: UpdateMemberInput): { member: OrgMemberFacts; patch: OrgMemberPatch };
  updateMember(sessionId: string, input: UpdateMemberInput): void;
  /** Takes the agent off the active team (its chat stays; the user restores it on the chart). */
  archiveMember(sessionId: string): void;
  /** Whether `caller` stands above `target` in the chart (any superior, up to the PPM Assistant). */
  oversees(caller: string, target: string): boolean;
  /**
   * Writes `text` as a new agent's own rules layer, by the AI that made it (`actor`): in force at
   * once, recorded in the layer's history as an AI's change — or, when the user asked to approve
   * every rule change (`held`), waiting on a card with nothing in force. Throws with the reason when
   * it cannot.
   */
  saveOwnRules(sessionId: string, text: string, actor: string): "saved" | "held";
  propose(caller: ProposeCaller, args: ProposeArgs): Promise<ProposeOutcome>;
}

export function createOrgCollabHooks(deps: {
  org: OrgService; rulesEnv: OrgRulesEnv; proposer: () => RulesProposer; enabled: () => boolean;
  /** Every rule change an AI makes waits for the user (Settings → PPM Assistant). Absent: off. */
  rulesWait?: () => boolean;
}): OrgCollabHooks {
  const { org, rulesEnv } = deps;
  const factsOf = (row: NonNullable<ReturnType<OrgService["member"]>>): OrgMemberFacts => ({
    sessionId: row.sessionId, providerId: row.providerId, title: row.title, icon: row.icon, projectKey: row.projectKey, projectName: org.nameForKey(row.projectKey),
    superiorSessionId: row.superiorSessionId, departmentId: row.departmentId, updatedAt: row.updatedAt, archived: row.archivedAt !== null,
  });
  return {
    enabled: deps.enabled,
    checkNewAgent: (input) => { org.checkNewAgent(input); },
    addMember: (input) => { org.addMember(input); },
    departments: (projectKey) =>
      listOrgDepartmentRows().filter((d) => d.projectKey === projectKey && d.archivedAt === null).map((d) => ({ id: d.id, name: d.name })),
    member: (sessionId) => {
      const row = org.member(sessionId);
      return row ? factsOf(row) : null;
    },
    planMemberUpdate: (sessionId, input) => {
      const { row, patch } = org.planMemberUpdate(sessionId, input);
      return { member: factsOf(row), patch };
    },
    updateMember: (sessionId, input) => { org.updateMember(sessionId, input); },
    archiveMember: (sessionId) => { org.archiveMember(sessionId); },
    oversees: (caller, target) => {
      const subject = subjectOf(rulesEnv, rulesEnv.resolve(target));
      return !!subject && subject.superiors.includes(rulesEnv.resolve(caller));
    },
    saveOwnRules: (sessionId, text, actor) => {
      const scope = { kind: "self" as const, id: rulesEnv.resolve(sessionId) };
      try {
        checkOrgRulesLimits(rulesEnv, scope, text);
      } catch (e) {
        throw e instanceof OrgRulesLimitError ? new OrgError(e.message) : e;
      }
      if (deps.rulesWait?.()) {
        // Nothing in force until the user approves the card; approving makes them the agent's rules.
        const hash = proposalHash(scopeKey(scope), "", text);
        writeOrgRules({
          scope, change: "ai_proposed", actor,
          next: (cur) => ({ ...cur, proposed: text, pendingHash: hash }),
        });
        const subject = subjectOf(rulesEnv, scope.id);
        const projectKey = subject?.projectKey ?? null;
        managerRulesEvents.emit({
          type: "rules_layer_pending", layer: layerLabel(rulesEnv, scope).label, by: actor === "manager" ? "manager" : "agent",
          projectName: projectKey ? projectNameOfKey(rulesEnv, projectKey) : null, projectKey, scope: { kind: scope.kind, id: scope.id },
          hash, reason: "approval_required", lines: text.split(/\r?\n/).filter((l) => l.trim()), diff: heldChangeLines("", text),
          note: "The rules a new agent starts with.",
        });
        return "held";
      }
      // The agent's own starting rules, read as its rules (not as unreviewed additions); the history
      // says an AI wrote them, and the user, told on the note, edits or restores them on the Rules screen.
      let dropped: string | null = null;
      writeOrgRules({
        scope, change: "ai_added", actor,
        next: (cur) => {
          dropped = cur.pendingHash;
          return { approved: text, accepted: text, proposed: null, pendingHash: null, approvedAt: null };
        },
      });
      // A change held against the old rules has nothing left to decide: its card goes.
      const was = dropped as string | null;
      if (was) managerRulesEvents.emit({ type: "rules_change_withdrawn", layer: layerLabel(rulesEnv, scope).label, hash: was, why: "edited" });
      return "saved";
    },
    propose: (caller, args) => deps.proposer().propose(caller, args),
  };
}

let proposer: RulesProposer | null = null;

/** The proposer for this process: manager rules files are kept in step through the guard's queue. */
function liveProposer(): RulesProposer {
  proposer ??= createRulesProposer({
    env: liveOrgRulesEnv,
    emit: (event) => managerRulesEvents.emit(event),
    needsApproval: aiRuleChangesWaitForApproval,
    managed: (key) => {
      const row = managerChats.list().find((r) => r.projectKey === key);
      if (!row) return null;
      const target = { projectKey: row.projectKey, projectPath: row.projectPath, projectName: row.projectName, sessionId: row.sessionId };
      return {
        projectName: row.projectName,
        sessionId: row.sessionId,
        lock: (work) => managerRulesGuard.withLock(key, work),
        writeFile: async (text) => {
          // A file git tracks is the repository's: PPM neither reads it as rules nor writes over it.
          if ((await rulesFileTracked(row.projectPath)) !== "untracked") throw new Error(UNTRACK_MESSAGE);
          if (!(await managerRulesGuard.write(target, text))) throw new Error("Could not write .ppm/manager.md");
        },
      };
    },
  });
  return proposer;
}

export const liveOrgCollabHooks: OrgCollabHooks = createOrgCollabHooks({
  org: orgService, rulesEnv: liveOrgRulesEnv, proposer: liveProposer, enabled: isOrgEnabled, rulesWait: aiRuleChangesWaitForApproval,
});
