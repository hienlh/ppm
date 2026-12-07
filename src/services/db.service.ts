import { Database, type SQLQueryBindings } from "bun:sqlite";
import { dirname, join, resolve } from "node:path";
import { mkdirSync, existsSync, statSync } from "node:fs";
import { encrypt, decrypt } from "../lib/account-crypto.ts";
import { getPpmDir } from "./ppm-dir.ts";
import { assertProdDbAccessAllowed } from "./prod-db-guard.ts";
import { backupDbSync } from "./db-backup/db-backup-sync.ts";
import type { DbType } from "../shared/db-types.ts";
import type { StoredConnectionConfig } from "../shared/db-connection-config.ts";
import { createLogger } from "./logger.ts";
import { widenCheckConstraint } from "./db-widen-check-constraint.ts";
import { backfillScheduleCreators } from "./schedule-creator-backfill.ts";
import { applyPpmTasksSchema, applyPpmTasksSnoozeSchema } from "./ppm-tasks/ppm-tasks-schema.ts";
import { applyPeerConnectionsSchema } from "./peer-connections/peer-connections-schema.ts";
import { applyOrgSchema } from "./org/org-schema.ts";
import { applyInstallMilestonesSchema } from "./install-milestones-schema.ts";
import { copyManagerRulesToOrgRules } from "./org-rules/org-rules-manager-import.ts";

const log = createLogger("db");
const proxyLog = createLogger("proxy");
// Must equal the last `PRAGMA user_version` below: the pre-migration snapshot is skipped for
// any database already at this version, so a stale value silently drops that backup.
export const CURRENT_SCHEMA_VERSION = 90;

let db: Database | null = null;
let dbProfile: string | null = null;

/** Set DB profile before first access. "dev" → ppm.dev.db, null → ppm.db */
export function setDbProfile(profile: string | null): void {
  if (db) throw new Error("Cannot change DB profile after DB is open");
  dbProfile = profile;
}

/** The database profile in force; null for the default `ppm.db`. */
export function getDbProfile(): string | null {
  return dbProfile;
}

/** Absolute path of the active database file, honouring the dev profile. */
export function getDbPath(): string {
  if (dbProfile) return resolve(getPpmDir(), `ppm.${dbProfile}.db`);
  return resolve(getPpmDir(), "ppm.db");
}

/** Get or create the singleton DB instance (lazy init) */
export function getDb(): Database {
  if (db) return db;
  // Checked before anything is created on disk: an unsanctioned caller must not
  // even leave a ~/.ppm behind, let alone open the production database. Tests
  // and other isolated callers never reach this -- setDb() short-circuits above,
  // and PPM_HOME clears the guard.
  assertProdDbAccessAllowed(getDbPath());
  const path = getDbPath();
  let version = -1;
  try {
    const ppmDir = getPpmDir();
    if (!existsSync(ppmDir)) mkdirSync(ppmDir, { recursive: true });
    db = new Database(path);
    applyDbPragmas(db);
    version = (db.query("PRAGMA user_version").get() as { user_version: number }).user_version;
    if (version > CURRENT_SCHEMA_VERSION) {
      log.warn(`${path} is at schema v${version}, newer than this version of PPM knows (v${CURRENT_SCHEMA_VERSION}) — was PPM downgraded?`);
    }
    backupBeforeMigrations(db);
    const started = performance.now();
    runMigrations(db);
    const ms = Math.round(performance.now() - started);
    if (version === 0) log.info(`Created ${path} (schema v${CURRENT_SCHEMA_VERSION})`);
    else if (version < CURRENT_SCHEMA_VERSION) log.info(`Migrated ${path} from schema v${version} to v${CURRENT_SCHEMA_VERSION} in ${ms} ms`);
    compactIfMostlyFree(db, path);
  } catch (e) {
    // Nothing runs without this file: config, projects, sessions and accounts all live in it.
    log.fatal(`Cannot open the app database ${path}${version >= 0 ? ` (schema v${version}, this version expects v${CURRENT_SCHEMA_VERSION})` : ""}:`, e);
    throw e;
  }
  return db;
}

/**
 * Snapshot the database before a schema migration rewrites it.
 *
 * Migrations are the riskiest write PPM makes to its own store: they run
 * automatically on every open, and a crash partway through — or an older
 * binary opening a newer schema — leaves a file no later version can read.
 * The hourly snapshot is not enough on its own, because a migration can land
 * within the same hour as the last one.
 *
 * Deliberately synchronous and best-effort: a failure to snapshot must never
 * stop the server from booting, and must never mask the migration error that
 * follows it.
 */
function backupBeforeMigrations(database: Database): void {
  const row = database.query("PRAGMA user_version").get() as { user_version: number };
  if (row.user_version >= CURRENT_SCHEMA_VERSION) return;
  if (row.user_version === 0) return; // brand-new database — nothing to lose yet
  try {
    const result = backupDbSync("premigrate", { sourceDb: database, dbPath: getDbPath() });
    log.info(`Pre-migration snapshot: ${result.path} (${(result.bytes / 1_048_576).toFixed(1)} MB)`);
  } catch (e: any) {
    log.error(`Pre-migration snapshot FAILED (continuing): ${e?.message ?? e}`);
  }
}

/** Below this much free space a rebuild is not worth the wait at startup. */
const COMPACT_MIN_FREE_BYTES = 4 * 1_048_576;

/**
 * Give the file back the pages a dropped table left free, when most of the file is free pages.
 * Migration 59 dropped `session_logs`, which on a long-lived install was 99% of the file; without
 * this the file keeps its old size, because SQLite only reuses free pages for later writes.
 * Snapshots are taken with `VACUUM INTO`, so they shrink either way — this is for `ppm.db` itself.
 *
 * Decided from the free-page count on every open rather than from a flag set by the migration, so a
 * rebuild that failed (another process holding the write lock, say) is retried at the next start
 * instead of never. An ordinary database has next to no free pages and pays one pragma read.
 *
 * `VACUUM` cannot run inside a transaction, which is why it is here and not in the migration.
 * Under WAL it writes the rebuilt database into the `-wal` file, so a `TRUNCATE` checkpoint
 * follows to move it back and shrink both files. Best-effort like the pre-migration snapshot: a
 * failure only means the file stays large, so it is logged and the open goes on. Exported for a test.
 */
export function compactIfMostlyFree(database: Database, path: string): void {
  let freeBytes = 0;
  try {
    const pageSize = (database.query("PRAGMA page_size").get() as { page_size: number }).page_size;
    const pages = (database.query("PRAGMA page_count").get() as { page_count: number }).page_count;
    const free = (database.query("PRAGMA freelist_count").get() as { freelist_count: number }).freelist_count;
    freeBytes = free * pageSize;
    if (freeBytes < COMPACT_MIN_FREE_BYTES || free * 2 < pages) return;
  } catch {
    return;
  }
  const before = fileSizeWithWal(path);
  const started = performance.now();
  try {
    database.exec("VACUUM");
    const checkpoint = database.query("PRAGMA wal_checkpoint(TRUNCATE)").get() as { busy: number } | null;
    const ms = Math.round(performance.now() - started);
    const after = fileSizeWithWal(path);
    log.info(`Compacted ${path} (${formatMb(freeBytes)} of free pages): ${formatMb(before)} → ${formatMb(after)} in ${ms} ms`
      + (checkpoint?.busy ? " (checkpoint busy: the file shrinks at a later checkpoint)" : ""));
  } catch (e) {
    const ms = Math.round(performance.now() - started);
    log.error(`VACUUM of ${path} failed after ${ms} ms (continuing; the file keeps its size, ${formatMb(before)}, and is retried at the next start):`, e);
  }
}

/** Size of a SQLite file plus its `-wal`, 0 for either that does not exist. */
export function fileSizeWithWal(path: string): number {
  let total = 0;
  for (const p of [path, `${path}-wal`]) {
    try { total += statSync(p).size; } catch { /* missing */ }
  }
  return total;
}

function formatMb(bytes: number): string {
  return `${(bytes / 1_048_576).toFixed(1)} MB`;
}

/**
 * The pragmas every PPM connection to this database needs.
 *
 * `busy_timeout` is the one with a story. SQLite's default is to fail a
 * contended lock INSTANTLY — measured, 0ms to `SQLiteError: database is
 * locked` — and PPM routinely has two processes on this file for a moment: a
 * `systemctl restart` starts the new supervisor while the outgoing server is
 * still committing and checkpointing, which for a 300MB database is over a
 * second. That single throw arrived as an unhandled rejection inside
 * supervisor startup, which then stopped before spawning the edge forwarder —
 * so PPM ran with nothing listening on its public port. 5s rather than the
 * query audit's 2s: one snapshot of this database measures ~1.2s, so the wait
 * has to cover a checkpoint plus whatever writes queued behind it.
 */
export function applyDbPragmas(database: Database): void {
  database.exec("PRAGMA journal_mode = WAL");
  database.exec("PRAGMA busy_timeout = 5000");
  database.exec("PRAGMA foreign_keys = ON");
}

/** Close the DB (for graceful shutdown or tests) */
export function closeDb(): void {
  if (db) { db.close(); db = null; }
}

/** For tests: open an isolated in-memory DB with schema applied */
export function openTestDb(): Database {
  const testDb = new Database(":memory:");
  applyDbPragmas(testDb);
  runMigrations(testDb);
  return testDb;
}

/** Override the singleton with a custom DB instance (for tests) */
export function setDb(instance: Database): void {
  if (db) db.close();
  db = instance;
}

// ---------------------------------------------------------------------------
// Schema migrations
// ---------------------------------------------------------------------------

