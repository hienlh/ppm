/**
 * `org_rules_propose`: an AI writes lines for one layer of rules it may touch. What it writes is in
 * force at once — added lines, a rewritten layer, deleted lines — and the user is told on a card
 * after, from which the layer's history can restore any earlier version. The one exception: in a
 * layer other chats read as PPM's own rules (a project's, a department's, a `reports` layer), a new
 * line that orders an action ("before each commit run X") waits for the user, because it would hand
 * every other chat an instruction nobody approved (`checkForDuties`, which fails closed). The rest
 * of such a change still goes in at once; only those lines wait, on a card in PPM or on Telegram.
 * Nothing here waits for that answer.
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
import { findOrgDepartmentByName, getOrgDepartmentRow, getOrgMemberRow } from "../org/org-db.ts";
import { ORG_PROPOSE_REASON_MAX, ORG_PROPOSE_SCOPES, ORG_PROPOSE_TEXT_MAX_BYTES } from "../../shared/org-tools.ts";
import { RULES_CHECK_TIMEOUT_MS } from "../../shared/assistant-limits.ts";
import type { OrgRuleScope } from "../../shared/org-rules.ts";
import type { ManagerRulesEvent, RulesChangeLine } from "../assistant-managers/manager-rules-events.ts";
import {
  addedLinesWithHeading, approvedLinesKept, hasHiddenCharacters, heldChangeLines, linesAddedSince, linesRemovedSince, normalizeRulesLine,
} from "./org-rules-diff.ts";
import type { RulesCheckAsk } from "./org-rules-check.ts";
import { checkForDuties } from "./org-rules-duty-check.ts";
import { layerLabel, layerInput, projectNameOfKey } from "./org-rules-compose.ts";
import { subjectOf, type OrgRulesEnv } from "./org-rules-layers.ts";
import { checkOrgRulesLimits, OrgRulesLimitError } from "./org-rules-limits.ts";
import { readOrgRulesRow, readProjectRules, scopeKey, writeOrgRules, type OrgRulesValues } from "./org-rules-store.ts";
import { EMPTY_RULES } from "./org-rules-manager-columns.ts";
import { proposalHash } from "./org-rules-proposal-hash.ts";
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
  /** In force now: the lines added and removed against the rules in force before. */
  | { status: "applied"; layer: string; added: string[]; removed: string[]; withdrew?: boolean }
  /**
   * New lines that order an action wait for the user, who got a card (`lines`); whatever else the
   * change did (`added`, `removed`) is in force already.
   */
  | {
    status: "held"; layer: string; reason: HeldReason; hash: string; lines: string[]; added: string[]; removed: string[];
    /** A change that waited on this layer before was withdrawn: its lines are in no card any more. */
    withdrew?: boolean;
  }
  /** The very same change already waits for the user. */
  | { status: "already_held"; layer: string }
  | { status: "unchanged"; layer: string };

/** Why part of a proposal waits for the user. */
type HeldReason = "duty" | "check_failed" | "hidden_characters" | "approval_required";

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
  /** Every change waits for the user, whatever it is (Settings → PPM Assistant). Absent: off. */
  needsApproval?: () => boolean;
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

