import type { Database } from "bun:sqlite";

/**
 * The agent org chart's tables (`shared/org.ts`): members, departments, the layered rules store
 * and its history. Every statement is `IF NOT EXISTS`, so running it twice is harmless, and each
 * runs in its own `exec`: bun:sqlite reports only the last statement's error of a batch.
 *
 * Session ids are stored as given and followed through `session_metadata.migrated_to` on read,
 * as `manager_chats` does. Projects are keyed by `projectKey` spelling.
 */
const STATEMENTS: readonly string[] = [
  `CREATE TABLE IF NOT EXISTS org_departments (
    id TEXT PRIMARY KEY,
    project_key TEXT NOT NULL,
    name TEXT NOT NULL,
    head_session_id TEXT,
    created_at INTEGER NOT NULL,
    archived_at INTEGER
  )`,
  `CREATE INDEX IF NOT EXISTS idx_org_departments_project ON org_departments(project_key)`,
  // One live department per name in a project; an archived one frees its name.
  `CREATE UNIQUE INDEX IF NOT EXISTS idx_org_departments_name
    ON org_departments(project_key, name COLLATE NOCASE) WHERE archived_at IS NULL`,
  `CREATE TABLE IF NOT EXISTS org_members (
    session_id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    project_key TEXT NOT NULL,
    title TEXT NOT NULL,
    icon TEXT NOT NULL,
    superior_session_id TEXT,
    department_id TEXT,
    created_by_kind TEXT NOT NULL CHECK (created_by_kind IN ('user','assistant','session')),
    created_by_session TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    archived_at INTEGER
  )`,
  `CREATE INDEX IF NOT EXISTS idx_org_members_project ON org_members(project_key)`,
  `CREATE INDEX IF NOT EXISTS idx_org_members_superior ON org_members(superior_session_id)`,
  `CREATE INDEX IF NOT EXISTS idx_org_members_department ON org_members(department_id)`,
  // One row per rules scope: the approved text, what PPM accepted on top of it, and a held change
  // waiting on the user, compared-and-set by `pending_hash`.
  `CREATE TABLE IF NOT EXISTS org_rules (
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global','project','dept','reports','self')),
    scope_id TEXT NOT NULL,
    approved TEXT,
    accepted TEXT,
    proposed TEXT,
    pending_hash TEXT,
    approved_at INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (scope_kind, scope_id)
  )`,
  `CREATE TABLE IF NOT EXISTS org_rules_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global','project','dept','reports','self')),
    scope_id TEXT NOT NULL,
    text TEXT NOT NULL,
    change TEXT NOT NULL CHECK (change IN ('user_edit','ai_added','ai_proposed','approved','declined','reverted','imported')),
    actor TEXT NOT NULL,
    at INTEGER NOT NULL
  )`,
  `CREATE INDEX IF NOT EXISTS idx_org_rules_history_scope ON org_rules_history(scope_kind, scope_id, at)`,
];

export function applyOrgSchema(database: Database): void {
  for (const sql of STATEMENTS) database.exec(sql);
}