/** Exported so a test can drive an upgrade from a specific older version. */
export function runMigrations(database: Database): void {
  const row = database.query("PRAGMA user_version").get() as { user_version: number };
  const current = row.user_version;

  if (current < 1) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS config (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL,
        updated_at TEXT DEFAULT (datetime('now'))
      );

      CREATE TABLE IF NOT EXISTS projects (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        path TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL UNIQUE,
        color TEXT,
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at TEXT DEFAULT (datetime('now'))
      );

      CREATE TABLE IF NOT EXISTS session_map (
        ppm_id TEXT PRIMARY KEY,
        sdk_id TEXT NOT NULL,
        project_name TEXT,
        created_at TEXT DEFAULT (datetime('now'))
      );

      CREATE TABLE IF NOT EXISTS usage_history (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        cost_usd REAL,
        input_tokens INTEGER,
        output_tokens INTEGER,
        model TEXT,
        session_id TEXT,
        project_name TEXT,
        five_hour_pct REAL,
        weekly_pct REAL,
        recorded_at TEXT DEFAULT (datetime('now'))
      );

      CREATE INDEX IF NOT EXISTS idx_usage_session ON usage_history(session_id);
      CREATE INDEX IF NOT EXISTS idx_usage_recorded ON usage_history(recorded_at);
      CREATE INDEX IF NOT EXISTS idx_projects_sort ON projects(sort_order);

      PRAGMA user_version = 1;
    `);
  }

  if (current < 2) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS connections (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        type TEXT NOT NULL CHECK(type IN ('sqlite', 'postgres')),
        name TEXT NOT NULL UNIQUE,
        connection_config TEXT NOT NULL,
        group_name TEXT,
        color TEXT,
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at TEXT DEFAULT (datetime('now')),
        updated_at TEXT DEFAULT (datetime('now'))
      );

      CREATE INDEX IF NOT EXISTS idx_connections_type ON connections(type);
      CREATE INDEX IF NOT EXISTS idx_connections_group ON connections(group_name);

      PRAGMA user_version = 2;
    `);
  }

  if (current < 3) {
    // Add readonly column (safe-by-default: 1 = block writes, UI-only toggle)
    try {
      database.exec(`ALTER TABLE connections ADD COLUMN readonly INTEGER NOT NULL DEFAULT 1`);
    } catch {
      // Column may already exist (fresh DB created in this session)
    }

    database.exec(`
      CREATE TABLE IF NOT EXISTS connection_table_cache (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        connection_id INTEGER NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
        table_name TEXT NOT NULL,
        schema_name TEXT NOT NULL DEFAULT 'public',
        row_count INTEGER NOT NULL DEFAULT 0,
        cached_at TEXT DEFAULT (datetime('now')),
        UNIQUE(connection_id, schema_name, table_name)
      );

      CREATE INDEX IF NOT EXISTS idx_table_cache_conn ON connection_table_cache(connection_id);

      PRAGMA user_version = 3;
    `);
  }

  if (current < 4) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS claude_limit_snapshots (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        five_hour_util REAL,
        five_hour_resets_at TEXT,
        weekly_util REAL,
        weekly_resets_at TEXT,
        weekly_opus_util REAL,
        weekly_opus_resets_at TEXT,
        weekly_sonnet_util REAL,
        weekly_sonnet_resets_at TEXT,
        recorded_at TEXT DEFAULT (datetime('now'))
      );

      CREATE INDEX IF NOT EXISTS idx_limit_snapshots_recorded ON claude_limit_snapshots(recorded_at);

      PRAGMA user_version = 4;
    `);
  }

  if (current < 5) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS accounts (
        id TEXT PRIMARY KEY,
        label TEXT,
        email TEXT,
        access_token TEXT NOT NULL,
        refresh_token TEXT NOT NULL,
        expires_at INTEGER,
        status TEXT NOT NULL DEFAULT 'active',
        cooldown_until INTEGER,
        priority INTEGER NOT NULL DEFAULT 0,
        total_requests INTEGER NOT NULL DEFAULT 0,
        last_used_at INTEGER,
        created_at INTEGER NOT NULL DEFAULT (unixepoch())
      );

      CREATE INDEX IF NOT EXISTS idx_accounts_status ON accounts(status);

      PRAGMA user_version = 5;
    `);
  }

  if (current < 6) {
    database.exec(`
      ALTER TABLE claude_limit_snapshots ADD COLUMN account_id TEXT;
      CREATE INDEX IF NOT EXISTS idx_limit_snapshots_account ON claude_limit_snapshots(account_id);
      PRAGMA user_version = 6;
    `);
  }

  if (current < 7) {
    try {
      database.exec(`ALTER TABLE accounts ADD COLUMN profile_json TEXT`);
    } catch {
      // Column may already exist
    }
    database.exec(`PRAGMA user_version = 7`);
  }

  if (current < 8) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS mcp_servers (
        name TEXT PRIMARY KEY,
        transport TEXT NOT NULL DEFAULT 'stdio',
        config TEXT NOT NULL,
        created_at TEXT DEFAULT (datetime('now')),
        updated_at TEXT DEFAULT (datetime('now'))
      );

      CREATE TABLE IF NOT EXISTS session_titles (
        session_id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        updated_at TEXT DEFAULT (datetime('now'))
      );

      PRAGMA user_version = 8;
    `);
  }

  if (current < 9) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS session_pins (
        session_id TEXT PRIMARY KEY,
        pinned_at TEXT DEFAULT (datetime('now'))
      );

      PRAGMA user_version = 9;
    `);
  }

  if (current < 10) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS workspace_state (
        project_name TEXT PRIMARY KEY,
        layout_json  TEXT NOT NULL,
        updated_at   TEXT NOT NULL DEFAULT (datetime('now'))
      );

      PRAGMA user_version = 10;
    `);
  }

  if (current < 11) {
    try {
      database.exec(`ALTER TABLE session_map ADD COLUMN project_path TEXT`);
    } catch {
      // Column may already exist
    }
    // Backfill project_path from projects table where project_name matches
    database.exec(`
      UPDATE session_map SET project_path = (
        SELECT path FROM projects WHERE projects.name = session_map.project_name
      ) WHERE project_path IS NULL AND project_name IS NOT NULL
    `);
    database.exec(`PRAGMA user_version = 11`);
  }

  if (current < 12) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS extensions (
        id TEXT PRIMARY KEY,
        version TEXT NOT NULL,
        display_name TEXT,
        description TEXT,
        icon TEXT,
        enabled INTEGER DEFAULT 1,
        manifest TEXT NOT NULL,
        installed_at TEXT DEFAULT (datetime('now')),
        updated_at TEXT DEFAULT (datetime('now'))
      );

      CREATE TABLE IF NOT EXISTS extension_storage (
        ext_id TEXT NOT NULL,
        scope TEXT NOT NULL,
        key TEXT NOT NULL,
        value TEXT,
        PRIMARY KEY (ext_id, scope, key),
        FOREIGN KEY (ext_id) REFERENCES extensions(id) ON DELETE CASCADE
      );

      PRAGMA user_version = 12;
    `);
  }

  if (current < 13) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS clawbot_sessions (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        telegram_chat_id TEXT NOT NULL,
        session_id TEXT NOT NULL,
        provider_id TEXT NOT NULL DEFAULT 'claude',
        project_name TEXT NOT NULL,
        project_path TEXT NOT NULL,
        is_active INTEGER NOT NULL DEFAULT 1,
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        last_message_at INTEGER NOT NULL DEFAULT (unixepoch())
      );

      CREATE INDEX IF NOT EXISTS idx_clawbot_sessions_chat
        ON clawbot_sessions(telegram_chat_id, is_active);
      CREATE INDEX IF NOT EXISTS idx_clawbot_sessions_session
        ON clawbot_sessions(session_id);

      CREATE TABLE IF NOT EXISTS clawbot_memories (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project TEXT NOT NULL,
        content TEXT NOT NULL,
        category TEXT NOT NULL DEFAULT 'fact',
        importance REAL NOT NULL DEFAULT 1.0,
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
        session_id TEXT,
        superseded_by INTEGER REFERENCES clawbot_memories(id)
      );

      CREATE INDEX IF NOT EXISTS idx_clawbot_memories_project
        ON clawbot_memories(project, superseded_by);
      CREATE INDEX IF NOT EXISTS idx_clawbot_memories_importance
        ON clawbot_memories(importance DESC);

      CREATE VIRTUAL TABLE IF NOT EXISTS clawbot_memories_fts USING fts5(
        content,
        content='clawbot_memories',
        content_rowid='id'
      );

      -- FTS5 sync triggers
      CREATE TRIGGER IF NOT EXISTS clawbot_memories_ai AFTER INSERT ON clawbot_memories BEGIN
        INSERT INTO clawbot_memories_fts(rowid, content) VALUES (new.id, new.content);
      END;

      CREATE TRIGGER IF NOT EXISTS clawbot_memories_ad AFTER DELETE ON clawbot_memories BEGIN
        INSERT INTO clawbot_memories_fts(clawbot_memories_fts, rowid, content) VALUES('delete', old.id, old.content);
      END;

      CREATE TRIGGER IF NOT EXISTS clawbot_memories_au AFTER UPDATE ON clawbot_memories BEGIN
        INSERT INTO clawbot_memories_fts(clawbot_memories_fts, rowid, content) VALUES('delete', old.id, old.content);
        INSERT INTO clawbot_memories_fts(rowid, content) VALUES (new.id, new.content);
      END;

      CREATE TABLE IF NOT EXISTS clawbot_paired_chats (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        telegram_chat_id TEXT NOT NULL UNIQUE,
        telegram_user_id TEXT,
        display_name TEXT,
        pairing_code TEXT,
        status TEXT NOT NULL DEFAULT 'pending',
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        approved_at INTEGER
      );

      CREATE INDEX IF NOT EXISTS idx_clawbot_paired_status
        ON clawbot_paired_chats(status);

      PRAGMA user_version = 13;
    `);
  }

  if (current < 14) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS bot_tasks (
        id TEXT PRIMARY KEY,
        chat_id TEXT NOT NULL,
        project_name TEXT NOT NULL,
        project_path TEXT NOT NULL,
        prompt TEXT NOT NULL,
        status TEXT NOT NULL DEFAULT 'pending',
        result_summary TEXT,
        result_full TEXT,
        session_id TEXT,
        error TEXT,
        reported INTEGER NOT NULL DEFAULT 0,
        timeout_ms INTEGER DEFAULT 900000,
        created_at INTEGER NOT NULL DEFAULT (unixepoch()),
        started_at INTEGER,
        completed_at INTEGER
      );

      CREATE INDEX IF NOT EXISTS idx_bot_tasks_status ON bot_tasks(status);
      CREATE INDEX IF NOT EXISTS idx_bot_tasks_chat ON bot_tasks(chat_id, created_at DESC);

      PRAGMA user_version = 14;
    `);
  }

  if (current < 15) {
    // Encrypt all existing plaintext connection_config values
    const rows = database.query("SELECT id, connection_config FROM connections").all() as { id: number; connection_config: string }[];
    for (const row of rows) {
      try {
        // Try decrypting — if it works, already encrypted
        decrypt(row.connection_config);
      } catch {
        // Plaintext — encrypt it
        const encrypted = encrypt(row.connection_config);
        database.query("UPDATE connections SET connection_config = ? WHERE id = ?").run(encrypted, row.id);
      }
    }
    database.exec("PRAGMA user_version = 15");
  }

  if (current < 16) {
    // Create session_metadata table — replaces dual-ID session_map system.
    // Session ID is now always the SDK session ID (no more ppmId vs sdkId).
    database.exec(`
      CREATE TABLE IF NOT EXISTS session_metadata (
        session_id TEXT PRIMARY KEY,
        project_name TEXT,
        project_path TEXT,
        created_at TEXT DEFAULT (datetime('now'))
      );
    `);
    // Migrate existing data from session_map: use sdk_id as the canonical session_id.
    // Also migrate session_titles and session_pins that used old ppm_id keys.
    try {
      const rows = database.query("SELECT ppm_id, sdk_id, project_name, project_path FROM session_map").all() as
        { ppm_id: string; sdk_id: string; project_name: string | null; project_path: string | null }[];
      for (const row of rows) {
        const canonicalId = row.sdk_id || row.ppm_id;
        // Insert into session_metadata using canonical SDK ID
        database.query(
          "INSERT OR IGNORE INTO session_metadata (session_id, project_name, project_path) VALUES (?, ?, ?)",
        ).run(canonicalId, row.project_name, row.project_path);
        // Migrate session_titles from ppm_id to sdk_id if they differ
        if (row.ppm_id !== row.sdk_id) {
          const titleRow = database.query("SELECT title FROM session_titles WHERE session_id = ?").get(row.ppm_id) as { title: string } | null;
          if (titleRow) {
            database.query(
              "INSERT OR IGNORE INTO session_titles (session_id, title, updated_at) VALUES (?, ?, datetime('now'))",
            ).run(canonicalId, titleRow.title);
            // Remove orphaned ppm_id entry
            database.query("DELETE FROM session_titles WHERE session_id = ?").run(row.ppm_id);
          }
          // Migrate session_pins from ppm_id to sdk_id
          const pinRow = database.query("SELECT 1 FROM session_pins WHERE session_id = ?").get(row.ppm_id);
          if (pinRow) {
            database.query("INSERT OR IGNORE INTO session_pins (session_id) VALUES (?)").run(canonicalId);
            // Remove orphaned ppm_id entry
            database.query("DELETE FROM session_pins WHERE session_id = ?").run(row.ppm_id);
          }
        }
      }
    } catch (e) {
      // user_version still moves to 16 below, so these titles and pins are never retried.
      log.error(`Migration v16 (session_map → SDK ids) failed, its rows were not migrated: ${(e as Error).message}`);
    }
    database.exec("PRAGMA user_version = 16");
  }

  if (current < 17) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS slash_recents (
        project_path TEXT NOT NULL,
        item_name    TEXT NOT NULL,
        item_type    TEXT NOT NULL,
        used_at      INTEGER NOT NULL,
        use_count    INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (project_path, item_name, item_type)
      );
      PRAGMA user_version = 17;
    `);
  }

  if (current < 18) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS jira_config (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project_id INTEGER UNIQUE REFERENCES projects(id) ON DELETE CASCADE,
        base_url TEXT NOT NULL,
        email TEXT NOT NULL,
        api_token_encrypted TEXT NOT NULL,
        created_at TEXT DEFAULT (datetime('now'))
      );

      CREATE TABLE IF NOT EXISTS jira_watchers (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        jira_config_id INTEGER NOT NULL REFERENCES jira_config(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        jql TEXT NOT NULL,
        prompt_template TEXT,
        enabled INTEGER NOT NULL DEFAULT 1,
        mode TEXT NOT NULL DEFAULT 'debug',
        interval_ms INTEGER NOT NULL DEFAULT 120000,
        last_polled_at TEXT,
        created_at TEXT DEFAULT (datetime('now'))
      );
      CREATE INDEX IF NOT EXISTS idx_jira_watchers_config
        ON jira_watchers(jira_config_id);
      CREATE INDEX IF NOT EXISTS idx_jira_watchers_enabled
        ON jira_watchers(enabled);

      CREATE TABLE IF NOT EXISTS jira_watch_results (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        watcher_id INTEGER REFERENCES jira_watchers(id) ON DELETE CASCADE,
        issue_key TEXT NOT NULL,
        issue_summary TEXT,
        issue_updated TEXT,
        session_id TEXT,
        status TEXT NOT NULL DEFAULT 'pending',
        ai_summary TEXT,
        source TEXT NOT NULL DEFAULT 'watcher',
        deleted INTEGER NOT NULL DEFAULT 0,
        created_at TEXT DEFAULT (datetime('now')),
        UNIQUE(watcher_id, issue_key, issue_updated)
      );
      CREATE INDEX IF NOT EXISTS idx_jira_results_watcher
        ON jira_watch_results(watcher_id, deleted);
      CREATE INDEX IF NOT EXISTS idx_jira_results_status
        ON jira_watch_results(status);

      PRAGMA user_version = 18;
    `);
  }

  if (current < 19) {
    database.exec(`
      ALTER TABLE jira_watch_results ADD COLUMN read_at TEXT;
      ALTER TABLE jira_watch_results ADD COLUMN triggered_by TEXT DEFAULT 'auto';
      -- Cleanup stale running results from bot_task era
      UPDATE jira_watch_results SET status = 'failed', ai_summary = 'Stale: migrated from bot_task flow' WHERE status = 'running';
      -- Index for unread count query (status='done' AND read_at IS NULL AND deleted=0)
      CREATE INDEX IF NOT EXISTS idx_jira_results_unread
        ON jira_watch_results(status, read_at) WHERE deleted = 0;
      PRAGMA user_version = 19;
    `);
  }

  if (current < 20) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS project_tags (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        project_path TEXT NOT NULL,
        name TEXT NOT NULL,
        color TEXT NOT NULL,
        sort_order INTEGER NOT NULL DEFAULT 0,
        created_at TEXT DEFAULT (datetime('now')),
        UNIQUE(project_path, name)
      );
      CREATE INDEX IF NOT EXISTS idx_project_tags_path ON project_tags(project_path);
    `);
    // ALTER columns wrapped individually for idempotence
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN tag_id INTEGER REFERENCES project_tags(id) ON DELETE SET NULL"); } catch { /* column exists */ }
    try { database.exec("ALTER TABLE projects ADD COLUMN default_tag_id INTEGER REFERENCES project_tags(id) ON DELETE SET NULL"); } catch { /* column exists */ }
    // Seed default tags for all existing projects
    const projects = database.query("SELECT path FROM projects").all() as { path: string }[];
    const defaultTags = [
      { name: "Todo", color: "#22c55e", sort: 0 },
      { name: "In Progress", color: "#3b82f6", sort: 1 },
      { name: "Review", color: "#f59e0b", sort: 2 },
      { name: "Done", color: "#8b5cf6", sort: 3 },
    ];
    for (const p of projects) {
      for (const t of defaultTags) {
        database.query(
          "INSERT OR IGNORE INTO project_tags (project_path, name, color, sort_order) VALUES (?, ?, ?, ?)",
        ).run(p.path, t.name, t.color, t.sort);
      }
    }
    database.exec("PRAGMA user_version = 20");
  }

  if (current < 21) {
    // Add per-project settings JSON column (idempotent: check column existence first)
    const cols = database.query("PRAGMA table_info(projects)").all() as { name: string }[];
    const hasSettings = cols.some((c) => c.name === "settings");
    if (!hasSettings) {
      database.exec(`ALTER TABLE projects ADD COLUMN settings TEXT DEFAULT '{}'`);
    }
    database.exec("PRAGMA user_version = 21");
  }

  if (current < 22) {
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN unread_count INTEGER NOT NULL DEFAULT 0"); } catch { /* column exists */ }
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN unread_type TEXT"); } catch { /* column exists */ }
    database.exec("PRAGMA user_version = 22");
  }

  if (current < 23) {
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN last_known_title TEXT"); } catch { /* column exists */ }
    database.exec("PRAGMA user_version = 23");
  }

  if (current < 25) {
    // Re-create extension tables if missing (e.g. after accidental drop)
    database.exec(`
      CREATE TABLE IF NOT EXISTS extensions (
        id TEXT PRIMARY KEY,
        version TEXT NOT NULL,
        display_name TEXT,
        description TEXT,
        icon TEXT,
        enabled INTEGER DEFAULT 1,
        manifest TEXT NOT NULL,
        installed_at TEXT DEFAULT (datetime('now')),
        updated_at TEXT DEFAULT (datetime('now'))
      );

      CREATE TABLE IF NOT EXISTS extension_storage (
        ext_id TEXT NOT NULL,
        scope TEXT NOT NULL,
        key TEXT NOT NULL,
        value TEXT,
        PRIMARY KEY (ext_id, scope, key),
        FOREIGN KEY (ext_id) REFERENCES extensions(id) ON DELETE CASCADE
      );

      PRAGMA user_version = 25;
    `);
  }

  if (current < 26) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS chat_drafts (
        project_path TEXT NOT NULL,
        session_id TEXT NOT NULL DEFAULT '__new__',
        content TEXT NOT NULL DEFAULT '',
        attachments TEXT DEFAULT '[]',
        updated_at TEXT NOT NULL DEFAULT (datetime('now')),
        PRIMARY KEY (project_path, session_id)
      );

      PRAGMA user_version = 26;
    `);
  }

  if (current < 27) {
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN model TEXT"); } catch {}
    database.exec("PRAGMA user_version = 27;");
  }

  if (current < 28) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS proxy_requests (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        endpoint TEXT NOT NULL,
        model TEXT,
        account_id TEXT,
        account_label TEXT,
        caller_ip TEXT,
        caller_ua TEXT,
        status TEXT NOT NULL,
        duration_ms INTEGER,
        created_at TEXT DEFAULT (datetime('now'))
      );
      CREATE INDEX IF NOT EXISTS idx_proxy_req_created ON proxy_requests(created_at);
      CREATE INDEX IF NOT EXISTS idx_proxy_req_caller ON proxy_requests(caller_ip);
      PRAGMA user_version = 28;
    `);
  }

  if (current < 29) {
    // Edit-message branch tree: each forked session is a node linked to its
    // parent + the message it diverged at. root_id groups a whole tree without
    // recursive CTEs (fast grouping for history + future tree-overview UI).
    database.exec(`
      CREATE TABLE IF NOT EXISTS session_branches (
        child_id    TEXT PRIMARY KEY,
        parent_id   TEXT NOT NULL,
        fork_msg_id TEXT NOT NULL,
        root_id     TEXT NOT NULL,
        created_at  TEXT NOT NULL DEFAULT (datetime('now'))
      );
      CREATE INDEX IF NOT EXISTS idx_session_branches_root   ON session_branches(root_id);
      CREATE INDEX IF NOT EXISTS idx_session_branches_parent ON session_branches(parent_id, fork_msg_id);
      PRAGMA user_version = 29;
    `);
  }

  if (current < 30) {
    // forkSession reassigns message UUIDs in the forked transcript, so the
    // parent-space fork_msg_id can't anchor the switcher on the child. Anchor
    // the version group on the divergent message's user-ordinal instead —
    // stable across forks since the copied prefix is identical.
    try { database.exec("ALTER TABLE session_branches ADD COLUMN fork_ordinal INTEGER"); } catch { /* column exists */ }
    database.exec("CREATE INDEX IF NOT EXISTS idx_session_branches_parent_ord ON session_branches(parent_id, fork_ordinal)");
    database.exec("PRAGMA user_version = 30");
  }

  if (current < 31) {
    database.exec(`
      CREATE TABLE IF NOT EXISTS schedules (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        name            TEXT NOT NULL,
        cron_expr       TEXT NOT NULL,
        provider_id     TEXT NOT NULL,
        project_path    TEXT NOT NULL,
        prompt          TEXT NOT NULL,
        permission_mode TEXT NOT NULL DEFAULT 'bypassPermissions',
        max_turns       INTEGER,
        timeout_ms      INTEGER NOT NULL DEFAULT 1800000,
        enabled         INTEGER NOT NULL DEFAULT 1,
        session_id      TEXT,
        last_run_at     TEXT,
        next_fire_at    TEXT,
        created_at      TEXT NOT NULL DEFAULT (datetime('now')),
        updated_at      TEXT NOT NULL DEFAULT (datetime('now'))
      );
      CREATE INDEX IF NOT EXISTS idx_schedules_enabled_next ON schedules(enabled, next_fire_at);

      CREATE TABLE IF NOT EXISTS schedule_runs (
        id                    INTEGER PRIMARY KEY AUTOINCREMENT,
        schedule_id           INTEGER NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
        session_id            TEXT,
        rotated_to_session_id TEXT,
        status                TEXT NOT NULL DEFAULT 'running',
        output_truncated      TEXT,
        context_window_pct    REAL,
        cost_usd              REAL,
        error                 TEXT,
        started_at            TEXT NOT NULL DEFAULT (datetime('now')),
        ended_at              TEXT
      );
      CREATE INDEX IF NOT EXISTS idx_schedule_runs_sched ON schedule_runs(schedule_id, started_at DESC);
      CREATE INDEX IF NOT EXISTS idx_schedule_runs_status ON schedule_runs(status);
      PRAGMA user_version = 31;
    `);
  }

  if (current < 32) {
    // Persist the provider that owns each session so the WS can route follow-up
    // messages correctly after a restart (in-memory provider maps are empty then,
    // and non-default providers like codex would otherwise fall back to claude).
    try { database.exec(`ALTER TABLE session_metadata ADD COLUMN provider_id TEXT`); } catch { /* exists */ }
    database.exec(`PRAGMA user_version = 32`);
  }

  if (current < 33) {
    // Codex multi-account: one CODEX_HOME dir per account; creds encrypted at rest.
    database.exec(`
      CREATE TABLE IF NOT EXISTS codex_accounts (
        id         TEXT PRIMARY KEY,
        label      TEXT,
        type       TEXT NOT NULL,
        home       TEXT NOT NULL,
        plan_type  TEXT,
        creds_enc  TEXT,
        added_at   TEXT DEFAULT (datetime('now'))
      );
    `);
    // Per-session codex account binding (sticky across restarts).
    try { database.exec(`ALTER TABLE session_metadata ADD COLUMN codex_account_id TEXT`); } catch { /* exists */ }
    database.exec(`PRAGMA user_version = 33`);
  }

  if (current < 34) {
    // Imported VSCode themes (converted to PpmTheme JSON). No filesystem writes.
    database.exec(`
      CREATE TABLE IF NOT EXISTS themes (
        id         TEXT PRIMARY KEY,
        name       TEXT NOT NULL,
        mode       TEXT NOT NULL,
        source     TEXT,
        data_json  TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      );
    `);
    database.exec(`PRAGMA user_version = 34`);
  }

  if (current < 35) {
    // Native group-chat engine: groups, members, and a single-table message bus
    // (kind + JSON data, spike-validated — not split per kind).
    database.exec(`
      CREATE TABLE IF NOT EXISTS chat_groups (
        id                TEXT PRIMARY KEY,
        project_name      TEXT NOT NULL,
        project_path      TEXT NOT NULL,
        name              TEXT NOT NULL,
        leader_session_id TEXT,
        status            TEXT NOT NULL DEFAULT 'idle' CHECK(status IN ('active','paused','idle')),
        max_turns         INTEGER NOT NULL DEFAULT 40,
        max_cost_usd      REAL NOT NULL DEFAULT 5.0,
        created_at        INTEGER NOT NULL DEFAULT (unixepoch())
      );
      CREATE INDEX IF NOT EXISTS idx_chat_groups_project ON chat_groups(project_path);

      CREATE TABLE IF NOT EXISTS chat_group_members (
        id         TEXT PRIMARY KEY,
        group_id   TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
        role       TEXT NOT NULL CHECK(role IN ('leader','member')),
        persona    TEXT,
        agent_type TEXT,
        model      TEXT,
        session_id TEXT,
        name       TEXT NOT NULL,
        color      TEXT,
        status     TEXT NOT NULL DEFAULT 'idle' CHECK(status IN ('idle','working','done','error')),
        joined_at  INTEGER NOT NULL DEFAULT (unixepoch())
      );
      CREATE INDEX IF NOT EXISTS idx_members_group ON chat_group_members(group_id);

      CREATE TABLE IF NOT EXISTS chat_group_messages (
        seq              INTEGER PRIMARY KEY AUTOINCREMENT,
        id               TEXT NOT NULL UNIQUE,
        group_id         TEXT NOT NULL REFERENCES chat_groups(id) ON DELETE CASCADE,
        from_member      TEXT NOT NULL,
        to_member        TEXT,
        kind             TEXT NOT NULL CHECK(kind IN ('task','chat','status','completion','final')),
        summary          TEXT,
        full_session_ref TEXT,
        data             TEXT,
        turn_index       INTEGER NOT NULL DEFAULT 0,
        created_at       INTEGER NOT NULL DEFAULT (unixepoch())
      );
      CREATE INDEX IF NOT EXISTS idx_gm_group_time ON chat_group_messages(group_id, seq);

      PRAGMA user_version = 35;
    `);
  }

  if (current < 36) {
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN effort TEXT"); } catch {}
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN thinking_budget INTEGER"); } catch {}
    database.exec("PRAGMA user_version = 36;");
  }

  if (current < 37) {
    // Same-tab message edits and explicit new-tab forks both land in
    // session_branches, but only edits are alternate versions of one
    // conversation — a fork is its own thread and must keep its own history row.
    // Existing rows can no longer be told apart, so treat them as forks: showing
    // an extra row is recoverable, hiding a conversation is not.
    try { database.exec("ALTER TABLE session_branches ADD COLUMN kind TEXT"); } catch { /* column exists */ }
    database.exec("UPDATE session_branches SET kind = 'fork' WHERE kind IS NULL");
    database.exec("PRAGMA user_version = 37;");
  }

  if (current < 38) {
    // /clear starts an empty session, so it shares no messages with its origin and
    // cannot live in session_branches (which anchors on a divergent message).
    // Record the origin here so the lineage survives even though the transcript
    // does not.
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN cleared_from TEXT"); } catch { /* column exists */ }
    database.exec("PRAGMA user_version = 38;");
  }

  if (current < 39) {
    // usage_history records the account-wide quota snapshot polled from the API, which
    // cannot answer why one turn cost more than the last. Cache hit rate is per turn and
    // per session, so it needs its own row.
    database.exec(`
      CREATE TABLE IF NOT EXISTS turn_usage (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id TEXT NOT NULL,
        model TEXT,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        cache_write_tokens INTEGER NOT NULL DEFAULT 0,
        context_window INTEGER,
        cost_usd REAL,
        cold_start INTEGER NOT NULL DEFAULT 0,
        cold_reason TEXT,
        recorded_at TEXT DEFAULT (datetime('now'))
      );
      CREATE INDEX IF NOT EXISTS idx_turn_usage_session ON turn_usage(session_id, id);
      PRAGMA user_version = 39;
    `);
  }

  if (current < 40) {
    // Anthropic's prompt cache is scoped per account, so a session that rotates
    // accounts re-sends its whole transcript as a cache write every time. Binding
    // a session to one account keeps the prefix hitting the same cache; rotation
    // moves to session assignment, where it costs nothing.
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN account_id TEXT"); } catch { /* column exists */ }
    database.exec("PRAGMA user_version = 40;");
  }

  if (current < 41) {
    // The prompt cache is per account, so a turn's cache hit rate only means something
    // next to turns on the same account. Without this, a session that was moved between
    // accounts shows unexplained cold turns.
    try { database.exec("ALTER TABLE turn_usage ADD COLUMN account_id TEXT"); } catch { /* column exists */ }
    try { database.exec("ALTER TABLE turn_usage ADD COLUMN account_label TEXT"); } catch { /* column exists */ }
    database.exec("PRAGMA user_version = 41;");
  }

  if (current < 42) {
    // Unread rows created before `incrementSessionUnread` learned the project name have
    // `project_name IS NULL`. They could not heal on their own: the bell refuses to open a
    // session it cannot place, so the connection that would have filled the name never
    // happens, and the entry comes back on every reload. Fill them from the mapping that
    // already knows, same shape as the v11 backfill above.
    database.exec(`
      UPDATE session_metadata SET
        project_name = COALESCE(project_name, (
          SELECT project_name FROM session_map
          WHERE session_map.sdk_id = session_metadata.session_id
             OR session_map.ppm_id = session_metadata.session_id
        )),
        project_path = COALESCE(project_path, (
          SELECT project_path FROM session_map
          WHERE session_map.sdk_id = session_metadata.session_id
             OR session_map.ppm_id = session_metadata.session_id
        ))
      WHERE project_name IS NULL OR project_path IS NULL
    `);
    database.exec(`
      UPDATE session_metadata SET project_path = (
        SELECT path FROM projects WHERE projects.name = session_metadata.project_name
      ) WHERE project_path IS NULL AND project_name IS NOT NULL
    `);
    database.exec("PRAGMA user_version = 42;");
  }

  if (current < 43) {
    // Usage snapshots stopped being Claude's alone: codex (and any later
    // provider) records its quota through the same store, so a row has to say
    // which provider it came from. Existing rows are all Claude's, which is
    // exactly what the default backfills.
    //
    // The table keeps its `claude_` name on purpose. Renaming it would read
    // better, but every reference lives in this file, while a user who rolls
    // PPM back to an older build would find the table gone — adding a column
    // is invisible to that build, renaming the table is not.
    try {
      database.exec(`ALTER TABLE claude_limit_snapshots ADD COLUMN provider TEXT NOT NULL DEFAULT 'claude'`);
    } catch {
      // Column already present (re-run after a partial upgrade) — harmless.
    }
    database.exec(`
      CREATE INDEX IF NOT EXISTS idx_limit_snapshots_provider_account
        ON claude_limit_snapshots(provider, account_id);
      PRAGMA user_version = 43;
    `);
  }

  if (current < 44) {
    // A provider that mints its own session id leaves the id PPM created behind.
    // The server re-keys itself and writes the transcript under the provider's
    // id, but a chat tab keeps whatever id it opened with — and that id owns no
    // transcript, so the tab reloads into an empty conversation while the real
    // history sits on disk under the other id. `migrated_to` records the move so
    // the read path can follow it.
    try {
      database.exec(`ALTER TABLE session_metadata ADD COLUMN migrated_to TEXT`);
    } catch {
      // Column already present (re-run after a partial upgrade) — harmless.
    }

    // Backfill the sessions already orphaned by this, which is the only way an
    // existing conversation becomes reachable again.
    //
    // The link was never recorded, so it is inferred: PPM creates the session
    // and the provider adopts its own id a moment later, leaving two rows in the
    // same project seconds apart — the abandoned one with no title and no
    // account binding, the live one carrying both. The pairing is required to be
    // unique on both sides; anything with two candidates is left alone rather
    // than guessed at, since a wrong link would show one conversation's history
    // under another's name.
    database.exec(`
      UPDATE session_metadata AS orphan
      SET migrated_to = (
        SELECT thread.session_id FROM session_metadata AS thread
        WHERE thread.provider_id = orphan.provider_id
          AND thread.session_id <> orphan.session_id
          AND thread.project_name IS orphan.project_name
          AND thread.last_known_title IS NOT NULL
          AND ABS(strftime('%s', thread.created_at) - strftime('%s', orphan.created_at)) <= 3
      )
      WHERE orphan.provider_id = 'codex'
        AND orphan.migrated_to IS NULL
        AND orphan.last_known_title IS NULL
        AND orphan.codex_account_id IS NULL
        -- Exactly one candidate on this side...
        AND (
          SELECT COUNT(*) FROM session_metadata AS t2
          WHERE t2.provider_id = orphan.provider_id
            AND t2.session_id <> orphan.session_id
            AND t2.project_name IS orphan.project_name
            AND t2.last_known_title IS NOT NULL
            AND ABS(strftime('%s', t2.created_at) - strftime('%s', orphan.created_at)) <= 3
        ) = 1
        -- ...and that candidate is claimed by exactly one orphan.
        AND (
          SELECT COUNT(*) FROM session_metadata AS o2
          WHERE o2.provider_id = orphan.provider_id
            AND o2.last_known_title IS NULL
            AND o2.codex_account_id IS NULL
            AND o2.project_name IS orphan.project_name
            AND ABS(strftime('%s', o2.created_at) - strftime('%s', orphan.created_at)) <= 3
        ) = 1
    `);

    database.exec(`
      CREATE INDEX IF NOT EXISTS idx_session_metadata_migrated_to
        ON session_metadata(migrated_to);
      PRAGMA user_version = 44;
    `);
  }

  if (current < 45) {
    // This once gave a codex provider with no model a fixed one, because codex's own default was
    // its most capable and most expensive model. Codex's default is now its workhorse model, and
    // an absent model ("Auto") follows it, so nothing is written: a model name kept here went
    // stale with every codex release.
    database.exec(`PRAGMA user_version = 45;`);
  }

  // Nesting this inside the v45 block, as it briefly was, meant it only ran for a database
  // coming from 44 or below — every install already sitting at 45 skipped it silently and
  // then read columns that were never added.
  if (current < 46) {
    // Anthropic kills the whole refresh-token family a fixed time after the
    // original grant — rotation does not extend it — so an account that has been
    // refreshing happily every 7h still dies on a schedule nothing local can see.
    // Recording when the grant was issued, and what the server says about the
    // refresh token's own lifetime, is what lets PPM warn before that happens.
    for (const col of [
      "granted_at INTEGER",
      "refresh_expires_at INTEGER",
      "reauth_required INTEGER NOT NULL DEFAULT 0",
      "last_refresh_attempt_at INTEGER",
    ]) {
      try {
        database.exec(`ALTER TABLE accounts ADD COLUMN ${col}`);
      } catch {
        // Column may already exist
      }
    }
    // Existing rows are deliberately left with granted_at NULL. created_at is the
    // row's creation, not the grant: an account re-authenticated last week still
    // carries a created_at from months ago, and backfilling it would render every
    // healthy account as long past due. NULL reads as "unknown until next sign-in",
    // which is the truth; reauth_required still catches the death either way.
    database.exec(`PRAGMA user_version = 46;`);
  }

  if (current < 47) {
    // Codex accounts had no way to be switched off. Claude accounts have had `status` since
    // the beginning, so the chat panel could offer a toggle there and not here — the same
    // control meaning two different amounts of work depending on which provider you were
    // looking at.
    //
    // Two states, not Claude's three: nothing puts a Codex account into cooldown, and adding
    // a state no code can currently produce would just be a branch that never runs.
    //
    // Defaults to enabled so an upgrade changes nothing about which accounts are in play.
    try { database.exec(`ALTER TABLE codex_accounts ADD COLUMN status TEXT NOT NULL DEFAULT 'active'`); } catch { /* exists */ }
    database.exec(`PRAGMA user_version = 47;`);
  }

  if (current < 48) {
    // Optional per-account pacing for weekly-only Codex plans. Disabled by default so an
    // upgrade never changes how an existing account is selected or used.
    try { database.exec(`ALTER TABLE codex_accounts ADD COLUMN daily_guard_enabled INTEGER NOT NULL DEFAULT 0`); } catch { /* exists */ }
    database.exec(`PRAGMA user_version = 48;`);
  }

  // This checkout's prompt-cache work first shipped as migrations 46-48 on turn_usage, before
  // main used those numbers for accounts (it is 50-52 below now). A database that ran the local
  // ones sits past 45 without main's columns, so the version gates above skip them for good and
  // 49 then updates a column that does not exist. Added by schema rather than by version here;
  // on a database that followed main every statement is a no-op.
  if (current >= 46 && current < 49) {
    for (const col of [
      "granted_at INTEGER",
      "refresh_expires_at INTEGER",
      "reauth_required INTEGER NOT NULL DEFAULT 0",
      "last_refresh_attempt_at INTEGER",
    ]) {
      try { database.exec(`ALTER TABLE accounts ADD COLUMN ${col}`); } catch { /* exists */ }
    }
    try { database.exec(`ALTER TABLE codex_accounts ADD COLUMN status TEXT NOT NULL DEFAULT 'active'`); } catch { /* exists */ }
    try { database.exec(`ALTER TABLE codex_accounts ADD COLUMN daily_guard_enabled INTEGER NOT NULL DEFAULT 0`); } catch { /* exists */ }
  }

  if (current < 49) {
    // Daily guard was introduced as an opt-in during development. Ship it enabled so every
    // weekly-only account starts paced; Plus accounts simply do not surface or use it.
    //
    // Guarded like every statement around it, and for the same reason: the ladder runs against
    // databases that do not have this table yet. Unguarded, the throw escapes `runMigrations`
    // and leaves the database half-migrated at whatever version the previous step wrote —
    // there is no transaction around the ladder to undo it.
    try { database.exec(`UPDATE codex_accounts SET daily_guard_enabled = 1`); } catch { /* no accounts table yet */ }
    database.exec(`PRAGMA user_version = 49;`);
  }

  if (current < 50) {
    // A design session is an ordinary session carrying the slug of the design it works on,
    // plus the permission mode it runs under. The mode is stored per session because
    // callers without a UI (CLI, scheduler, bots) pass none, and a design session must not
    // fall back to the provider-wide default (usually bypass). NULL = an ordinary session.
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN design_slug TEXT"); } catch { /* exists */ }
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN permission_mode TEXT"); } catch { /* exists */ }
    database.exec(`PRAGMA user_version = 50;`);
  }

  if (current < 51) {
    // Usage details that have no fixed column: Claude's per-model weekly limits (Fable and
    // whatever comes next arrive as `limits[]` entries, not as `seven_day_<model>` keys) and
    // Codex's free rate-limit reset credits. JSON so a new model needs no migration of its own.
    try { database.exec("ALTER TABLE claude_limit_snapshots ADD COLUMN extra_json TEXT"); } catch { /* exists */ }
    database.exec(`PRAGMA user_version = 51;`);
  }

  if (current < 52) {
    // The idle-cache notice had to live entirely in server memory, because nothing on disk
    // said when a session last cached or how much. `recorded_at` answers the first; this
    // column answers the second with a figure the summed token columns cannot give —
    // see `TurnUsage.contextTokens`. Null on every existing row: unmeasured, not zero.
    try { database.exec("ALTER TABLE turn_usage ADD COLUMN context_tokens INTEGER"); } catch { /* column exists */ }
    database.exec(`PRAGMA user_version = 52;`);
  }

  if (current < 53) {
    // The cache window was inferred from the credential's shape — an `sk-ant-oat` prefix
    // meaning a subscription and therefore an hour. The API states it outright in
    // `usage.cache_creation`, and that answer has to outlive the process the way the rest of
    // the last turn's facts now do. Null on existing rows: unreported, so the guess stands.
    try { database.exec("ALTER TABLE turn_usage ADD COLUMN cache_ttl_ms INTEGER"); } catch { /* column exists */ }
    database.exec(`PRAGMA user_version = 53;`);
  }

  if (current < 54) {
    // A compaction makes the cached prefix inapplicable rather than stale, and the window in
    // which that matters is between the compaction and the user's next message — a window a
    // restart lands inside often enough to be worth surviving. Null on existing rows: no
    // compaction is known, which is what every turn before this recorded anyway.
    try { database.exec("ALTER TABLE turn_usage ADD COLUMN compacted_at INTEGER"); } catch { /* column exists */ }
    database.exec(`PRAGMA user_version = 54;`);
  }

  if (current < 55) {
    // MySQL and MariaDB connections. The type is a CHECK constraint, which SQLite cannot alter.
    allowConnectionTypes(database, ["sqlite", "postgres", "mysql", "mariadb"]);
    database.exec(`PRAGMA user_version = 55;`);
  }

  if (current < 56) {
    // "Available to the AI chat": off keeps `ppm db` run from a chat away from the connection.
    // Every connection saved before this was available, so the default keeps it that way.
    try { database.exec("ALTER TABLE connections ADD COLUMN ai_access INTEGER NOT NULL DEFAULT 1"); } catch { /* column exists */ }
    database.exec(`PRAGMA user_version = 56;`);
  }

  if (current < 57) {
    // Design share links. The code a reviewer holds is derived from a secret file and the
    // link id, so only its hash is kept: a copied database or backup opens no link.
    // `project_key` is the folded path the rows are looked up by (case-insensitive on Windows).
    createDesignShareLinks(database);
    database.exec(`PRAGMA user_version = 57;`);
  }

  if (current < 58) {
    applyScheduleScriptSchema(database);
    database.exec(`PRAGMA user_version = 58;`);
  }

  if (current < 59) {
    dropSessionLogs(database);
    database.exec("PRAGMA user_version = 59");
  }

  if (current < 60) {
    // Builds of the session tools numbered this migration 58, then 59 — numbers the script-schedule
    // schema and the `session_logs` drop took on main. A database such a build opened skipped one
    // or both, so both are applied again here; every step of each is idempotent.
    applyScheduleScriptSchema(database);
    dropSessionLogs(database);
    // Sessions an AI created through PPM's session tools: which session created each one, and
    // how deep in such a chain it sits (0 for a session a person started). Read by the depth
    // limit, the linked-sessions bar and the session list's "Created by".
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN spawned_by TEXT"); } catch { /* column exists */ }
    try { database.exec("ALTER TABLE session_metadata ADD COLUMN spawn_depth INTEGER NOT NULL DEFAULT 0"); } catch { /* column exists */ }
    try { database.exec("CREATE INDEX IF NOT EXISTS idx_session_metadata_spawned_by ON session_metadata(spawned_by)"); } catch { /* no table */ }
    database.exec(`PRAGMA user_version = 60;`);
  }

  if (current < 61) {
    // Builds of the PPM Assistant numbered its migrations 57-59, the numbers design share links,
    // script schedules and the `session_logs` drop took on main. A database such a build opened
    // at 59 skipped all three; 60 re-applies the last two, and the share-link table is created
    // here. Both steps are idempotent, so a database that ran either side is unchanged.
    createDesignShareLinks(database);
    // A PPM Assistant session: its own instructions and a permission policy that ignores the
    // mode picked in the composer. Stored rather than inferred from the project because a
    // forked or provider-migrated session must stay one, and losing the mark would drop it to
    // the provider default — usually bypass. 0 = an ordinary session, every existing row.
    addColumnIfMissing(database, "session_metadata", "assistant", "INTEGER NOT NULL DEFAULT 0");
    database.exec(`PRAGMA user_version = 61;`);
  }

  if (current < 62) {
    // The PPM Assistant on Telegram. A binding is which Assistant session a Telegram chat talks
    // to, one per chat. A watch is the user asking to be told when another chat finishes; it is
    // stored because it has to outlive a restart, and keeps its outcome once it fired so the
    // report can be delivered later if the Assistant could not take it at once. Session ids are
    // stored as given and followed through `migrated_to` on read: Codex renames a session on its
    // first turn. Times are epoch milliseconds.
    database.exec(`
      CREATE TABLE IF NOT EXISTS assistant_telegram_bindings (
        telegram_chat_id TEXT PRIMARY KEY,
        session_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        updated_at INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS assistant_watches (
        id TEXT PRIMARY KEY,
        assistant_session_id TEXT NOT NULL,
        target_session_id TEXT NOT NULL,
        target_project TEXT NOT NULL,
        target_provider TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        armed_running INTEGER NOT NULL DEFAULT 0,
        status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'fired', 'cancelled', 'expired')),
        last_event TEXT,
        fired_at INTEGER,
        delivered_at INTEGER,
        event_json TEXT
      );
      CREATE INDEX IF NOT EXISTS idx_assistant_watches_status ON assistant_watches(status);
      CREATE INDEX IF NOT EXISTS idx_assistant_watches_target ON assistant_watches(target_session_id);
    `);
    database.exec(`PRAGMA user_version = 62;`);
  }

  if (current < 63) {
    // A project's custom avatar: the filename `writeAvatar` returned (`<sha256>.webp` under the
    // avatars directory). It used to live only in the server's memory, so every restart dropped
    // it while the file stayed on disk. Null on existing rows: none of them has one stored.
    addColumnIfMissing(database, "projects", "image", "TEXT");
    database.exec(`PRAGMA user_version = 63;`);
  }

  if (current < 64) {
    // A project's manager chat: the one chat PPM Assistant talks to about that project. Keyed by
    // the project's folder in `projectKey` spelling (a project can be renamed, not moved), one row
    // per project and one project per chat. The session id is stored as given and followed
    // through `migrated_to` on read. The rules columns stay empty until rules are first written.
    database.exec(`
      CREATE TABLE IF NOT EXISTS manager_chats (
        project_key TEXT PRIMARY KEY,
        project_path TEXT NOT NULL,
        session_id TEXT NOT NULL UNIQUE,
        provider_id TEXT NOT NULL,
        digest INTEGER NOT NULL DEFAULT 1,
        telegram_detail TEXT NOT NULL DEFAULT 'full' CHECK (telegram_detail IN ('full','title')),
        rules_approved TEXT,
        rules_accepted TEXT,
        rules_proposed TEXT,
        rules_pending_hash TEXT,
        rules_approved_at INTEGER,
        assigned_by TEXT NOT NULL CHECK (assigned_by IN ('user','assistant')),
        assigned_at INTEGER NOT NULL
      )
    `);
    database.exec(`PRAGMA user_version = 64;`);
  }

  if (current < 65) {
    // What needs the user, as PPM Assistant shows it: a card built by PPM from a manager chat's
    // report or from what PPM saw in that chat. The status changes compare-and-set, so the first
    // answer wins on every surface; `wake` keeps news the Assistant has not been told yet across a
    // restart. One statement per `exec`: bun:sqlite reports only the last statement's error.
    database.exec(`
      CREATE TABLE IF NOT EXISTS assistant_cards (
        id TEXT PRIMARY KEY,
        kind TEXT NOT NULL CHECK (kind IN ('needs_decision','urgent','approval','question','done','failed','digest','rules_note','rules_change','budget')),
        project_key TEXT,
        session_id TEXT,
        title TEXT NOT NULL,
        body TEXT NOT NULL DEFAULT '',
        payload_json TEXT,
        status TEXT NOT NULL CHECK (status IN ('open','answered','dismissed','resolved','gone','info')),
        answer_json TEXT,
        outbound TEXT NOT NULL DEFAULT 'pending' CHECK (outbound IN ('pending','held','sent','skipped')),
        wake TEXT NOT NULL DEFAULT 'none' CHECK (wake IN ('none','pending','delivered')),
        telegram_refs_json TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      )
    `);
    database.exec(`CREATE INDEX IF NOT EXISTS idx_assistant_cards_created ON assistant_cards(created_at)`);
    database.exec(`CREATE INDEX IF NOT EXISTS idx_assistant_cards_open ON assistant_cards(status, kind)`);
    database.exec(`PRAGMA user_version = 65;`);
  }

  if (current < 66) {
    // PPM Assistant's notebook: short lines it keeps across a long session, written by the user
    // (Settings) or by the Assistant. `unverified` marks a line the Assistant wrote or changed in
    // a turn nobody started, so it is never mistaken for something the user confirmed.
    database.exec(`
      CREATE TABLE IF NOT EXISTS assistant_notes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        text TEXT NOT NULL,
        source TEXT NOT NULL CHECK (source IN ('user','assistant')),
        unverified INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      )
    `);
    database.exec(`PRAGMA user_version = 66;`);
  }

  if (current < 67) {
    // A project's manager settings (digest, Telegram detail) and its rules belong to the project,
    // not to the chat that manages it: kept here while the project has no manager chat, so
    // unsetting, deleting or replacing that chat never drops them, and moved back onto the
    // project's `manager_chats` row when it gets one again.
    database.exec(`
      CREATE TABLE IF NOT EXISTS manager_project_settings (
        project_key TEXT PRIMARY KEY,
        digest INTEGER NOT NULL DEFAULT 1,
        telegram_detail TEXT NOT NULL DEFAULT 'full' CHECK (telegram_detail IN ('full','title')),
        rules_approved TEXT,
        rules_accepted TEXT,
        rules_proposed TEXT,
        rules_pending_hash TEXT,
        rules_approved_at INTEGER
      )
    `);
    database.exec(`PRAGMA user_version = 67;`);
  }

  if (current < 68) {
    // Why Telegram refused a card for good (a 400: too long, bad markup), so a card that never
    // reached the phone is on record rather than assumed sent. Null on every existing row.
    addColumnIfMissing(database, "assistant_cards", "outbound_error", "TEXT");
    database.exec(`PRAGMA user_version = 68;`);
  }

  if (current < 69) {
    // Builds of the extension AI core numbered their migrations 58-60, the numbers the script
    // schedules, the `session_logs` drop and the session-tool columns took on main. A database such
    // a build opened at 60 skipped all three, so they are applied again here; each is idempotent.
    applyScheduleScriptSchema(database);
    dropSessionLogs(database);
    addColumnIfMissing(database, "session_metadata", "spawned_by", "TEXT");
    addColumnIfMissing(database, "session_metadata", "spawn_depth", "INTEGER NOT NULL DEFAULT 0");
    try { database.exec("CREATE INDEX IF NOT EXISTS idx_session_metadata_spawned_by ON session_metadata(spawned_by)"); } catch { /* no table */ }
    // Which extension created a session, so its headless sends and cancels are confined to
    // the sessions it made — across restarts, as the extension's own sessions are long-lived.
    addColumnIfMissing(database, "session_metadata", "created_by_extension", "TEXT");
    database.exec(`PRAGMA user_version = 69;`);
  }

  if (current < 70) {
    // What an extension attached to a chat session it created (instructions, toolsets, tool
    // policy), and the last tool definitions each extension toolset registered, so a query
    // started before the extension is back still knows its tools' names. One statement per
    // `exec`: bun:sqlite reports only the last statement's error.
    database.exec(`
      CREATE TABLE IF NOT EXISTS extension_session_bindings (
        session_id TEXT PRIMARY KEY,
        extension_id TEXT NOT NULL,
        instructions TEXT,
        toolsets_json TEXT NOT NULL DEFAULT '[]',
        tool_policy_json TEXT,
        updated_at TEXT NOT NULL
      )
    `);
    database.exec(`CREATE INDEX IF NOT EXISTS idx_extension_session_bindings_ext ON extension_session_bindings(extension_id)`);
    database.exec(`
      CREATE TABLE IF NOT EXISTS extension_mcp_toolsets (
        extension_id TEXT NOT NULL,
        toolset_id TEXT NOT NULL,
        tools_json TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (extension_id, toolset_id)
      )
    `);
    database.exec(`PRAGMA user_version = 70;`);
  }

  if (current < 71) {
    // When the extension that owned a binding was removed. The row is kept as the record
    // that its chat is closed: deleting it would turn the chat into an ordinary one.
    addColumnIfMissing(database, "extension_session_bindings", "extension_removed_at", "TEXT");
    database.exec(`PRAGMA user_version = 71;`);
  }

  if (current < 72) {
    // Session schedules: a prompt delivered into an existing chat. `pending_since` is when a
    // fire came due and has not been delivered yet (several fires before delivery share it);
    // `paused_reason` is why the schedule stopped firing until someone turns it back on.
    // `recurring = 0` fires once. Null `timezone` is the machine's own. The kind CHECK needs a
    // rebuild, which keeps every run, chat and runtime row that references a schedule.
    addColumnIfMissing(database, "schedules", "target_session_id", "TEXT");
    addColumnIfMissing(database, "schedules", "timezone", "TEXT");
    addColumnIfMissing(database, "schedules", "recurring", "INTEGER NOT NULL DEFAULT 1");
    addColumnIfMissing(database, "schedules", "pending_since", "TEXT");
    addColumnIfMissing(database, "schedules", "paused_reason", "TEXT");
    widenCheckConstraint(database, "schedules", "kind", ["prompt", "script", "session"]);
    // Only a partial database (tests build such skeletons) lacks the table; nothing to index then.
    if (database.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schedules'").get()) {
      database.exec("CREATE INDEX IF NOT EXISTS idx_schedules_target_session ON schedules(target_session_id)");
    }
    database.exec(`PRAGMA user_version = 72;`);
  }

  if (current < 73) {
    // The secret vault (`src/services/vault/`). `vault_keys` holds one row per locked tier the
    // user turned on: the tier's data key wrapped by a key derived from its password, plus that
    // tier's wrong-password counter, so a restart does not reset it. `vault_items` holds every
    // item: the public tier as plain text, the two locked tiers only as ciphertext. The CHECK
    // keeps a public row from carrying ciphertext and a locked row from carrying plain text.
    database.exec(`
      CREATE TABLE IF NOT EXISTS vault_keys (
        tier TEXT PRIMARY KEY CHECK (tier IN ('secure', 'sealed')),
        kdf TEXT NOT NULL,
        kdf_params TEXT NOT NULL,
        salt BLOB NOT NULL,
        dek_nonce BLOB NOT NULL,
        wrapped_dek BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        failed_attempts INTEGER NOT NULL DEFAULT 0,
        locked_until INTEGER NOT NULL DEFAULT 0
      )
    `);
    database.exec(`
      CREATE TABLE IF NOT EXISTS vault_items (
        id TEXT PRIMARY KEY,
        tier TEXT NOT NULL CHECK (tier IN ('public', 'secure', 'sealed')),
        name TEXT NOT NULL,
        kind TEXT NOT NULL,
        value_plain TEXT,
        ciphertext BLOB,
        nonce BLOB,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        CHECK (
          (tier = 'public' AND value_plain IS NOT NULL AND ciphertext IS NULL AND nonce IS NULL)
          OR (tier <> 'public' AND value_plain IS NULL AND ciphertext IS NOT NULL AND nonce IS NOT NULL)
        )
      )
    `);
    database.exec(`CREATE INDEX IF NOT EXISTS idx_vault_items_tier ON vault_items(tier)`);
    database.exec(`PRAGMA user_version = 73;`);
  }

  if (current < 74) {
    // PPM Tasks (`src/services/ppm-tasks/`): the per-project task store, its statuses, members,
    // custom fields, links, link-state cache, handed-off work checks and history. Only adds
    // tables; projects that already have a manager chat get the store switched on.
    applyPpmTasksSchema(database);
    database.exec(`PRAGMA user_version = 74;`);
  }

  if (current < 75) {
    // Snoozing a task (`src/shared/ppm-tasks-snooze.ts`): hidden from the daily lists until a day
    // or until a link changes, with its real status kept. Only adds columns to `tasks`.
    applyPpmTasksSnoozeSchema(database);
    database.exec(`PRAGMA user_version = 75;`);
  }

  if (current < 76) {
    // The Schedules window. `task_id` is the task a session schedule reminds about: the task owns
    // it, so closing or deleting the task deletes it. `attention_dismissed` is the key of the
    // problem the user dismissed (`src/shared/schedule-attention.ts`): the red dot comes back
    // only for a different problem. Only adds columns; every schedule reads as linked to no task.
    addColumnIfMissing(database, "schedules", "task_id", "TEXT");
    addColumnIfMissing(database, "schedules", "attention_dismissed", "TEXT");
    if (database.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schedules'").get()) {
      database.exec("CREATE INDEX IF NOT EXISTS idx_schedules_task ON schedules(task_id)");
    }
    database.exec(`PRAGMA user_version = 76;`);
  }

  if (current < 77) {
    // The composer's voice message kept in its chat draft (`src/shared/voice-draft.ts`): JSON, or
    // NULL for none. A column rather than a part of `attachments`, so a bundle from before this
    // reads its attachments exactly as it did and never sees the voice. Only adds a column.
    addColumnIfMissing(database, "chat_drafts", "voice", "TEXT");
    database.exec(`PRAGMA user_version = 77;`);
  }

  if (current < 78) {
    // Files attached to a vault item of a locked tier (`src/services/vault/vault-attachments*.ts`).
    // The bytes live encrypted on disk under the PPM directory (`vault-files/`), never in this
    // table; a row holds the user's label, the type and size, the file's random name on disk,
    // and the original file name and checksum encrypted under the tier's key. No public tier.
    database.exec(`
      CREATE TABLE IF NOT EXISTS vault_attachments (
        id TEXT PRIMARY KEY,
        item_id TEXT NOT NULL,
        tier TEXT NOT NULL CHECK (tier IN ('secure', 'sealed')),
        label TEXT NOT NULL,
        mime TEXT NOT NULL,
        size INTEGER NOT NULL,
        file_id TEXT NOT NULL UNIQUE,
        meta_nonce BLOB NOT NULL,
        meta_ciphertext BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
      )
    `);
    database.exec(`CREATE INDEX IF NOT EXISTS idx_vault_attachments_item ON vault_attachments(item_id)`);
    database.exec(`PRAGMA user_version = 78;`);
  }

  if (current < 79) {
    // Settings the PPM Assistant changed (`src/services/assistant-settings-tools/`), so each can
    // be undone from the chat, Telegram or Settings → PPM Assistant → Changes. Values are JSON as
    // the catalog reads them; a secret never reaches this table (the catalog refuses them). Rows
    // older than 90 days are pruned on write.
    database.exec(`
      CREATE TABLE IF NOT EXISTS assistant_setting_changes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        at INTEGER NOT NULL,
        session_id TEXT,
        origin TEXT NOT NULL CHECK (origin IN ('ppm', 'telegram')),
        approval TEXT NOT NULL CHECK (approval IN ('full', 'card', 'user')),
        kind TEXT NOT NULL CHECK (kind IN ('setting', 'install', 'uninstall')),
        key TEXT NOT NULL,
        label TEXT NOT NULL,
        before_json TEXT,
        after_json TEXT,
        before_text TEXT,
        after_text TEXT,
        note TEXT,
        undoes INTEGER,
        undone_at INTEGER,
        undone_by INTEGER
      )
    `);
    database.exec(`CREATE INDEX IF NOT EXISTS idx_assistant_setting_changes_at ON assistant_setting_changes(at)`);
    database.exec(`PRAGMA user_version = 79;`);
  }

  if (current < 80) {
    // The chat whose AI created a schedule, of any kind, so that chat's footer chip lists it — a
    // script schedule delivers into no chat, so `target_session_id` could not say. Schedules made
    // before this column are read back from the session trace beside this database where it
    // shows which chat made them (`schedule-creator-backfill.ts`); the rest stay null, as one a
    // person made in Settings is.
    addColumnIfMissing(database, "schedules", "created_by_session_id", "TEXT");
    if (database.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schedules'").get()) {
      database.exec("CREATE INDEX IF NOT EXISTS idx_schedules_created_by ON schedules(created_by_session_id)");
      linkScheduleOwnersFromTrace(database);
    }
    database.exec(`PRAGMA user_version = 80;`);
  }

  if (current < 81) {
    // Remembered approvals: a kind of request the user chose to have approved without a card,
    // per project (`remembered-approvals/`). Only a person's press creates a rule. The tallies
    // count the user's own approvals of each pattern, so the card can suggest remembering one
    // after the third; nothing is remembered from a tally alone.
    database.exec(`
      CREATE TABLE IF NOT EXISTS approval_rules (
        id TEXT PRIMARY KEY,
        project_key TEXT NOT NULL,
        project_name TEXT NOT NULL,
        kind TEXT NOT NULL,
        pattern TEXT NOT NULL,
        label TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        created_via TEXT NOT NULL,
        last_used_at INTEGER,
        use_count INTEGER NOT NULL DEFAULT 0,
        UNIQUE (project_key, kind, pattern)
      )
    `);
    database.exec(`
      CREATE TABLE IF NOT EXISTS approval_pattern_tallies (
        project_key TEXT NOT NULL,
        kind TEXT NOT NULL,
        pattern TEXT NOT NULL,
        approvals INTEGER NOT NULL DEFAULT 0,
        last_at INTEGER NOT NULL,
        PRIMARY KEY (project_key, kind, pattern)
      )
    `);
    database.exec(`PRAGMA user_version = 81;`);
  }

  if (current < 82) {
    // Migration 80's read of the trace linked nothing: Claude's tool answers are stored as an MCP
    // content array, which it did not unwrap. Read again; only rows still without an owner change.
    if (database.query("SELECT 1 FROM pragma_table_info('schedules') WHERE name = 'created_by_session_id'").get()) {
      linkScheduleOwnersFromTrace(database);
    }
    database.exec(`PRAGMA user_version = 82;`);
  }

  if (current < 83) {
    // Connections between two PPMs: pairing, the connection chat, and the relay and Tailscale
    // transports. Only adds tables (`peer-connections/peer-connections-schema.ts`).
    applyPeerConnectionsSchema(database);
    database.exec(`PRAGMA user_version = 83;`);
  }

  // 84-86 are held by the cross-machine chat branches, which are still open; they must reach main
  // first, or take numbers after this one, since a database at 87 never runs a step below it.
  if (current < 87) {
    // The agent org chart (`src/services/org/`): members, departments, layered rules and their
    // history. Only adds tables; nothing existing is read or changed.
    applyOrgSchema(database);
    database.exec(`PRAGMA user_version = 87;`);
  }

  if (current < 88) {
    // Each project's manager rules are copied into the `project/<projectKey>` layer of the org
    // rules and checked. A project whose copy differs stops the migration; the transaction takes
    // the whole copy back, the database stays at 87 and the old columns are never touched.
    database.transaction(() => { copyManagerRulesToOrgRules(database, Date.now(), (m) => log.warn(m)); })();
    database.exec(`PRAGMA user_version = 88;`);
  }

  if (current < 89) {
    // A durable "this install has had a chat" (`install-milestones-schema.ts`): deleting every
    // chat must not make an install that was already asked about new features look new again.
    // Adds a table and a trigger, and records the milestone for an install that has a chat now.
    applyInstallMilestonesSchema(database);
    database.exec(`PRAGMA user_version = 89;`);
  }

  if (current < 90) {
    // Which turn of its chat a schedule run was (`turn_started`'s id), so the Schedules window can
    // open that run where it is in the chat. Older runs keep NULL and open the chat at its end.
    addColumnIfMissing(database, "schedule_runs", "turn_id", "TEXT");
    database.exec(`PRAGMA user_version = 90;`);
  }
}

/**
 * Give the script and prompt schedules with no owner the chat the session trace beside `database`
 * shows made them (or that they report to), logging each one. An in-memory database (tests) has no
 * folder and so no trace beside it.
 */
function linkScheduleOwnersFromTrace(database: Database): void {
  const file = database.filename;
  if (!file || file === ":memory:") return;
  const filled = backfillScheduleCreators(database, join(dirname(file), "session-trace.db"), (m) => log.warn(m), (m) => log.info(m));
  if (filled > 0) log.info(`linked ${filled} schedule(s) to the chat that owns them`);
}

/** Design share links (see migration 57). Idempotent: every statement is `IF NOT EXISTS`. */
function createDesignShareLinks(database: Database): void {
  database.exec(`
    CREATE TABLE IF NOT EXISTS design_share_links (
      id TEXT PRIMARY KEY,
      code_hash TEXT NOT NULL UNIQUE,
      code_version INTEGER NOT NULL DEFAULT 1,
      project_path TEXT NOT NULL,
      project_key TEXT NOT NULL,
      slug TEXT NOT NULL,
      snapshot_id TEXT NOT NULL,
      label TEXT NOT NULL DEFAULT '',
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL,
      expires_at INTEGER,
      revoked_at INTEGER
    );
    CREATE INDEX IF NOT EXISTS idx_design_share_links_design ON design_share_links(project_key, slug);
  `);
}

/**
 * Add a column unless the table already has it (a build that ran before this one may have added
 * it). Any other failure — another process holding the write lock past `busy_timeout`, a full
 * disk — is thrown, so `user_version` is not raised over a schema that lacks the column: a
 * swallowed error there leaves a database every later start believes is complete.
 */
function addColumnIfMissing(database: Database, table: string, column: string, definition: string): void {
  const columns = database.query(`PRAGMA table_info(${table})`).all() as { name: string }[];
  // No such table: nothing to add a column to. Only a partial database lacks one an earlier step
  // created (tests build such skeletons), and that is not this step's to repair.
  if (columns.length === 0) return;
  if (columns.some((c) => c.name === column)) return;
  database.exec(`ALTER TABLE ${table} ADD COLUMN ${column} ${definition}`);
}

/**
 * `session_logs` duplicated the session trace (`session-trace.db`) and was never pruned: on a
 * long-lived install it was 99% of this file. `compactIfMostlyFree` gives the pages back.
 * One statement per `exec`: Bun raises only the last statement's error from a multi-statement
 * `exec`, so a DROP that hit a lock would be skipped silently and the version still bumped,
 * leaving a table nothing would ever drop again. Idempotent.
 */
function dropSessionLogs(database: Database): void {
  database.exec("DROP INDEX IF EXISTS idx_session_logs_session");
  database.exec("DROP INDEX IF EXISTS idx_session_logs_created");
  database.exec("DROP TABLE IF EXISTS session_logs");
  if (database.query("SELECT 1 FROM sqlite_master WHERE name = 'session_logs'").get() != null) {
    throw new Error("session_logs is still present after DROP TABLE");
  }
}

/**
 * Script schedules. Columns are added rather than the table rebuilt: rebuilding a table other
 * tables reference cascades their rows away (see migration 55). Every schedule saved before this
 * was a prompt run once per cron fire, which is what the defaults say. Idempotent: each column is
 * added only if missing and each table only if absent, so it may run on a database that has it.
 */
function applyScheduleScriptSchema(database: Database): void {
  for (const column of [
    "kind TEXT NOT NULL DEFAULT 'prompt' CHECK (kind IN ('prompt', 'script'))",
    "mode TEXT NOT NULL DEFAULT 'tick' CHECK (mode IN ('tick', 'always-on'))",
    "description TEXT NOT NULL DEFAULT ''",
    "script TEXT",
    "inputs_json TEXT NOT NULL DEFAULT '[]'",
    "input_values_json TEXT NOT NULL DEFAULT '{}'",
    "secrets_enc TEXT",
    "state_json TEXT",
  ]) {
    try { database.exec(`ALTER TABLE schedules ADD COLUMN ${column}`); } catch { /* column exists */ }
  }
  database.exec(`
    -- The chat a script's ctx.ai.chat(key) talks to; title is the one the script last set.
    CREATE TABLE IF NOT EXISTS schedule_chats (
      schedule_id  INTEGER NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
      key          TEXT NOT NULL,
      session_id   TEXT NOT NULL,
      title        TEXT,
      created_at   TEXT NOT NULL DEFAULT (datetime('now')),
      last_used_at TEXT,
      PRIMARY KEY (schedule_id, key)
    );
    -- Chat turns a script started without waiting; ctx.ai.finished() hands each out once.
    CREATE TABLE IF NOT EXISTS schedule_ai_turns (
      id          INTEGER PRIMARY KEY AUTOINCREMENT,
      schedule_id INTEGER NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
      key         TEXT NOT NULL,
      session_id  TEXT NOT NULL,
      status      TEXT NOT NULL CHECK (status IN ('running', 'done', 'error')),
      text        TEXT,
      cost_usd    REAL,
      error       TEXT,
      timed_out   INTEGER NOT NULL DEFAULT 0,
      started_at  TEXT NOT NULL DEFAULT (datetime('now')),
      finished_at TEXT,
      collected   INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_schedule_ai_turns_sched ON schedule_ai_turns(schedule_id, collected, status);
    -- The child process a script schedule runs in, so a restarted server can find one it left behind.
    CREATE TABLE IF NOT EXISTS schedule_runtime (
      schedule_id  INTEGER PRIMARY KEY REFERENCES schedules(id) ON DELETE CASCADE,
      pid          INTEGER,
      token        TEXT,
      started_at   TEXT,
      restarts     INTEGER NOT NULL DEFAULT 0,
      last_exit_at TEXT,
      last_error   TEXT
    );
  `);
}

/** Rebuild `connections` so its type CHECK admits `types` (see `widenCheckConstraint`). */
function allowConnectionTypes(database: Database, types: readonly string[]): void {
  widenCheckConstraint(database, "connections", "type", types);
}

// ---------------------------------------------------------------------------
// Workspace helpers
// ---------------------------------------------------------------------------

export interface WorkspaceRow {
  project_name: string;
  layout_json: string;
  updated_at: string;
}

export function getWorkspace(projectName: string): WorkspaceRow | null {
  return getDb().query(
    "SELECT project_name, layout_json, updated_at FROM workspace_state WHERE project_name = ?",
  ).get(projectName) as WorkspaceRow | null;
}

export function setWorkspace(projectName: string, layoutJson: string): string {
  const now = new Date().toISOString();
  getDb().query(
    "INSERT INTO workspace_state (project_name, layout_json, updated_at) VALUES (?, ?, ?) ON CONFLICT(project_name) DO UPDATE SET layout_json = excluded.layout_json, updated_at = excluded.updated_at",
  ).run(projectName, layoutJson, now);
  return now;
}

// ---------------------------------------------------------------------------
// Config helpers
// ---------------------------------------------------------------------------

export function getConfigValue(key: string): string | null {
  const row = getDb().query("SELECT value FROM config WHERE key = ?").get(key) as { value: string } | null;
  return row?.value ?? null;
}

export function setConfigValue(key: string, value: string): void {
  getDb().query(
    "INSERT INTO config (key, value, updated_at) VALUES (?, ?, datetime('now')) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
  ).run(key, value);
}

export function getAllConfig(): Record<string, string> {
  const rows = getDb().query("SELECT key, value FROM config").all() as { key: string; value: string }[];
  const result: Record<string, string> = {};
  for (const r of rows) result[r.key] = r.value;
  return result;
}

export function deleteConfigValue(key: string): void {
  getDb().query("DELETE FROM config WHERE key = ?").run(key);
}

// ---------------------------------------------------------------------------
// Project helpers
// ---------------------------------------------------------------------------

export interface ProjectRow {
  id: number;
  path: string;
  name: string;
  color: string | null;
  sort_order: number;
}

export function getProjects(): ProjectRow[] {
  return getDb().query("SELECT id, path, name, color, sort_order FROM projects ORDER BY sort_order, id").all() as ProjectRow[];
}

export function upsertProject(path: string, name: string, color?: string | null): void {
  const maxOrder = (getDb().query("SELECT COALESCE(MAX(sort_order), -1) as m FROM projects").get() as { m: number }).m;
  getDb().query(
    "INSERT INTO projects (path, name, color, sort_order) VALUES (?, ?, ?, ?) ON CONFLICT(path) DO UPDATE SET name = excluded.name, color = excluded.color",
  ).run(path, name, color ?? null, maxOrder + 1);
}

export function deleteProject(nameOrPath: string): void {
  getDb().query("DELETE FROM projects WHERE name = ? OR path = ?").run(nameOrPath, nameOrPath);
}

/** Get per-project settings JSON string (returns '{}' if missing or null) */
export function getProjectSettingsJson(projectPath: string): string {
  const row = getDb().query("SELECT settings FROM projects WHERE path = ?").get(projectPath) as { settings: string | null } | null;
  return row?.settings ?? "{}";
}

/** Patch per-project settings JSON (deep merge — plain-object values are merged one level deep) */
export function patchProjectSettingsJson(projectPath: string, patch: string): void {
  const existing = getProjectSettingsJson(projectPath);

  let existingObj: Record<string, unknown>;
  let patchObj: Record<string, unknown>;
  try { existingObj = (JSON.parse(existing) ?? {}) as Record<string, unknown>; }
  catch { existingObj = {}; }
  try { patchObj = JSON.parse(patch) as Record<string, unknown>; }
  catch { throw new Error("Invalid patch JSON"); }

  if (typeof patchObj !== "object" || patchObj === null || Array.isArray(patchObj)) {
    throw new Error("Patch must be a plain object");
  }

  // One-level deep merge: if both sides have a plain-object value, shallow-merge; else replace
  const merged: Record<string, unknown> = { ...existingObj };
  for (const key of Object.keys(patchObj)) {
    const pv = patchObj[key];
    const ev = existingObj[key];
    if (isPlainObject(pv) && isPlainObject(ev)) {
      merged[key] = { ...(ev as Record<string, unknown>), ...(pv as Record<string, unknown>) };
    } else {
      merged[key] = pv;
    }
  }

  const result = getDb()
    .query("UPDATE projects SET settings = ? WHERE path = ?")
    .run(JSON.stringify(merged), projectPath);

  if ((result as { changes: number }).changes === 0) {
    throw new Error(`Project not found: ${projectPath}`);
  }
}

function isPlainObject(v: unknown): boolean {
  return typeof v === "object" && v !== null && !Array.isArray(v) && Object.getPrototypeOf(v) === Object.prototype;
}

export function updateProject(currentName: string, newName: string, newPath: string, color?: string | null): void {
  getDb().query(
    "UPDATE projects SET name = ?, path = ?, color = ? WHERE name = ?",
  ).run(newName, newPath, color ?? null, currentName);
}

// ---------------------------------------------------------------------------
// Session project metadata helpers (replaced session_map dual-ID system)
// ---------------------------------------------------------------------------

export function getSessionProjectPath(sessionId: string): string | null {
  const row = getDb().query("SELECT project_path FROM session_metadata WHERE session_id = ?").get(sessionId) as { project_path: string } | null;
  if (row?.project_path) return row.project_path;
  // Legacy fallback: session_map.sdk_id is indexed (PRIMARY KEY is ppm_id, so try both)
  const legacy = getDb().query("SELECT project_path FROM session_map WHERE ppm_id = ?").get(sessionId) as { project_path: string } | null;
  if (legacy?.project_path) return legacy.project_path;
  const legacySdk = getDb().query("SELECT project_path FROM session_map WHERE sdk_id = ?").get(sessionId) as { project_path: string } | null;
  return legacySdk?.project_path ?? null;
}

/** The project name PPM recorded for a session, or null when it recorded none. */
export function getSessionProjectName(sessionId: string): string | null {
  const row = getDb().query("SELECT project_name FROM session_metadata WHERE session_id = ?").get(sessionId) as { project_name: string | null } | null;
  return row?.project_name ?? null;
}

/** Ids of the sessions PPM keeps a record of that start with `prefix` (at most `limit`). */
export function findSessionIdsByPrefix(prefix: string, limit = 5): string[] {
  const escaped = prefix.replace(/[\\%_]/g, (ch) => `\\${ch}`);
  const rows = getDb().query("SELECT session_id FROM session_metadata WHERE session_id LIKE ? ESCAPE '\\' LIMIT ?")
    .all(`${escaped}%`, limit) as Array<{ session_id: string }>;
  return rows.map((r) => r.session_id);
}

/** Store project metadata for a session */
export function setSessionMetadata(sessionId: string, projectName?: string, projectPath?: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, project_name, project_path) VALUES (?, ?, ?) ON CONFLICT(session_id) DO UPDATE SET project_name = COALESCE(excluded.project_name, session_metadata.project_name), project_path = COALESCE(excluded.project_path, session_metadata.project_path)",
  ).run(sessionId, projectName ?? null, projectPath ?? null);
}

/** The extension that created a session over `chat:createSession`; null for every other session. */
export function getSessionCreatedByExtension(sessionId: string): string | null {
  const row = getDb().query("SELECT created_by_extension FROM session_metadata WHERE session_id = ?").get(sessionId) as { created_by_extension: string | null } | null;
  return row?.created_by_extension ?? null;
}

export function setSessionCreatedByExtension(sessionId: string, extensionId: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, created_by_extension) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET created_by_extension = excluded.created_by_extension",
  ).run(sessionId, extensionId);
}

/** Record which session a /clear started from */
export function setSessionClearedFrom(sessionId: string, sourceSessionId: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, cleared_from) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET cleared_from = excluded.cleared_from",
  ).run(sessionId, sourceSessionId);
}

/** Session this one was cleared from, or null when it wasn't started by /clear */
export function getSessionClearedFrom(sessionId: string): string | null {
  const row = getDb()
    .query("SELECT cleared_from FROM session_metadata WHERE session_id = ?")
    .get(sessionId) as { cleared_from: string | null } | null;
  return row?.cleared_from ?? null;
}

export function deleteSessionMetadata(sessionId: string): void {
  getDb().query("DELETE FROM session_metadata WHERE session_id = ?").run(sessionId);
}

/**
 * Record that a session was superseded by a provider-minted id.
 *
 * Called when the provider announces the swap, so a tab still holding the old id
 * can be pointed at the conversation instead of reloading into an empty one.
 * Written on the OLD row: the new id is the canonical one from here on.
 */
export function setSessionMigratedTo(oldSessionId: string, newSessionId: string): void {
  if (oldSessionId === newSessionId) return;
  const database = getDb();
  database.transaction(() => {
    // A provider's real thread id replaces the draft id on the first turn.
    // Carry explicit choices with it before reconnect reads session_state.
    // Keep any choices already made on the destination (including thinking OFF).
    database.query(`
      INSERT INTO session_metadata (
        session_id, project_name, project_path, provider_id, account_id, codex_account_id,
        model, effort, thinking_budget, design_slug, permission_mode, spawned_by, spawn_depth, assistant
      )
      SELECT
        ?, project_name, project_path, provider_id, account_id, codex_account_id,
        model, effort, thinking_budget, design_slug, permission_mode, spawned_by, spawn_depth, assistant
      FROM session_metadata WHERE session_id = ?
      ON CONFLICT(session_id) DO UPDATE SET
        project_name = COALESCE(session_metadata.project_name, excluded.project_name),
        project_path = COALESCE(session_metadata.project_path, excluded.project_path),
        provider_id = COALESCE(session_metadata.provider_id, excluded.provider_id),
        account_id = COALESCE(session_metadata.account_id, excluded.account_id),
        codex_account_id = COALESCE(session_metadata.codex_account_id, excluded.codex_account_id),
        model = COALESCE(session_metadata.model, excluded.model),
        effort = COALESCE(session_metadata.effort, excluded.effort),
        thinking_budget = COALESCE(session_metadata.thinking_budget, excluded.thinking_budget),
        design_slug = COALESCE(session_metadata.design_slug, excluded.design_slug),
        permission_mode = COALESCE(session_metadata.permission_mode, excluded.permission_mode),
        spawned_by = COALESCE(session_metadata.spawned_by, excluded.spawned_by),
        spawn_depth = MAX(session_metadata.spawn_depth, excluded.spawn_depth),
        -- Only ever raised: the destination row usually exists already (codex writes its
        -- metadata before announcing the swap) with the column at its default 0.
        assistant = MAX(session_metadata.assistant, excluded.assistant)
    `).run(newSessionId, oldSessionId);
    database.query(
      "INSERT INTO session_metadata (session_id, migrated_to) VALUES (?, ?) " +
      "ON CONFLICT(session_id) DO UPDATE SET migrated_to = excluded.migrated_to",
    ).run(oldSessionId, newSessionId);
    // The extension that created the session, and what it bound to it, follow the session:
    // left on the old id, an extension could neither drive its session nor keep its policy.
    database.query(`
      UPDATE session_metadata SET created_by_extension = (SELECT created_by_extension FROM session_metadata WHERE session_id = ?)
      WHERE session_id = ? AND created_by_extension IS NULL
    `).run(oldSessionId, newSessionId);
    database.query(
      "UPDATE OR IGNORE extension_session_bindings SET session_id = ? WHERE session_id = ?",
    ).run(newSessionId, oldSessionId);
    database.query("DELETE FROM extension_session_bindings WHERE session_id = ?").run(oldSessionId);
  })();
}

/**
 * Follow the migration chain to the id that actually owns the transcript.
 *
 * Returns the input unchanged when nothing was migrated. The walk is capped and
 * tracks what it has seen, so a cycle introduced by bad data cannot spin here.
 */
export function resolveMigratedSession(sessionId: string): string {
  const query = getDb().query("SELECT migrated_to FROM session_metadata WHERE session_id = ?");
  const seen = new Set<string>([sessionId]);
  let current = sessionId;
  for (let hops = 0; hops < 8; hops++) {
    const row = query.get(current) as { migrated_to: string | null } | null;
    const next = row?.migrated_to;
    if (!next || seen.has(next)) return current;
    seen.add(next);
    current = next;
  }
  return current;
}

/**
 * Every id a session has been known by: its canonical id first, then the ids that migrated into
 * it (a Codex chat is renamed during its first turn). Capped, so bad data cannot make it grow.
 */
export function sessionIdAliases(sessionId: string, max = 16): string[] {
  const canonical = resolveMigratedSession(sessionId);
  const out = [canonical];
  const query = getDb().query("SELECT session_id FROM session_metadata WHERE migrated_to = ?");
  for (let i = 0; i < out.length && out.length < max; i++) {
    for (const row of query.all(out[i]!) as Array<{ session_id: string }>) {
      if (!out.includes(row.session_id)) out.push(row.session_id);
    }
  }
  return out;
}

/** Provider that owns a session — source of truth for WS routing across restarts. */
export function getSessionProvider(sessionId: string): string | null {
  const row = getDb().query("SELECT provider_id FROM session_metadata WHERE session_id = ?").get(sessionId) as { provider_id: string | null } | null;
  return row?.provider_id ?? null;
}

export function setSessionProvider(sessionId: string, providerId: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, provider_id) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET provider_id = excluded.provider_id",
  ).run(sessionId, providerId);
}

/** Codex account bound to a session (sticky across restarts). */
export function getSessionCodexAccount(sessionId: string): string | null {
  const row = getDb().query("SELECT codex_account_id FROM session_metadata WHERE session_id = ?").get(sessionId) as { codex_account_id: string | null } | null;
  return row?.codex_account_id ?? null;
}

export function setSessionCodexAccount(sessionId: string, accountId: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, codex_account_id) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET codex_account_id = excluded.codex_account_id",
  ).run(sessionId, accountId);
}

/**
 * Claude account bound to a session (sticky across restarts).
 *
 * The prompt cache is scoped per account, so a session that switches accounts pays
 * a full cache write of its entire transcript instead of a cache read. Binding keeps
 * consecutive turns on one account; the rate-limit / usage-limit / auth paths rebind
 * when they genuinely have to move.
 */
export function getSessionAccount(sessionId: string): string | null {
  const row = getDb().query("SELECT account_id FROM session_metadata WHERE session_id = ?").get(sessionId) as { account_id: string | null } | null;
  return row?.account_id ?? null;
}

export function setSessionAccount(sessionId: string, accountId: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, account_id) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET account_id = excluded.account_id",
  ).run(sessionId, accountId);
}

/** Per-session model override; null when session uses provider default */
export function getSessionModel(sessionId: string): string | null {
  const row = getDb().query("SELECT model FROM session_metadata WHERE session_id = ?").get(sessionId) as { model: string | null } | null;
  return row?.model ?? null;
}

export function setSessionModel(sessionId: string, model: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, model) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET model = excluded.model",
  ).run(sessionId, model);
}

/** Per-session effort override; null when session uses provider default */
export function getSessionEffort(sessionId: string): string | null {
  const row = getDb().query("SELECT effort FROM session_metadata WHERE session_id = ?").get(sessionId) as { effort: string | null } | null;
  return row?.effort ?? null;
}

export function setSessionEffort(sessionId: string, effort: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, effort) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET effort = excluded.effort",
  ).run(sessionId, effort);
}

/** Per-session thinking tri-state (see THINKING_ADAPTIVE); null = inherit provider config */
export function getSessionThinking(sessionId: string): number | null {
  const row = getDb().query("SELECT thinking_budget FROM session_metadata WHERE session_id = ?").get(sessionId) as { thinking_budget: number | null } | null;
  return row?.thinking_budget ?? null;
}

export function setSessionThinking(sessionId: string, budget: number | null): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, thinking_budget) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET thinking_budget = excluded.thinking_budget",
  ).run(sessionId, budget);
}

/** Design this session works on (`designs/<slug>/`); null for an ordinary chat. */
export function getSessionDesignSlug(sessionId: string): string | null {
  const row = getDb().query("SELECT design_slug FROM session_metadata WHERE session_id = ?").get(sessionId) as { design_slug: string | null } | null;
  return row?.design_slug ?? null;
}

export function setSessionDesignSlug(sessionId: string, slug: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, design_slug) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET design_slug = excluded.design_slug",
  ).run(sessionId, slug);
}

/** Design slugs for many sessions at once (history lists); sessions without one are absent. */
export function getSessionDesignSlugs(sessionIds: string[]): Record<string, string> {
  const result: Record<string, string> = {};
  // Chunked well under SQLite's bound-parameter limit, which a long history page can reach.
  for (let i = 0; i < sessionIds.length; i += 500) {
    const chunk = sessionIds.slice(i, i + 500);
    const placeholders = chunk.map(() => "?").join(", ");
    const rows = getDb().query(
      `SELECT session_id, design_slug FROM session_metadata WHERE design_slug IS NOT NULL AND session_id IN (${placeholders})`,
    ).all(...chunk) as { session_id: string; design_slug: string }[];
    for (const r of rows) result[r.session_id] = r.design_slug;
  }
  return result;
}

/** Permission mode stored for this session; null = the caller's or provider's default applies. */
export function getSessionPermissionMode(sessionId: string): string | null {
  const row = getDb().query("SELECT permission_mode FROM session_metadata WHERE session_id = ?").get(sessionId) as { permission_mode: string | null } | null;
  return row?.permission_mode ?? null;
}

/**
 * The mode stored for the session under any id it has been known by (a Codex chat takes its
 * thread's id during its first turn); null when none was ever stored for it.
 */
export function getStoredPermissionModeAnyAlias(sessionId: string): string | null {
  for (const id of sessionIdAliases(sessionId)) {
    const mode = getSessionPermissionMode(id);
    if (mode) return mode;
  }
  return null;
}

export function setSessionPermissionMode(sessionId: string, mode: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, permission_mode) VALUES (?, ?) ON CONFLICT(session_id) DO UPDATE SET permission_mode = excluded.permission_mode",
  ).run(sessionId, mode);
}

/**
 * Give a fork the design identity of its source, so forking a design chat yields another
 * design chat rather than an ordinary one that has quietly lost its instructions and its
 * safer permission default. A no-op for a source that is not a design session.
 */
export function copySessionDesignSettings(sourceSessionId: string, targetSessionId: string): void {
  if (sourceSessionId === targetSessionId) return;
  const slug = getSessionDesignSlug(sourceSessionId);
  if (!slug) return;
  getDb().transaction(() => {
    setSessionDesignSlug(targetSessionId, slug);
    const mode = getSessionPermissionMode(sourceSessionId);
    if (mode) setSessionPermissionMode(targetSessionId, mode);
  })();
}

/** True when the session is a PPM Assistant session, by its own row only — see `isAssistantSession`. */
export function getSessionIsAssistant(sessionId: string): boolean {
  const row = getDb().query("SELECT assistant FROM session_metadata WHERE session_id = ?").get(sessionId) as { assistant: number } | null;
  return row?.assistant === 1;
}

/** Mark a session as a PPM Assistant session. There is no unmarking: a session never stops being one. */
export function setSessionAssistant(sessionId: string): void {
  getDb().query(
    "INSERT INTO session_metadata (session_id, assistant) VALUES (?, 1) ON CONFLICT(session_id) DO UPDATE SET assistant = 1",
  ).run(sessionId);
}

/**
 * Everything a fork inherits from its source besides the transcript: the design identity and
 * the Assistant mark. A fork of an Assistant chat that came out ordinary would run under the
 * provider's default mode — usually bypass — with none of the Assistant's instructions.
 */
export function copySessionForkSettings(sourceSessionId: string, targetSessionId: string): void {
  if (sourceSessionId === targetSessionId) return;
  copySessionDesignSettings(sourceSessionId, targetSessionId);
  if (getSessionIsAssistant(sourceSessionId)) setSessionAssistant(targetSessionId);
}

// ---------------------------------------------------------------------------
// Unread tracking
// ---------------------------------------------------------------------------

export interface UnreadEntry {
  sessionId: string;
  unreadCount: number;
  unreadType: string | null;
  projectName: string | null;
  sessionTitle: string | null;
}

/** Increment unread count for a session and set the notification type + title snapshot.
 *
 *  Row-creating, like {@link setSessionUnread}. A session PPM did not create — resumed
 *  here, or started in the CLI — has no `session_metadata` row, and an UPDATE against a
 *  missing row silently dropped the unread entry altogether.
 *
 *  `project_name` is filled in the same statement so the bell can group and open the
 *  session, and the COALESCE keeps the *stored* name: a name arriving later is not
 *  evidence the session moved, and letting it win would let a stale name in a persisted
 *  tab's URL overwrite a good one. */
export function incrementSessionUnread(sessionId: string, type: string, title?: string | null, projectName?: string | null): void {
  getDb().query(
    `INSERT INTO session_metadata (session_id, unread_count, unread_type, last_known_title, project_name)
     VALUES (?, 1, ?, ?, ?)
     ON CONFLICT(session_id) DO UPDATE SET
       unread_count = session_metadata.unread_count + 1,
       unread_type = excluded.unread_type,
       last_known_title = COALESCE(excluded.last_known_title, session_metadata.last_known_title),
       project_name = COALESCE(session_metadata.project_name, excluded.project_name)`,
  ).run(sessionId, type, title ?? null, projectName ?? null);
}

/** Manually mark a session unread (idempotent: SETS count to 1, not increment; row-creating).
 *  project_name is set so unread entries are clearable cross-device (clearForSession skips when empty). */
export function setSessionUnread(sessionId: string, type: string, title?: string | null, projectName?: string | null): void {
  getDb().query(
    `INSERT INTO session_metadata (session_id, unread_count, unread_type, last_known_title, project_name)
     VALUES (?, 1, ?, ?, ?)
     ON CONFLICT(session_id) DO UPDATE SET
       unread_count = 1,
       unread_type = excluded.unread_type,
       last_known_title = COALESCE(excluded.last_known_title, session_metadata.last_known_title),
       project_name = COALESCE(session_metadata.project_name, excluded.project_name)`,
  ).run(sessionId, type, title ?? null, projectName ?? null);
}

/** Mark several sessions as read in one transaction.
 *  Clearing is project-agnostic — the read route never looked at the project segment —
 *  so this works for rows whose project is unknown or names a project that no longer
 *  exists, which is exactly the set that could not be cleared before. */
export function clearSessionUnreadMany(sessionIds: string[]): void {
  if (sessionIds.length === 0) return;
  const db = getDb();
  const stmt = db.query("UPDATE session_metadata SET unread_count = 0, unread_type = NULL WHERE session_id = ?");
  db.transaction(() => {
    for (const id of sessionIds) stmt.run(id);
  })();
}

/** Mark a session as read (reset unread count) */
export function clearSessionUnread(sessionId: string): void {
  getDb().query(
    "UPDATE session_metadata SET unread_count = 0, unread_type = NULL WHERE session_id = ?",
  ).run(sessionId);
}

/** Unread count for one session; 0 when it has no row. A browser clears it the moment the session is on screen. */
export function getSessionUnreadCount(sessionId: string): number {
  const row = getDb().query(
    "SELECT unread_count FROM session_metadata WHERE session_id = ?",
  ).get(sessionId) as { unread_count: number } | null;
  return row?.unread_count ?? 0;
}

/** Get all sessions with unread > 0 */
export function getAllUnread(): UnreadEntry[] {
  const rows = getDb().query(
    `SELECT m.session_id, m.unread_count, m.unread_type, m.project_name, COALESCE(t.title, m.last_known_title) AS title
     FROM session_metadata m LEFT JOIN session_titles t ON m.session_id = t.session_id
     WHERE m.unread_count > 0`,
  ).all() as { session_id: string; unread_count: number; unread_type: string | null; project_name: string | null; title: string | null }[];
  return rows.map((r) => ({ sessionId: r.session_id, unreadCount: r.unread_count, unreadType: r.unread_type, projectName: r.project_name, sessionTitle: r.title }));
}

// ---------------------------------------------------------------------------
// Session title helpers (user-set titles persisted in PPM DB)
// ---------------------------------------------------------------------------

export function getSessionTitle(sessionId: string): string | null {
  const row = getDb().query("SELECT title FROM session_titles WHERE session_id = ?").get(sessionId) as { title: string } | null;
  return row?.title ?? null;
}

export function setSessionTitle(sessionId: string, title: string): void {
  getDb().query(
    "INSERT INTO session_titles (session_id, title, updated_at) VALUES (?, ?, datetime('now')) ON CONFLICT(session_id) DO UPDATE SET title = excluded.title, updated_at = excluded.updated_at",
  ).run(sessionId, title);
}

/** Bulk-fetch DB titles for a list of session IDs. Returns map of id → title. */
export function getSessionTitles(sessionIds: string[]): Record<string, string> {
  if (sessionIds.length === 0) return {};
  const placeholders = sessionIds.map(() => "?").join(", ");
  const rows = getDb().query(
    `SELECT session_id, title FROM session_titles WHERE session_id IN (${placeholders})`,
  ).all(...sessionIds) as { session_id: string; title: string }[];
  const result: Record<string, string> = {};
  for (const r of rows) result[r.session_id] = r.title;
  return result;
}

// ---------------------------------------------------------------------------
// Session pin helpers
// ---------------------------------------------------------------------------

export function pinSession(sessionId: string): void {
  getDb().query(
    "INSERT INTO session_pins (session_id, pinned_at) VALUES (?, datetime('now')) ON CONFLICT(session_id) DO UPDATE SET pinned_at = datetime('now')",
  ).run(sessionId);
}

export function unpinSession(sessionId: string): void {
  getDb().query("DELETE FROM session_pins WHERE session_id = ?").run(sessionId);
}

export function getPinnedSessionIds(): Set<string> {
  const rows = getDb().query("SELECT session_id FROM session_pins ORDER BY pinned_at DESC").all() as { session_id: string }[];
  return new Set(rows.map((r) => r.session_id));
}

/** @deprecated Legacy cleanup — removes from old session_map if present */
export function deleteSessionMapping(sessionId: string): void {
  getDb().query("DELETE FROM session_map WHERE ppm_id = ? OR sdk_id = ?").run(sessionId, sessionId);
}

export function deleteSessionTitle(sessionId: string): void {
  getDb().query("DELETE FROM session_titles WHERE session_id = ?").run(sessionId);
}

// ---------------------------------------------------------------------------
// Usage history helpers
// ---------------------------------------------------------------------------

export interface UsageRow {
  id: number;
  cost_usd: number | null;
  input_tokens: number | null;
  output_tokens: number | null;
  model: string | null;
  session_id: string | null;
  project_name: string | null;
  five_hour_pct: number | null;
  weekly_pct: number | null;
  recorded_at: string;
}

export function insertUsageRecord(record: {
  costUsd?: number;
  inputTokens?: number;
  outputTokens?: number;
  model?: string;
  sessionId?: string;
  projectName?: string;
  fiveHourPct?: number;
  weeklyPct?: number;
}): void {
  getDb().query(
    "INSERT INTO usage_history (cost_usd, input_tokens, output_tokens, model, session_id, project_name, five_hour_pct, weekly_pct) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
  ).run(
    record.costUsd ?? null, record.inputTokens ?? null, record.outputTokens ?? null,
    record.model ?? null, record.sessionId ?? null, record.projectName ?? null,
    record.fiveHourPct ?? null, record.weeklyPct ?? null,
  );
}

export function getUsageSince(since: string): UsageRow[] {
  return getDb().query(
    "SELECT * FROM usage_history WHERE recorded_at >= ? ORDER BY recorded_at DESC",
  ).all(since) as UsageRow[];
}

// ---------------------------------------------------------------------------
// Per-turn token accounting
// ---------------------------------------------------------------------------

export interface TurnUsageRow {
  id: number;
  session_id: string;
  model: string | null;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  context_window: number | null;
  cost_usd: number | null;
  cold_start: number;
  cold_reason: string | null;
  account_id: string | null;
  account_label: string | null;
  context_tokens: number | null;
  cache_ttl_ms: number | null;
  compacted_at: number | null;
  recorded_at: string;
}

export function insertTurnUsage(record: {
  sessionId: string;
  model?: string;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  contextWindow?: number;
  costUsd?: number;
  coldStart: boolean;
  coldReason?: string;
  accountId?: string;
  accountLabel?: string;
  contextTokens?: number;
  cacheTtlMs?: number;
  compactedAt?: number;
}): void {
  getDb().query(
    `INSERT INTO turn_usage
       (session_id, model, input_tokens, output_tokens, cache_read_tokens,
        cache_write_tokens, context_window, cost_usd, cold_start, cold_reason,
        account_id, account_label, context_tokens, cache_ttl_ms, compacted_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
  ).run(
    record.sessionId, record.model ?? null,
    record.inputTokens, record.outputTokens,
    record.cacheReadTokens, record.cacheWriteTokens,
    record.contextWindow ?? null, record.costUsd ?? null,
    record.coldStart ? 1 : 0, record.coldReason ?? null,
    record.accountId ?? null, record.accountLabel ?? null,
    record.contextTokens ?? null, record.cacheTtlMs ?? null, record.compactedAt ?? null,
  );
}

