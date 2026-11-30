/**
 * `org_rules_propose`: an agent writes lines for one layer of its own rules. The AI may add caution
 * on its own and nothing else, so a proposal goes through the same judgement a manager's rules file
 * does (`judgeRulesChange`: plain inserted lines, then the one-shot check that fails closed):
 * cautious lines are in force at once; anything else — a removed line, a changed structure, a word
 * that loosens, a check that said no or could not run — is held for the user, who decides on a
 * card in PPM or on Telegram. Nothing here waits for that answer.
 *
 * Which layers a caller may touch is decided before any text is read: a project's manager its
 * project's layer, a department's head that department's, an agent its own `reports` and `self`
 * layers. The global layer is the user's alone and is refused by name, and so is every layer of
 * another chat: the user edits those on the Rules screen.
 *
 * The project layer of a project with a manager is also its `.ppm/manager.md`, so there the write
 * runs in the project's rules queue and puts the file in step first; otherwise the manager's next
 * turn would read the old file as an edit of its own and hold it.
 */
import { OrgError } from "../org/org-checks.ts";
import { findOrgDepartmentByName, getOrgDepartmentRow } from "../org/org-db.ts";
import { ORG_PROPOSE_REASON_MAX, ORG_PROPOSE_SCOPES, ORG_PROPOSE_TEXT_MAX_BYTES } from "../../shared/org-tools.ts";
import { RULES_CHECK_TIMEOUT_MS } from "../../shared/assistant-limits.ts";
import type { OrgRuleScope } from "../../shared/org-rules.ts";
import type { ManagerRulesEvent, RulesChangeLine, RulesHeldReason } from "../assistant-managers/manager-rules-events.ts";
import { heldChangeLines, normalizeRulesLine } from "./org-rules-diff.ts";
import type { RulesCheckAsk } from "./org-rules-check.ts";
import { judgeRulesChange } from "./org-rules-judge.ts";
import { layerLabel, layerInput, projectNameOfKey } from "./org-rules-compose.ts";
import { subjectOf, type OrgRulesEnv } from "./org-rules-layers.ts";
import { checkOrgRulesLimits, OrgRulesLimitError } from "./org-rules-limits.ts";
import { readOrgRulesRow, readProjectRules, scopeKey, writeOrgRules, type OrgRulesValues } from "./org-rules-store.ts";
import { EMPTY_RULES } from "./org-rules-manager-columns.ts";
import { baseOf, proposalHash } from "./org-rules-proposal-hash.ts";
import { createOrgRulesService } from "./org-rules.service.ts";

/** A proposal refused before anything was stored: the message is for the AI, in words it can act on. */
export class ProposeRefusal extends Error {}

export interface ProposeCaller {
  sessionId: string;
  kind: "session" | "assistant";
}

export interface ProposeArgs {
  scope?: unknown;
  /** `dept`: the department's name (or id). */
  department?: unknown;
  text?: unknown;
  reason?: unknown;
  /** `append` (default): `text` is lines to add to the layer. `replace`: `text` is the whole new layer. */
  mode?: unknown;
}

export type ProposeOutcome =
  /** Cautious lines, in force now. */
  | { status: "applied"; layer: string; lines: string[] }
  /** Waiting for the user, who got a card. */
  | { status: "held"; layer: string; reason: RulesHeldReason; hash: string }
  /** The very same change already waits for the user. */
  | { status: "already_held"; layer: string }
  | { status: "unchanged"; layer: string };

/** The manager rules file of a managed project, for the layer that is both it and a project layer. */
export interface ManagedProject {
  projectName: string;
  sessionId: string;
  /** Runs `work` in the project's rules queue, so it never interleaves with a turn-start check. */
  lock<T>(work: () => Promise<T>): Promise<T>;
  /** Puts `.ppm/manager.md` in step with new rules in force; throws when it cannot (tracked by git, unwritable). */
  writeFile(text: string): Promise<void>;
}

export interface ProposeDeps {
  env: OrgRulesEnv;
  ask?: RulesCheckAsk;
  checkTimeoutMs?: number;
  emit(event: ManagerRulesEvent): void;
  managed(projectKey: string): ManagedProject | null;
}

const KINDS: readonly string[] = ORG_PROPOSE_SCOPES;

function parseText(args: ProposeArgs): { text: string; reason: string; mode: "append" | "replace" } {
  if (typeof args.text !== "string" || !args.text.trim()) throw new ProposeRefusal("`text` is required: the lines to add, one rule per line.");
  if (Buffer.byteLength(args.text) > ORG_PROPOSE_TEXT_MAX_BYTES) {
    throw new ProposeRefusal(`\`text\` is over ${ORG_PROPOSE_TEXT_MAX_BYTES / 1024} KB; a layer of rules holds at most 4 KB (the project layer 16 KB), so send fewer, shorter lines.`);
  }
  const reason = typeof args.reason === "string" ? args.reason.replace(/\s+/g, " ").trim() : "";
  if (!reason) throw new ProposeRefusal("`reason` is required: one sentence on why the rule is needed. The user reads it.");
  if (Array.from(reason).length > ORG_PROPOSE_REASON_MAX) throw new ProposeRefusal(`\`reason\` is at most ${ORG_PROPOSE_REASON_MAX} characters.`);
  if (args.mode !== undefined && args.mode !== "append" && args.mode !== "replace") throw new ProposeRefusal("`mode` must be append or replace.");
  return { text: args.text, reason, mode: args.mode === "replace" ? "replace" : "append" };
}

