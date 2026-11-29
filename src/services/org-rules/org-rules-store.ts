/**
 * The layered rules store (`org_rules`, `org_rules_history`): every layer is read here and written
 * by ONE function, `writeOrgRules`, which changes the row and appends its history in one
 * transaction. A caller says what the next values are as a function of the current ones, so a
 * compare-and-set on `pending_hash` is just a `next` that returns null when the hash is not the
 * one held.
 *
 * The `project/<projectKey>` layer is also what a project's manager rules are. While the feature is
 * on, the manager reads it from here and is told it through the `org` entry; the old columns are
 * written in the same transaction (`org-rules-manager-columns.ts`) and are what the manager reads
 * again once the feature is off. The write function mirrors them whatever the switch says, so
 * neither side can be stale when the switch moves.
 */
import { getDb } from "../db.service.ts";
import { isOrgEnabled } from "../org/org-settings.ts";
import type { OrgRuleChange } from "../../shared/org.ts";
import { ORG_RULES_HISTORY_KEEP, ORG_RULES_HISTORY_LIMIT, type OrgRuleScope, type OrgRulesHistoryEntry } from "../../shared/org-rules.ts";
import { EMPTY_RULES, readManagerColumns, writeManagerColumns, type OrgRulesValues } from "./org-rules-manager-columns.ts";

export type { OrgRulesValues } from "./org-rules-manager-columns.ts";

interface Raw {
  scope_kind: OrgRuleScope["kind"];
  scope_id: string;
  approved: string | null;
  accepted: string | null;
  proposed: string | null;
  pending_hash: string | null;
  approved_at: number | null;
  updated_at: number;
}

export interface OrgRulesRow extends OrgRulesValues {
  scope: OrgRuleScope;
  updatedAt: number;
}

const toRow = (r: Raw): OrgRulesRow => ({
  scope: { kind: r.scope_kind, id: r.scope_id },
  approved: r.approved, accepted: r.accepted, proposed: r.proposed, pendingHash: r.pending_hash,
  approvedAt: r.approved_at, updatedAt: r.updated_at,
});

export const scopeKey = (scope: OrgRuleScope): string => `${scope.kind}/${scope.id}`;

export function readOrgRulesRow(scope: OrgRuleScope): OrgRulesRow | null {
  const row = getDb().query("SELECT * FROM org_rules WHERE scope_kind = ? AND scope_id = ?").get(scope.kind, scope.id) as Raw | null;
  return row ? toRow(row) : null;
}

/** Every stored layer, keyed `kind/id`, for a caller that merges many chats' rules in one go. */
export function readAllOrgRules(): Map<string, OrgRulesRow> {
  const rows = getDb().query("SELECT * FROM org_rules").all() as Raw[];
  return new Map(rows.map((r) => [scopeKey({ kind: r.scope_kind, id: r.scope_id }), toRow(r)]));
}

/**
 * A project's rules as its manager reads them: the org layer while the feature is on (the old
 * columns when it has no row yet), else the old columns. Null when the project has neither.
 */
export function readProjectRules(projectKey: string): OrgRulesValues | null {
  const columns = readManagerColumns(projectKey);
  if (!isOrgEnabled()) return columns;
  const row = readOrgRulesRow({ kind: "project", id: projectKey });
  // Only the five values: callers spread the answer into their own shapes.
  return row ? { approved: row.approved, accepted: row.accepted, proposed: row.proposed, pendingHash: row.pendingHash, approvedAt: row.approvedAt } : columns;
}

/** What a write starts from: the values the reader of this layer sees now. */
function currentValues(scope: OrgRuleScope): OrgRulesValues {
  if (scope.kind === "project") return readProjectRules(scope.id) ?? readOrgRulesRow(scope) ?? EMPTY_RULES;
  return readOrgRulesRow(scope) ?? EMPTY_RULES;
}

/** The text a history row records for a change. */
function historyText(change: OrgRuleChange, current: OrgRulesValues, next: OrgRulesValues): string {
  switch (change) {
    case "ai_added": return next.accepted ?? "";
    case "ai_proposed": return next.proposed ?? "";
    case "declined": return current.proposed ?? "";
    default: return next.approved ?? "";
  }
}

export interface OrgRulesWrite {
  scope: OrgRuleScope;
  change: OrgRuleChange;
  /** `user`, `ppm`, or the role of the AI that wrote it (`manager`). Only `user` may write the global layer. */
  actor: string;
  /** The values to store given the current ones, or null to change nothing (a stale hash, a no-op). */
  next(current: OrgRulesValues): OrgRulesValues | null;
  now?: number;
}

/**
 * Applies one change to one layer. Returns the stored values, or null when `next` declined.
 * The row, its history row and (for a project) the old manager columns change together or not at all.
 */
export function writeOrgRules(input: OrgRulesWrite): OrgRulesValues | null {
  const { scope, change, actor } = input;
  if (scope.kind === "global" && actor !== "user") throw new Error("The global rules are the user's alone");
  const now = input.now ?? Date.now();
  const db = getDb();
  return db.transaction(() => {
    const current = currentValues(scope);
    const next = input.next(current);
    if (!next) return null;
    db.query(
      `INSERT INTO org_rules (scope_kind, scope_id, approved, accepted, proposed, pending_hash, approved_at, updated_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT(scope_kind, scope_id) DO UPDATE SET approved = excluded.approved, accepted = excluded.accepted,
         proposed = excluded.proposed, pending_hash = excluded.pending_hash, approved_at = excluded.approved_at,
         updated_at = excluded.updated_at`,
    ).run(scope.kind, scope.id, next.approved, next.accepted, next.proposed, next.pendingHash, next.approvedAt, now);
    db.query("INSERT INTO org_rules_history (scope_kind, scope_id, text, change, actor, at) VALUES (?, ?, ?, ?, ?, ?)")
      .run(scope.kind, scope.id, historyText(change, current, next), change, actor, now);
    // Each AI addition stores the whole text, so a layer keeps only its latest rows.
    db.query(
      `DELETE FROM org_rules_history WHERE scope_kind = ? AND scope_id = ? AND id NOT IN
        (SELECT id FROM org_rules_history WHERE scope_kind = ? AND scope_id = ? ORDER BY at DESC, id DESC LIMIT ?)`,
    ).run(scope.kind, scope.id, scope.kind, scope.id, ORG_RULES_HISTORY_KEEP);
    if (scope.kind === "project") writeManagerColumns(scope.id, next);
    return next;
  })();
}

interface RawHistory {
  id: number;
  scope_kind: OrgRuleScope["kind"];
  scope_id: string;
  text: string;
  change: OrgRulesHistoryEntry["change"];
  actor: string;
  at: number;
}

const toHistory = (r: RawHistory): OrgRulesHistoryEntry => ({
  id: r.id, scope: { kind: r.scope_kind, id: r.scope_id }, text: r.text, change: r.change, actor: r.actor, at: r.at,
});

/** A layer's history, newest first. */
export function readOrgRulesHistory(scope: OrgRuleScope, limit = ORG_RULES_HISTORY_LIMIT): OrgRulesHistoryEntry[] {
  return (getDb().query(
    "SELECT * FROM org_rules_history WHERE scope_kind = ? AND scope_id = ? ORDER BY at DESC, id DESC LIMIT ?",
  ).all(scope.kind, scope.id, limit) as RawHistory[]).map(toHistory);
}