/**
 * When this session last wrote its prompt cache, and what it would cost to write again.
 *
 * The idle notice used to be answerable only from the live `SessionEntry`, which is dropped
 * five minutes after the last tab disconnects — while the cache it describes lives for an
 * hour. So the notice appeared only for a session left connected and went silent for exactly
 * the session reopened the next morning, which is the one it exists for. These three columns
 * are already written on every turn; reading them back is the whole fix.
 */
export function getLastTurnCacheState(sessionId: string): {
  endedAtMs: number;
  prefixTokens: number;
  contextTokens?: number;
  cacheTtlMs?: number;
  compactedAt?: number;
  /** The account that cache was written on — Anthropic scopes a prompt cache per account. */
  accountId?: string;
} | null {
  const row = getDb().query(
    `SELECT input_tokens, cache_read_tokens, cache_write_tokens, context_tokens, cache_ttl_ms, compacted_at, account_id, recorded_at
       FROM turn_usage WHERE session_id = ? ORDER BY id DESC LIMIT 1`,
  ).get(sessionId) as Pick<
    TurnUsageRow,
    "input_tokens" | "cache_read_tokens" | "cache_write_tokens" | "context_tokens" | "cache_ttl_ms" | "compacted_at" | "account_id" | "recorded_at"
  > | null;
  if (!row?.recorded_at) return null;

  // `datetime('now')` is UTC and writes no zone suffix, which `Date` then reads as LOCAL
  // time — seven hours adrift in Asia/Saigon, enough to make the idle window come out
  // negative and silence the notice on precisely the machines it was rebuilt for.
  const endedAtMs = Date.parse(`${row.recorded_at.replace(" ", "T")}Z`);
  if (!Number.isFinite(endedAtMs)) return null;

  return {
    endedAtMs,
    prefixTokens: row.input_tokens + row.cache_read_tokens + row.cache_write_tokens,
    ...(row.context_tokens != null && { contextTokens: row.context_tokens }),
    ...(row.cache_ttl_ms != null && { cacheTtlMs: row.cache_ttl_ms }),
    ...(row.compacted_at != null && { compactedAt: row.compacted_at }),
    ...(row.account_id != null && { accountId: row.account_id }),
  };
}

