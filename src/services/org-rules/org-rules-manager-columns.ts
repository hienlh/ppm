/**
 * The five manager-rules values as the old columns hold them: on a project's `manager_chats` row,
 * or on its `manager_project_settings` row while it has no manager (migrations 64 and 67). The
 * project layer of the org rules mirrors them, and every write goes to both places through
 * `writeOrgRules`, so switching the feature off finds the columns already current.
 */
import { getDb } from "../db.service.ts";

export interface OrgRulesValues {
  approved: string | null;
  accepted: string | null;
  proposed: string | null;
  pendingHash: string | null;
  approvedAt: number | null;
}

export const EMPTY_RULES: OrgRulesValues = { approved: null, accepted: null, proposed: null, pendingHash: null, approvedAt: null };

interface Raw {
  rules_approved: string | null;
  rules_accepted: string | null;
  rules_proposed: string | null;
  rules_pending_hash: string | null;
  rules_approved_at: number | null;
}

const COLUMNS = "rules_approved, rules_accepted, rules_proposed, rules_pending_hash, rules_approved_at";
const TABLES = ["manager_chats", "manager_project_settings"] as const;

const toValues = (r: Raw): OrgRulesValues => ({
  approved: r.rules_approved, accepted: r.rules_accepted, proposed: r.rules_proposed,
  pendingHash: r.rules_pending_hash, approvedAt: r.rules_approved_at,
});

/** The project's rules as the old columns hold them; null when the project has neither row. */
export function readManagerColumns(projectKey: string): OrgRulesValues | null {
  for (const table of TABLES) {
    const row = getDb().query(`SELECT ${COLUMNS} FROM ${table} WHERE project_key = ?`).get(projectKey) as Raw | null;
    if (row) return toValues(row);
  }
  return null;
}

/** Whether the project has a manager row (the only place a manager's rules are in force). */
export function hasManagerRow(projectKey: string): boolean {
  return getDb().query("SELECT 1 FROM manager_chats WHERE project_key = ?").get(projectKey) != null;
}

/** Writes the values to the project's row in the old columns; false when it has neither row. */
export function writeManagerColumns(projectKey: string, v: OrgRulesValues): boolean {
  for (const table of TABLES) {
    const changed = getDb().query(
      `UPDATE ${table} SET rules_approved = ?, rules_accepted = ?, rules_proposed = ?, rules_pending_hash = ?, rules_approved_at = ?
       WHERE project_key = ?`,
    ).run(v.approved, v.accepted, v.proposed, v.pendingHash, v.approvedAt, projectKey).changes;
    if (changed > 0) return true;
  }
  return false;
}
