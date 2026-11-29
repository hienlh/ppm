/**
 * Migration 88: copy every project's manager rules into the `project/<projectKey>` layer of
 * `org_rules`, then check the copy.
 *
 * It copies, it does not move: the five values (`approved`, `accepted`, `proposed`,
 * `pending_hash`, `approved_at`) of each `manager_chats` row and each `manager_project_settings`
 * row (a project that changed manager) land unchanged, a change held for the user keeps its hash,
 * and the old columns stay as they are. A project with no rules yet is copied too, as five empty
 * values. Right after copying, each project's `approved`, `accepted` and `proposed` are hashed on
 * both sides and compared; any difference throws, naming the project, and because the caller runs
 * this inside one transaction nothing of the copy is kept and the database stays at schema 87.
 * The one exception is a project that already has a different layer row: that row is kept and a
 * warning is logged, since a database that cannot open is worse than a layer nobody copied over.
 *
 * Depends on nothing but the database it is given: migrations run before the rest of PPM can read it.
 */
import type { Database } from "bun:sqlite";
import { createHash } from "node:crypto";

interface RulesRow {
  project_key: string;
  rules_approved: string | null;
  rules_accepted: string | null;
  rules_proposed: string | null;
  rules_pending_hash: string | null;
  rules_approved_at: number | null;
}

interface OrgRow {
  approved: string | null;
  accepted: string | null;
  proposed: string | null;
  pending_hash: string | null;
  approved_at: number | null;
}

const COLUMNS = "project_key, rules_approved, rules_accepted, rules_proposed, rules_pending_hash, rules_approved_at";

/** A value's fingerprint: an absent value differs from an empty one. */
const fingerprint = (value: string | null): string =>
  value === null ? "null" : `text:${createHash("sha256").update(value, "utf8").digest("hex")}`;

/** Every project's stored rules: its manager's row, else the settings kept since its last manager. */
function projectRulesRows(database: Database): RulesRow[] {
  const byKey = new Map<string, RulesRow>();
  for (const table of ["manager_project_settings", "manager_chats"]) {
    for (const row of database.query(`SELECT ${COLUMNS} FROM ${table}`).all() as RulesRow[]) byKey.set(row.project_key, row);
  }
  return [...byKey.values()];
}

/** Copies and verifies; throws on the first project whose three texts do not match. Returns how many projects were copied. */
export function copyManagerRulesToOrgRules(database: Database, now: number = Date.now(), warn: (message: string) => void = () => {}): number {
  const allRows = projectRulesRows(database);
  // A project that already has a layer row (nothing writes one before this migration, so a dev
  // database or a hand edit) keeps it as it is: PPM must still start. It is not copied over or checked.
  const rows: RulesRow[] = [];
  for (const r of allRows) {
    const existing = database.query("SELECT approved, accepted, proposed, pending_hash, approved_at FROM org_rules WHERE scope_kind = 'project' AND scope_id = ?").get(r.project_key) as OrgRow | null;
    if (existing && (existing.approved !== r.rules_approved || existing.accepted !== r.rules_accepted || existing.proposed !== r.rules_proposed
      || existing.pending_hash !== r.rules_pending_hash || existing.approved_at !== r.rules_approved_at)) {
      warn(`Migration 88 left the existing rules layer of project ${r.project_key} as it is: it differs from the manager rules columns`);
      continue;
    }
    rows.push(r);
  }
  const insert = database.query(
    `INSERT OR IGNORE INTO org_rules (scope_kind, scope_id, approved, accepted, proposed, pending_hash, approved_at, updated_at)
     VALUES ('project', ?, ?, ?, ?, ?, ?, ?)`,
  );
  const history = database.query(
    "INSERT INTO org_rules_history (scope_kind, scope_id, text, change, actor, at) VALUES ('project', ?, ?, 'imported', 'ppm', ?)",
  );
  for (const r of rows) {
    const copied = insert.run(r.project_key, r.rules_approved, r.rules_accepted, r.rules_proposed, r.rules_pending_hash, r.rules_approved_at, now).changes;
    if (copied > 0 && r.rules_approved !== null) history.run(r.project_key, r.rules_approved, now);
  }
  const read = database.query("SELECT approved, accepted, proposed, pending_hash, approved_at FROM org_rules WHERE scope_kind = 'project' AND scope_id = ?");
  for (const r of rows) {
    const copy = read.get(r.project_key) as OrgRow | null;
    const differs: string[] = [];
    if (!copy) differs.push("missing");
    else {
      if (fingerprint(copy.approved) !== fingerprint(r.rules_approved)) differs.push("approved");
      if (fingerprint(copy.accepted) !== fingerprint(r.rules_accepted)) differs.push("accepted");
      if (fingerprint(copy.proposed) !== fingerprint(r.rules_proposed)) differs.push("proposed");
      if (copy.pending_hash !== r.rules_pending_hash) differs.push("pending hash");
      if (copy.approved_at !== r.rules_approved_at) differs.push("approval time");
    }
    if (differs.length > 0) {
      throw new Error(`Migration 88 stopped: the rules of project ${r.project_key} differ after the copy (${differs.join(", ")})`);
    }
  }
  return rows.length;
}