/** Most recent turns first — the debug dialog shows the tail of a session. */
export function listTurnUsage(sessionId: string, limit = 30): TurnUsageRow[] {
  return getDb().query(
    "SELECT * FROM turn_usage WHERE session_id = ? ORDER BY id DESC LIMIT ?",
  ).all(sessionId, limit) as TurnUsageRow[];
}

// ---------------------------------------------------------------------------
// Proxy request logging helpers
// ---------------------------------------------------------------------------

export type ProxyRequestStatus = "success" | "error" | "rate_limited";

// Best-effort: a logging failure must never break the proxy request flow.
export function insertProxyRequest(record: {
  endpoint: string;
  model?: string;
  accountId?: string;
  accountLabel?: string;
  callerIp?: string;
  callerUa?: string;
  status: ProxyRequestStatus;
  durationMs?: number;
}): void {
  try {
    getDb().query(
      "INSERT INTO proxy_requests (endpoint, model, account_id, account_label, caller_ip, caller_ua, status, duration_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    ).run(
      record.endpoint, record.model ?? null, record.accountId ?? null,
      record.accountLabel ?? null, record.callerIp ?? null, record.callerUa ?? null,
      record.status, record.durationMs ?? null,
    );
  } catch (e) {
    proxyLog.error(`failed to log proxy request:`, (e as Error).message);
  }
}