/** `accepted` whole, with the lines of `added` that are not in `held` on the end. */
function keepAndAdd(accepted: string, added: readonly string[], held: readonly string[]): string {
  const waiting = new Set(held.map(normalizeRulesLine));
  return appended(accepted, added.filter((line) => !waiting.has(normalizeRulesLine(line))).join("\n")) ?? accepted;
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
      // Named by its title in the chart, never its chat title: the note reaches Telegram, where a
      // project set to "title" must not show what a chat is called.
      const self = env.resolve(caller.sessionId);
      const byChat = getOrgMemberRow([self])?.title ?? (actor === "manager" ? "The project's manager chat" : "An agent");
      const work = () => decide({ scope, projectKey, actor, byChat, label: layerLabel(env, scope).label, text, reason, mode, managed });
      return managed ? managed.lock(work) : work();
    },
  };

  /**
   * Everything that reads the layer happens here, inside the project's lock when it has one: the text
   * the change is built on, the check, and the write. Built outside, a user's edit landing while the
   * proposer waited for the lock would be undone by it — a removed line put back with no card.
   * The writes still compare the layer with what was read, for a layer with no lock to wait for.
   */
  async function decide(c: {
    scope: OrgRuleScope; projectKey: string | null; actor: string; byChat: string; label: string; text: string; reason: string;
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
    if (heldChangeLines(input.accepted, next)?.length === 0) return { status: "unchanged", layer: c.label };

    // A new line that orders an action, in a layer other chats read as PPM's own rules, waits for the
    // user; so does any new line with characters nobody can see, in any layer. Everything else is in
    // force at once. The writer's own layer is never asked about duties.
    let held: { reason: HeldReason; lines: string[]; detail?: string } | null = null;
    const addedAll = addedLinesWithHeading(input.accepted, next);
    const hidden = addedAll.filter((a) => hasHiddenCharacters(a.line)).map((a) => a.line);
    // The user asked to see every change first: all of it waits, nothing is judged or applied.
    const waitAll = deps.needsApproval?.() === true;
    if (waitAll) {
      const lines = addedAll.map((a) => a.line);
      held = { reason: "approval_required", lines: lines.length ? lines : linesRemovedSince(input.accepted, next) };
    } else if (scope.kind !== "self") {
      const visible = addedAll.filter((a) => !hasHiddenCharacters(a.line));
      const verdict = await checkForDuties(input.approved, visible, deps.ask, deps.checkTimeoutMs ?? RULES_CHECK_TIMEOUT_MS);
      if (!verdict.ok) held = { reason: verdict.reason, lines: [...verdict.lines, ...hidden], ...(verdict.reason === "check_failed" ? { detail: verdict.detail } : {}) };
    }
    if (!held && hidden.length > 0) held = { reason: "hidden_characters", lines: hidden };
    // With part of it held, the change keeps every line in force and only adds the lines that are
    // not held: a removed line may be the old wording of a held one, and dropping it now would leave
    // the layer with neither (a prohibition gone until the user approves its rewording).
    const applied = waitAll ? input.accepted : held ? keepAndAdd(input.accepted, linesAddedSince(input.accepted, next), held.lines) : next;
    const added = linesAddedSince(input.accepted, applied);
    const removed = linesRemovedSince(input.accepted, applied);
    const changesNow = added.length > 0 || removed.length > 0;
    // What is in force once this is written: the base a held part is drawn against.
    const inForce = changesNow ? applied : input.accepted;
    const hash = held ? proposalHash(scopeKey(scope), inForce, next) : null;
    if (held && before?.pendingHash === hash && !changesNow) return { status: "already_held", layer: c.label };

    // Checked before the file is touched: a file written for rules that then turn out to have moved
    // would be read as an edit of the manager's own at its next turn.
    const changedMeanwhile = () => new ProposeRefusal("The layer was changed while your lines were being checked. Read your rules again and propose again.");
    if (!unchangedStored(storedOf(scope) ?? EMPTY_RULES, before)) throw changedMeanwhile();
    if (managed && changesNow) {
      try { await managed.writeFile(applied); } catch (e) { throw new ProposeRefusal(`The rules could not be saved: ${(e as Error).message}`); }
    }
    let replaced: string | null = null;
    const stored = writeOrgRules({
      scope, change: held && !changesNow ? "ai_proposed" : "ai_added", actor: c.actor,
      next: (cur) => {
        if (!unchangedStored(cur, before)) return null;
        replaced = cur.pendingHash && cur.pendingHash !== hash ? cur.pendingHash : null;
        // Lines the AI deleted or rewrote leave what the user approved as well; what is left of it stays approved.
        return {
          ...cur,
          ...(changesNow ? { approved: cur.approved === null ? null : approvedLinesKept(cur.approved, applied), accepted: applied } : {}),
          proposed: held ? next : null,
          pendingHash: hash,
        };
      },
    });
    if (!stored) {
      if (managed && changesNow) await managed.writeFile(input.accepted).catch(() => {});
      throw changedMeanwhile();
    }
    // Whatever waited before was drawn against the old rules: its card has nothing left to decide.
    const withdrew = !!replaced;
    if (replaced) deps.emit({ type: "rules_change_withdrawn", layer: c.label, hash: replaced, why: "replaced" });
    const projectName = c.projectKey ? projectNameOfKey(env, c.projectKey) : null;
    if (changesNow) {
      deps.emit({
        type: "rules_layer_changed", layer: c.label, by: c.actor, byChat: c.byChat, projectName, projectKey: c.projectKey,
        added, removed, note: c.reason,
      });
    }
    if (!held || !hash) return { status: "applied", layer: c.label, added, removed, ...(withdrew ? { withdrew } : {}) };

    const diff: RulesChangeLine[] | null = heldChangeLines(inForce, next);
    if (managed) {
      deps.emit({
        type: "rules_loosen_pending", projectKey: c.projectKey!, projectName: managed.projectName, sessionId: managed.sessionId,
        hash, reason: held.reason, lines: held.lines, diff, note: c.reason, ...(held.detail ? { detail: held.detail } : {}),
      });
    } else {
      deps.emit({
        type: "rules_layer_pending", layer: c.label, by: c.actor, projectName, projectKey: c.projectKey, scope: { kind: scope.kind, id: scope.id },
        hash, reason: held.reason, lines: held.lines, diff, note: c.reason, ...(held.detail ? { detail: held.detail } : {}),
      });
    }
    return { status: "held", layer: c.label, reason: held.reason, hash, lines: held.lines, added, removed, ...(withdrew ? { withdrew } : {}) };
  }
}

export type RulesProposer = ReturnType<typeof createRulesProposer>;