/**
 * `accepted` with the lines of `text` it does not hold yet on the end, one per line; a line already
 * there is not said twice. Null when nothing is left to add.
 */
function appended(accepted: string, text: string): string | null {
  const held = new Set(accepted.split(/\r?\n/).map(normalizeRulesLine));
  const fresh = text.split(/\r?\n/).filter((line) => normalizeRulesLine(line) !== "" && !held.has(normalizeRulesLine(line)));
  if (fresh.length === 0) return null;
  const head = accepted.replace(/\s+$/, "");
  return `${head}${head ? "\n" : ""}${fresh.join("\n")}\n`;
}

export function createRulesProposer(deps: ProposeDeps) {
  const { env } = deps;
  const rules = createOrgRulesService(env);

  /** The layer the caller asked for, if it is one the caller may touch; the project's key rides along. */
  function resolveScope(caller: ProposeCaller, args: ProposeArgs): { scope: OrgRuleScope; projectKey: string | null; actor: string } {
    if (args.scope === "global") {
      throw new ProposeRefusal("The global rules are the user's alone: no AI may propose a change to them. If a rule belongs there, tell the user in your reply and they edit it on the Rules screen.");
    }
    if (typeof args.scope !== "string" || !KINDS.includes(args.scope)) throw new ProposeRefusal("`scope` must be project, dept, reports or self.");
    if (caller.kind === "assistant") throw new ProposeRefusal("The PPM Assistant does not write agent rules: the user does, on the Rules screen.");
    const id = env.resolve(caller.sessionId);
    const subject = subjectOf(env, id);
    switch (args.scope) {
      case "project": {
        const manager = env.managers().find((m) => m.sessionId === id);
        if (!manager) throw new ProposeRefusal("Only a project's manager chat may propose lines for the project's rules. Ask your manager, or tell the user.");
        return { scope: { kind: "project", id: manager.projectKey }, projectKey: manager.projectKey, actor: "manager" };
      }
      case "dept": {
        if (typeof args.department !== "string" || !args.department.trim()) throw new ProposeRefusal("`department` is required for the dept scope: its name.");
        const asked = args.department.trim();
        const key = subject?.projectKey;
        const dept = (key ? findOrgDepartmentByName(key, asked) : null) ?? getOrgDepartmentRow(asked);
        if (!dept || dept.archivedAt !== null || (key && dept.projectKey !== key)) throw new ProposeRefusal(`No department "${asked.slice(0, 60)}" in your project.`);
        if (!dept.headSessionId || env.resolve(dept.headSessionId) !== id) {
          throw new ProposeRefusal(`Only the head of ${dept.name} may propose lines for its rules. Ask its head, or tell the user.`);
        }
        return { scope: { kind: "dept", id: dept.id }, projectKey: dept.projectKey, actor: subject?.kind === "manager" ? "manager" : "agent" };
      }
      default: {
        // `reports` is what this chat tells those who report to it; `self` is what it tells itself.
        if (!subject || subject.kind === "child") throw new ProposeRefusal("Only an agent or a manager chat has rules layers of its own.");
        return { scope: { kind: args.scope as "reports" | "self", id }, projectKey: subject.projectKey, actor: subject.kind === "manager" ? "manager" : "agent" };
      }
    }
  }

  const storedOf = (scope: OrgRuleScope): OrgRulesValues | null => (scope.kind === "project" ? readProjectRules(scope.id) : readOrgRulesRow(scope));
  const unchangedStored = (cur: OrgRulesValues, before: OrgRulesValues | null): boolean =>
    cur.approved === (before?.approved ?? null) && cur.accepted === (before?.accepted ?? null);

  return {
    async propose(caller: ProposeCaller, args: ProposeArgs): Promise<ProposeOutcome> {
      if (!env.enabled()) throw new OrgError("The agent org chart is turned off", 409);
      const { scope, projectKey, actor } = resolveScope(caller, args);
      try {
        rules.checkScope(scope);
      } catch (e) {
        throw new ProposeRefusal(e instanceof OrgError ? e.message : "That layer cannot hold rules.");
      }
      const { text, reason, mode } = parseText(args);
      const managed = scope.kind === "project" ? deps.managed(scope.id) : null;
      const work = () => decide({ scope, projectKey, actor, label: layerLabel(env, scope).label, text, reason, mode, managed });
      return managed ? managed.lock(work) : work();
    },
  };

  /**
   * Everything that reads the layer happens here, inside the project's lock when it has one: the text
   * the change is built on, the check, and the write. Built outside, a user's edit landing while the
   * proposer waited for the lock would be undone by it — a removed permission put back with no card.
   * The writes still compare the layer with what was read, for a layer with no lock to wait for.
   */
  async function decide(c: {
    scope: OrgRuleScope; projectKey: string | null; actor: string; label: string; text: string; reason: string;
    mode: "append" | "replace"; managed: ManagedProject | null;
  }): Promise<ProposeOutcome> {
    const { scope, managed } = c;
    const before = storedOf(scope);
    const input = layerInput(env, scope);
    const next = c.mode === "replace" ? (c.text.endsWith("\n") ? c.text : `${c.text}\n`) : appended(input.accepted, c.text);
    if (next === null || next.trim() === input.accepted.trim()) return { status: "unchanged", layer: c.label };
    // Over a size limit the change could not be approved later either: say so now, instead of raising a card nobody can use.
    try {
      checkOrgRulesLimits(env, scope, next);
    } catch (e) {
      if (e instanceof OrgRulesLimitError) throw new ProposeRefusal(`${e.message} Nothing was changed.`);
      throw e;
    }
    // Lines that reach other chats are held when they order an action, not only when they loosen (`judgeRulesChange`).
    const judged = await judgeRulesChange({
      approved: input.approved, accepted: input.accepted, next, ask: deps.ask, timeoutMs: deps.checkTimeoutMs ?? RULES_CHECK_TIMEOUT_MS,
      reachesOthers: env.enabled() && scope.kind !== "self",
    });
    if (judged.kind === "same") return { status: "unchanged", layer: c.label };
    const projectName = c.projectKey ? projectNameOfKey(env, c.projectKey) : null;
    const changedMeanwhile = () => new ProposeRefusal("The layer was changed while your lines were being checked. Read your rules again and propose again.");

    if (judged.kind === "accept") {
      // Checked before the file is touched: a file written for rules that then turn out to have moved
      // would be read as an edit of the manager's own at its next turn.
      if (!unchangedStored(storedOf(scope) ?? EMPTY_RULES, before)) throw changedMeanwhile();
      if (managed) {
        try { await managed.writeFile(next); } catch (e) { throw new ProposeRefusal(`The rules could not be saved: ${(e as Error).message}`); }
      }
      const stored = writeOrgRules({
        scope, change: "ai_added", actor: c.actor,
        next: (cur) => (unchangedStored(cur, before) ? { ...cur, accepted: next } : null),
      });
      if (!stored) {
        if (managed) await managed.writeFile(input.accepted).catch(() => {});
        throw changedMeanwhile();
      }
      if (managed) {
        deps.emit({ type: "rules_tightened", projectKey: c.projectKey!, projectName: managed.projectName, sessionId: managed.sessionId, lines: judged.lines });
      } else {
        deps.emit({ type: "rules_layer_tightened", layer: c.label, by: c.actor, projectName, projectKey: c.projectKey, lines: judged.lines });
      }
      return { status: "applied", layer: c.label, lines: judged.lines };
    }

    const hash = proposalHash(scopeKey(scope), baseOf(before), next);
    let moved = false;
    let replaced: string | null = null;
    const held = writeOrgRules({
      scope, change: "ai_proposed", actor: c.actor,
      next: (cur) => {
        if (!unchangedStored(cur, before)) { moved = true; return null; }
        if (cur.pendingHash === hash) return null;
        replaced = cur.pendingHash;
        return { ...cur, proposed: next, pendingHash: hash };
      },
    });
    if (!held) {
      if (moved) throw changedMeanwhile();
      return { status: "already_held", layer: c.label };
    }
    // A newer proposal replaces the one waiting: the older card's buttons would decide nothing.
    if (replaced) deps.emit({ type: "rules_change_withdrawn", layer: c.label, hash: replaced, why: "replaced" });
    const diff: RulesChangeLine[] | null = heldChangeLines(input.accepted, next);
    if (managed) {
      deps.emit({
        type: "rules_loosen_pending", projectKey: c.projectKey!, projectName: managed.projectName, sessionId: managed.sessionId,
        hash, reason: judged.reason, lines: judged.lines, diff, note: c.reason, ...(judged.detail ? { detail: judged.detail } : {}),
      });
    } else {
      deps.emit({
        type: "rules_layer_pending", layer: c.label, by: c.actor, projectName, projectKey: c.projectKey, scope: { kind: scope.kind, id: scope.id },
        hash, reason: judged.reason, lines: judged.lines, diff, note: c.reason, ...(judged.detail ? { detail: judged.detail } : {}),
      });
    }
    return { status: "held", layer: c.label, reason: judged.reason, hash };
  }
}

export type RulesProposer = ReturnType<typeof createRulesProposer>;