export function cleanupOldProxyRequests(days = 30): number {
  const cutoff = new Date(Date.now() - days * 86_400_000).toISOString();
  const result = getDb().run(
    "DELETE FROM proxy_requests WHERE created_at < ?",
    [cutoff],
  );
  return result.changes;
}

export interface ProxyStatsBucket {
  model: string | null;
  account_label: string | null;
  caller_ip: string | null;
  count: number;
}

export function getProxyStats(): { lastHour: ProxyStatsBucket[]; last24h: ProxyStatsBucket[]; total: number } {
  const lastHour = getDb().query(
    "SELECT model, account_label, caller_ip, COUNT(*) as count FROM proxy_requests WHERE created_at >= datetime('now', '-1 hour') GROUP BY model, account_label, caller_ip ORDER BY count DESC",
  ).all() as ProxyStatsBucket[];

  const last24h = getDb().query(
    "SELECT model, account_label, caller_ip, COUNT(*) as count FROM proxy_requests WHERE created_at >= datetime('now', '-24 hours') GROUP BY model, account_label, caller_ip ORDER BY count DESC",
  ).all() as ProxyStatsBucket[];

  const totalRow = getDb().query(
    "SELECT COUNT(*) as count FROM proxy_requests",
  ).get() as { count: number };

  return { lastHour, last24h, total: totalRow.count };
}

export function getDbFilePath(): string {
  return getDbPath();
}

// ---------------------------------------------------------------------------
// Usage limit snapshot helpers
//
// Shared by every provider that reports a quota. `provider` scopes a row; the
// physical table keeps its historical `claude_` name (see migration 43).
// Each accessor defaults to "claude" so the pre-existing Claude callers read
// exactly the rows they always did.
// ---------------------------------------------------------------------------

export const DEFAULT_USAGE_PROVIDER = "claude";

export interface LimitSnapshotRow {
  id: number;
  account_id: string | null;
  provider: string;
  five_hour_util: number | null;
  five_hour_resets_at: string | null;
  weekly_util: number | null;
  weekly_resets_at: string | null;
  weekly_opus_util: number | null;
  weekly_opus_resets_at: string | null;
  weekly_sonnet_util: number | null;
  weekly_sonnet_resets_at: string | null;
  /** JSON {@link import("../shared/usage-extra.ts").UsageExtra}: per-model weekly limits, reset credits. */
  extra_json?: string | null;
  recorded_at: string;
}

export function insertLimitSnapshot(
  data: Omit<LimitSnapshotRow, "id" | "recorded_at" | "provider"> & { provider?: string },
): void {
  getDb().query(
    `INSERT INTO claude_limit_snapshots
      (provider, account_id, five_hour_util, five_hour_resets_at, weekly_util, weekly_resets_at,
       weekly_opus_util, weekly_opus_resets_at, weekly_sonnet_util, weekly_sonnet_resets_at, extra_json)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
  ).run(
    data.provider ?? DEFAULT_USAGE_PROVIDER,
    data.account_id ?? null,
    data.five_hour_util ?? null, data.five_hour_resets_at ?? null,
    data.weekly_util ?? null, data.weekly_resets_at ?? null,
    data.weekly_opus_util ?? null, data.weekly_opus_resets_at ?? null,
    data.weekly_sonnet_util ?? null, data.weekly_sonnet_resets_at ?? null,
    data.extra_json ?? null,
  );
}

export function getLatestLimitSnapshot(provider = DEFAULT_USAGE_PROVIDER): LimitSnapshotRow | null {
  return getDb().query(
    "SELECT * FROM claude_limit_snapshots WHERE provider = ? ORDER BY recorded_at DESC, id DESC LIMIT 1",
  ).get(provider) as LimitSnapshotRow | null;
}

export function getLatestSnapshotForAccount(
  accountId: string,
  provider = DEFAULT_USAGE_PROVIDER,
): LimitSnapshotRow | null {
  return getDb().query(
    `SELECT * FROM claude_limit_snapshots WHERE account_id = ? AND provider = ?
     ORDER BY recorded_at DESC, id DESC LIMIT 1`,
  ).get(accountId, provider) as LimitSnapshotRow | null;
}

export function getAllLatestSnapshots(provider = DEFAULT_USAGE_PROVIDER): LimitSnapshotRow[] {
  return getDb().query(
    `SELECT s.* FROM claude_limit_snapshots s
     INNER JOIN (
       SELECT account_id, MAX(id) as max_id
       FROM claude_limit_snapshots WHERE account_id IS NOT NULL AND provider = ?
       GROUP BY account_id
     ) latest ON s.id = latest.max_id`,
  ).all(provider) as LimitSnapshotRow[];
}

export function touchSnapshotTimestamp(accountId: string, provider = DEFAULT_USAGE_PROVIDER): void {
  getDb().query(
    `UPDATE claude_limit_snapshots SET recorded_at = datetime('now')
     WHERE id = (SELECT id FROM claude_limit_snapshots WHERE account_id = ? AND provider = ?
                 ORDER BY recorded_at DESC, id DESC LIMIT 1)`,
  ).run(accountId, provider);
}

export function deleteSnapshotsForAccount(accountId: string): void {
  getDb().query("DELETE FROM claude_limit_snapshots WHERE account_id = ?").run(accountId);
}

/** Get all snapshots for an account within the last N hours (default 7 days = 168h) */
export function getSnapshotHistory(
  accountId: string,
  hours = 168,
  provider = DEFAULT_USAGE_PROVIDER,
): LimitSnapshotRow[] {
  return getDb().query(
    `SELECT * FROM claude_limit_snapshots
     WHERE account_id = ? AND provider = ? AND recorded_at > datetime('now', '-' || ? || ' hours')
     ORDER BY recorded_at ASC`,
  ).all(accountId, provider, hours) as LimitSnapshotRow[];
}

export function cleanupOldLimitSnapshots(): void {
  getDb().query(
    "DELETE FROM claude_limit_snapshots WHERE recorded_at < datetime('now', '-7 days')",
  ).run();
}

// ---------------------------------------------------------------------------
// Connection helpers
// ---------------------------------------------------------------------------

export interface ConnectionRow {
  id: number;
  type: DbType;
  name: string;
  connection_config: string;
  group_name: string | null;
  color: string | null;
  /** 1 = readonly (default), 0 = writable. UI-only toggle — CLI cannot change this. */
  readonly: number;
  /** 1 = available to the AI chat (default), 0 = `ppm db` run from a chat neither lists nor opens it. */
  ai_access: number;
  sort_order: number;
  created_at: string;
  updated_at: string;
}

/** Parsed config stored in connection_config JSON: a file, or a URL plus the connection form's settings. */
export type ConnectionConfig = StoredConnectionConfig;

/** Encrypt a connection config object for storage */
function encryptConfig(config: ConnectionConfig): string {
  return encrypt(JSON.stringify(config));
}

/** Decrypt a stored connection_config string, with fallback for pre-migration plaintext */
export function decryptConfig(encrypted: string): ConnectionConfig {
  let decryptError: unknown;
  try {
    return JSON.parse(decrypt(encrypted));
  } catch (e) {
    decryptError = e;
  }
  // Fallback: might be plaintext (pre-migration or test DB)
  try {
    return JSON.parse(encrypted);
  } catch (e) {
    // Neither: the key it was encrypted with is gone or changed, which would otherwise surface
    // as a bare JSON syntax error. Never the config or the ciphertext.
    log.error(`A saved connection's config could not be decrypted: ${(decryptError as Error)?.message ?? decryptError}`);
    throw e;
  }
}

/** Get decrypted connection config by connection ID */
export function getConnectionConfig(id: number): ConnectionConfig | null {
  const conn = getConnectionById(id);
  if (!conn) return null;
  return decryptConfig(conn.connection_config);
}

export function getConnections(): ConnectionRow[] {
  return getDb().query(
    "SELECT * FROM connections ORDER BY sort_order, id",
  ).all() as ConnectionRow[];
}

export function getConnectionById(id: number): ConnectionRow | null {
  return getDb().query("SELECT * FROM connections WHERE id = ?").get(id) as ConnectionRow | null;
}

export function getConnectionByName(name: string): ConnectionRow | null {
  return getDb().query("SELECT * FROM connections WHERE name = ?").get(name) as ConnectionRow | null;
}

/** Resolve a connection by name or numeric ID */
export function resolveConnection(nameOrId: string): ConnectionRow | null {
  const asNum = Number(nameOrId);
  if (!Number.isNaN(asNum) && Number.isInteger(asNum)) {
    return getConnectionById(asNum) ?? getConnectionByName(nameOrId);
  }
  return getConnectionByName(nameOrId);
}

export function insertConnection(
  type: DbType, name: string, config: ConnectionConfig,
  groupName?: string | null, color?: string | null,
): ConnectionRow {
  const maxOrder = (getDb().query("SELECT COALESCE(MAX(sort_order), -1) as m FROM connections").get() as { m: number }).m;
  getDb().query(
    "INSERT INTO connections (type, name, connection_config, group_name, color, sort_order) VALUES (?, ?, ?, ?, ?, ?)",
  ).run(type, name, encryptConfig(config), groupName ?? null, color ?? null, maxOrder + 1);
  return getConnectionByName(name)!;
}

/** Move every connection in folder `from` into `to`, or out of any folder for null; the count moved. */
export function moveConnectionGroup(from: string, to: string | null): number {
  const result = getDb().query(
    "UPDATE connections SET group_name = ?, updated_at = datetime('now') WHERE group_name = ?",
  ).run(to, from);
  return result.changes;
}

export function deleteConnection(nameOrId: string): boolean {
  const conn = resolveConnection(nameOrId);
  if (!conn) return false;
  getDb().query("DELETE FROM connections WHERE id = ?").run(conn.id);
  return true;
}

export function updateConnection(
  id: number,
  updates: { name?: string; config?: ConnectionConfig; groupName?: string | null; color?: string | null; readonly?: number; aiAccess?: number; sortOrder?: number },
): void {
  const sets: string[] = [];
  const vals: unknown[] = [];
  if (updates.name !== undefined) { sets.push("name = ?"); vals.push(updates.name); }
  if (updates.config !== undefined) { sets.push("connection_config = ?"); vals.push(encryptConfig(updates.config)); }
  if (updates.groupName !== undefined) { sets.push("group_name = ?"); vals.push(updates.groupName); }
  if (updates.color !== undefined) { sets.push("color = ?"); vals.push(updates.color); }
  if (updates.readonly !== undefined) { sets.push("readonly = ?"); vals.push(updates.readonly); }
  if (updates.aiAccess !== undefined) { sets.push("ai_access = ?"); vals.push(updates.aiAccess); }
  if (updates.sortOrder !== undefined) { sets.push("sort_order = ?"); vals.push(updates.sortOrder); }
  if (sets.length === 0) return;
  sets.push("updated_at = datetime('now')");
  vals.push(id);
  getDb().query(`UPDATE connections SET ${sets.join(", ")} WHERE id = ?`).run(...(vals as SQLQueryBindings[]));
}

// ---------------------------------------------------------------------------
// Table cache helpers
// ---------------------------------------------------------------------------

export interface TableCacheRow {
  id: number;
  connection_id: number;
  table_name: string;
  schema_name: string;
  row_count: number;
  cached_at: string;
}

export function getCachedTables(connectionId: number): TableCacheRow[] {
  return getDb().query(
    "SELECT * FROM connection_table_cache WHERE connection_id = ? ORDER BY schema_name, table_name",
  ).all(connectionId) as TableCacheRow[];
}

export function upsertTableCache(connectionId: number, tableName: string, schemaName: string, rowCount: number): void {
  getDb().query(
    `INSERT INTO connection_table_cache (connection_id, table_name, schema_name, row_count, cached_at)
     VALUES (?, ?, ?, ?, datetime('now'))
     ON CONFLICT(connection_id, schema_name, table_name)
     DO UPDATE SET row_count = excluded.row_count, cached_at = excluded.cached_at`,
  ).run(connectionId, tableName, schemaName, rowCount);
}

export function deleteTableCache(connectionId: number): void {
  getDb().query("DELETE FROM connection_table_cache WHERE connection_id = ?").run(connectionId);
}

export function searchTableCache(query: string): Array<TableCacheRow & { connection_name: string; connection_type: string; connection_color: string | null }> {
  // Split on spaces so "company parent" matches "company_parents", "company.parent", etc.
  const words = query.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const escaped = words.map((w) => w.replace(/[%_\\]/g, "\\$&"));
  const likeParams = escaped.map((w) => `%${w}%`);
  const whereClauses = likeParams.map(() => `tc.table_name LIKE ? ESCAPE '\\'`).join(" AND ");
  // Scoring: exact match (0) > prefix (1) > contains (2), then shorter name first
  const scoreExpr = `CASE
    WHEN LOWER(tc.table_name) = ? THEN 0
    WHEN LOWER(tc.table_name) LIKE ? ESCAPE '\\' THEN 1
    ELSE 2
  END`;
  const exactParam = words.join("_").toLowerCase();
  const prefixParam = `${escaped[0]}%`;
  return getDb().query(
    `SELECT tc.*, c.name as connection_name, c.type as connection_type, c.color as connection_color
     FROM connection_table_cache tc
     JOIN connections c ON tc.connection_id = c.id
     WHERE ${whereClauses}
     ORDER BY (${scoreExpr}), LENGTH(tc.table_name), tc.table_name, c.name
     LIMIT 50`,
  ).all(...likeParams, exactParam, prefixParam) as Array<TableCacheRow & { connection_name: string; connection_type: string; connection_color: string | null }>;
}

// ---------------------------------------------------------------------------
// Account helpers
// ---------------------------------------------------------------------------

export interface AccountRow {
  id: string;
  label: string | null;
  email: string | null;
  access_token: string;
  refresh_token: string;
  expires_at: number | null;
  status: "active" | "cooldown" | "disabled";
  cooldown_until: number | null;
  priority: number;
  total_requests: number;
  last_used_at: number | null;
  profile_json: string | null;
  created_at: number;
  /** When the current OAuth grant was issued. NULL for rows predating this column. */
  granted_at: number | null;
  /** Server-reported refresh-token expiry, when the token endpoint provides one. */
  refresh_expires_at: number | null;
  /** Set once the OAuth server rejects the refresh token; only a fresh sign-in clears it. */
  reauth_required: number;
  last_refresh_attempt_at: number | null;
}

export function getAccounts(): AccountRow[] {
  return getDb().query("SELECT * FROM accounts ORDER BY priority DESC, created_at ASC").all() as AccountRow[];
}

export function getAccountById(id: string): AccountRow | null {
  return getDb().query("SELECT * FROM accounts WHERE id = ?").get(id) as AccountRow | null;
}

export function insertAccount(row: Omit<AccountRow, "created_at">): void {
  getDb().query(
    `INSERT INTO accounts (id, label, email, access_token, refresh_token, expires_at, status, cooldown_until, priority, total_requests, last_used_at, profile_json, granted_at, refresh_expires_at, reauth_required, last_refresh_attempt_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
  ).run(
    row.id, row.label, row.email, row.access_token, row.refresh_token,
    row.expires_at, row.status, row.cooldown_until, row.priority,
    row.total_requests, row.last_used_at, row.profile_json,
    row.granted_at, row.refresh_expires_at, row.reauth_required, row.last_refresh_attempt_at,
  );
}

export function updateAccount(id: string, updates: Partial<Omit<AccountRow, "id" | "created_at">>): void {
  const sets: string[] = [];
  const vals: unknown[] = [];
  if (updates.label !== undefined) { sets.push("label = ?"); vals.push(updates.label); }
  if (updates.email !== undefined) { sets.push("email = ?"); vals.push(updates.email); }
  if (updates.access_token !== undefined) { sets.push("access_token = ?"); vals.push(updates.access_token); }
  if (updates.refresh_token !== undefined) { sets.push("refresh_token = ?"); vals.push(updates.refresh_token); }
  if (updates.expires_at !== undefined) { sets.push("expires_at = ?"); vals.push(updates.expires_at); }
  if (updates.status !== undefined) { sets.push("status = ?"); vals.push(updates.status); }
  if (updates.cooldown_until !== undefined) { sets.push("cooldown_until = ?"); vals.push(updates.cooldown_until); }
  if (updates.priority !== undefined) { sets.push("priority = ?"); vals.push(updates.priority); }
  if (updates.total_requests !== undefined) { sets.push("total_requests = ?"); vals.push(updates.total_requests); }
  if (updates.last_used_at !== undefined) { sets.push("last_used_at = ?"); vals.push(updates.last_used_at); }
  if (updates.profile_json !== undefined) { sets.push("profile_json = ?"); vals.push(updates.profile_json); }
  if (updates.granted_at !== undefined) { sets.push("granted_at = ?"); vals.push(updates.granted_at); }
  if (updates.refresh_expires_at !== undefined) { sets.push("refresh_expires_at = ?"); vals.push(updates.refresh_expires_at); }
  if (updates.reauth_required !== undefined) { sets.push("reauth_required = ?"); vals.push(updates.reauth_required); }
  if (updates.last_refresh_attempt_at !== undefined) { sets.push("last_refresh_attempt_at = ?"); vals.push(updates.last_refresh_attempt_at); }
  if (sets.length === 0) return;
  vals.push(id);
  getDb().query(`UPDATE accounts SET ${sets.join(", ")} WHERE id = ?`).run(...(vals as SQLQueryBindings[]));
}

export function deleteAccount(id: string): void {
  getDb().query("DELETE FROM accounts WHERE id = ?").run(id);
}

export function incrementAccountRequests(id: string): void {
  getDb().query("UPDATE accounts SET total_requests = total_requests + 1 WHERE id = ?").run(id);
}

// ---------------------------------------------------------------------------
// Extension helpers
// ---------------------------------------------------------------------------

import type { ExtensionRow, ExtensionStorageRow } from "../types/extension.ts";

export function getExtensions(): ExtensionRow[] {
  return getDb().query("SELECT * FROM extensions ORDER BY display_name, id").all() as ExtensionRow[];
}

export function getExtensionById(id: string): ExtensionRow | null {
  return getDb().query("SELECT * FROM extensions WHERE id = ?").get(id) as ExtensionRow | null;
}

export function insertExtension(row: Omit<ExtensionRow, "installed_at" | "updated_at">): void {
  getDb().query(
    `INSERT INTO extensions (id, version, display_name, description, icon, enabled, manifest)
     VALUES (?, ?, ?, ?, ?, ?, ?)`,
  ).run(row.id, row.version, row.display_name, row.description, row.icon, row.enabled, row.manifest);
}

export function updateExtension(id: string, updates: Partial<Pick<ExtensionRow, "version" | "display_name" | "description" | "icon" | "enabled" | "manifest">>): void {
  const sets: string[] = [];
  const vals: unknown[] = [];
  if (updates.version !== undefined) { sets.push("version = ?"); vals.push(updates.version); }
  if (updates.display_name !== undefined) { sets.push("display_name = ?"); vals.push(updates.display_name); }
  if (updates.description !== undefined) { sets.push("description = ?"); vals.push(updates.description); }
  if (updates.icon !== undefined) { sets.push("icon = ?"); vals.push(updates.icon); }
  if (updates.enabled !== undefined) { sets.push("enabled = ?"); vals.push(updates.enabled); }
  if (updates.manifest !== undefined) { sets.push("manifest = ?"); vals.push(updates.manifest); }
  if (sets.length === 0) return;
  sets.push("updated_at = datetime('now')");
  vals.push(id);
  getDb().query(`UPDATE extensions SET ${sets.join(", ")} WHERE id = ?`).run(...(vals as SQLQueryBindings[]));
}

export function deleteExtension(id: string): void {
  const database = getDb();
  database.transaction(() => {
    database.query("DELETE FROM extensions WHERE id = ?").run(id);
    // Its toolsets go with it. Its bound chats stay bound and become closed: dropping the
    // binding would hand each of them every tool the next time someone typed into it.
    database.query(
      "UPDATE extension_session_bindings SET extension_removed_at = ? WHERE extension_id = ? AND extension_removed_at IS NULL",
    ).run(new Date().toISOString(), id);
    database.query("DELETE FROM extension_mcp_toolsets WHERE extension_id = ?").run(id);
  })();
}

/**
 * Drop the record of an extension the startup sweep did not find on disk, and nothing else. Unlike
 * {@link deleteExtension} (the user removing it), its bound chats stay bound and open, and its last
 * toolsets stay listed: a folder missing at boot — a dev-link to an unmounted drive — may be back
 * at the next start, and the chats it manages must still be its own then.
 */
export function forgetMissingExtension(id: string): void {
  getDb().query("DELETE FROM extensions WHERE id = ?").run(id);
}

export function getExtensionStorage(extId: string, scope: string): ExtensionStorageRow[] {
  return getDb().query("SELECT * FROM extension_storage WHERE ext_id = ? AND scope = ?").all(extId, scope) as ExtensionStorageRow[];
}

export function setExtensionStorageValue(extId: string, scope: string, key: string, value: string | null): void {
  getDb().query(
    `INSERT INTO extension_storage (ext_id, scope, key, value)
     VALUES (?, ?, ?, ?)
     ON CONFLICT(ext_id, scope, key) DO UPDATE SET value = excluded.value`,
  ).run(extId, scope, key, value);
}

export function deleteExtensionStorage(extId: string): void {
  getDb().query("DELETE FROM extension_storage WHERE ext_id = ?").run(extId);
}

/** What an extension attached to a chat session it created; JSON columns are parsed by the binding service. */
export interface ExtensionSessionBindingRow {
  session_id: string;
  extension_id: string;
  instructions: string | null;
  toolsets_json: string;
  tool_policy_json: string | null;
  updated_at: string;
  /** Set once the owning extension is removed: the chat is closed for good. */
  extension_removed_at: string | null;
}

export function getExtensionSessionBinding(sessionId: string): ExtensionSessionBindingRow | null {
  return getDb().query("SELECT * FROM extension_session_bindings WHERE session_id = ?").get(sessionId) as ExtensionSessionBindingRow | null;
}

/** The row an extension owns from the moment it creates a bindable session; nothing bound yet. */
export function insertExtensionSessionBinding(sessionId: string, extensionId: string): void {
  getDb().query(
    "INSERT INTO extension_session_bindings (session_id, extension_id, updated_at) VALUES (?, ?, ?)",
  ).run(sessionId, extensionId, new Date().toISOString());
}

export function updateExtensionSessionBinding(
  sessionId: string,
  fields: { instructions: string | null; toolsetsJson: string; toolPolicyJson: string | null },
): void {
  getDb().query(
    "UPDATE extension_session_bindings SET instructions = ?, toolsets_json = ?, tool_policy_json = ?, updated_at = ? WHERE session_id = ?",
  ).run(fields.instructions, fields.toolsetsJson, fields.toolPolicyJson, new Date().toISOString(), sessionId);
}

/**
 * Give a fork the binding of the chat it came from, owner and creator mark included, in one
 * transaction — closed if the source is closed.
 */
export function copyExtensionSessionBinding(sourceSessionId: string, targetSessionId: string): void {
  const database = getDb();
  database.transaction(() => {
    database.query(`
      INSERT OR REPLACE INTO extension_session_bindings
        (session_id, extension_id, instructions, toolsets_json, tool_policy_json, updated_at, extension_removed_at)
      SELECT ?, extension_id, instructions, toolsets_json, tool_policy_json, ?, extension_removed_at
      FROM extension_session_bindings WHERE session_id = ?
    `).run(targetSessionId, new Date().toISOString(), sourceSessionId);
    database.query(`
      INSERT INTO session_metadata (session_id, created_by_extension)
      SELECT ?, extension_id FROM extension_session_bindings WHERE session_id = ?
      ON CONFLICT(session_id) DO UPDATE SET created_by_extension = excluded.created_by_extension
    `).run(targetSessionId, sourceSessionId);
  })();
}

export function deleteExtensionSessionBinding(sessionId: string): void {
  getDb().query("DELETE FROM extension_session_bindings WHERE session_id = ?").run(sessionId);
}

/** Every session an extension bound or created as bindable, closed ones included. */
export function getExtensionBoundSessionIds(extensionId: string): string[] {
  return (getDb().query("SELECT session_id FROM extension_session_bindings WHERE extension_id = ?").all(extensionId) as Array<{ session_id: string }>)
    .map((row) => row.session_id);
}

/** The tool definitions a toolset last registered, as JSON; null when it never registered. */
export function getExtensionMcpToolsetJson(extensionId: string, toolsetId: string): string | null {
  const row = getDb().query("SELECT tools_json FROM extension_mcp_toolsets WHERE extension_id = ? AND toolset_id = ?")
    .get(extensionId, toolsetId) as { tools_json: string } | null;
  return row?.tools_json ?? null;
}

export function saveExtensionMcpToolsetJson(extensionId: string, toolsetId: string, toolsJson: string): void {
  getDb().query(
    `INSERT INTO extension_mcp_toolsets (extension_id, toolset_id, tools_json, updated_at) VALUES (?, ?, ?, ?)
     ON CONFLICT(extension_id, toolset_id) DO UPDATE SET tools_json = excluded.tools_json, updated_at = excluded.updated_at`,
  ).run(extensionId, toolsetId, toolsJson, new Date().toISOString());
}

// ---------------------------------------------------------------------------
// Telegram chats connected to PPM Assistant. The table keeps PPMBot's name
// (`clawbot_paired_chats`): the Assistant's bridge took PPMBot's chats over as they were.
// PPMBot's other tables (`clawbot_sessions`, `clawbot_memories`, `bot_tasks`) are left in
// old databases and never written; only `clawbot_memories` is still read, by the
// Assistant's legacy-memories route.
// ---------------------------------------------------------------------------

import type { PPMBotPairedChat } from "../types/ppmbot.ts";

/** Approve a chat in one step — for the one-time connect link, which is its own proof of ownership. */
export function upsertApprovedPairing(chatId: string, userId: string, displayName: string): void {
  getDb().query(
    `INSERT INTO clawbot_paired_chats (telegram_chat_id, telegram_user_id, display_name, pairing_code, status, approved_at)
     VALUES (?, ?, ?, NULL, 'approved', unixepoch())
     ON CONFLICT(telegram_chat_id) DO UPDATE SET
       telegram_user_id = excluded.telegram_user_id,
       display_name = excluded.display_name,
       pairing_code = NULL,
       status = 'approved',
       approved_at = unixepoch()`,
  ).run(chatId, userId, displayName);
}

export function revokePairing(chatId: string): void {
  getDb().query(
    "UPDATE clawbot_paired_chats SET status = 'revoked' WHERE telegram_chat_id = ?",
  ).run(chatId);
}

export function listPairedChats(): PPMBotPairedChat[] {
  return getDb().query(
    "SELECT * FROM clawbot_paired_chats WHERE status != 'revoked' ORDER BY created_at DESC",
  ).all() as PPMBotPairedChat[];
}

export function getApprovedPairedChats(): PPMBotPairedChat[] {
  return getDb().query(
    "SELECT * FROM clawbot_paired_chats WHERE status = 'approved' ORDER BY created_at DESC",
  ).all() as PPMBotPairedChat[];
}

export function isPairedChat(chatId: string): boolean {
  const row = getDb().query(
    "SELECT 1 FROM clawbot_paired_chats WHERE telegram_chat_id = ? AND status = 'approved'",
  ).get(chatId);
  return row != null;
}

// ---------------------------------------------------------------------------
// Slash recents helpers
// ---------------------------------------------------------------------------

/** Record usage of a slash item (upsert: increment count + update timestamp) */
export function upsertSlashRecent(projectPath: string, itemName: string, itemType: string): void {
  getDb().query(`
    INSERT INTO slash_recents (project_path, item_name, item_type, used_at, use_count)
    VALUES (?, ?, ?, ?, 1)
    ON CONFLICT (project_path, item_name, item_type)
    DO UPDATE SET used_at = excluded.used_at, use_count = use_count + 1
  `).run(projectPath, itemName, itemType, Date.now());
}

/** Get recently used slash item names for a project, ordered by most recent first */
export function getSlashRecents(projectPath: string, limit = 5): string[] {
  const rows = getDb().query(
    "SELECT item_name FROM slash_recents WHERE project_path = ? ORDER BY used_at DESC LIMIT ?",
  ).all(projectPath, limit) as Array<{ item_name: string }>;
  return rows.map((r) => r.item_name);
}

// Auto-close on process exit
process.on("beforeExit", closeDb);
