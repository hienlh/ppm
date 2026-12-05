/**
 * Facts about the install that must outlive the rows they were learned from. `first_chat` is
 * written the first time a chat is recorded (`session_metadata` gets a row) and is never removed:
 * deleting a chat deletes its `session_metadata` row, so "no rows there" cannot tell an install
 * nobody has used from one whose chats were all deleted. The "PPM has new features" settle for a
 * new install reads it (`feature-intros.service.ts`), and must never mistake the second for the
 * first: it would turn on features that install was already asked about.
 *
 * Kept out of the `config` table on purpose: `configService` loads every row there into the
 * config object.
 */
import type { Database } from "bun:sqlite";

export const FIRST_CHAT_MILESTONE = "first_chat";

/**
 * Creates the table and the trigger, and records `first_chat` for an install that already has a
 * chat. One statement per `exec`: bun:sqlite reports only the last statement's error, so a
 * multi-statement string can fail part-way without saying so.
 *
 * The trigger and the backfill need `session_metadata`, which an early migration creates. A
 * database that skipped that step (a test that starts a bare database at a later version) has no
 * such table, and creating a trigger on it would stop every migration after this one. There it
 * gets the table alone; with no chats table there is no chat to record, and the new-features
 * settle cannot read whether a chat was ever recorded, so it writes nothing.
 */
export function applyInstallMilestonesSchema(database: Database): void {
  database.exec(`CREATE TABLE IF NOT EXISTS install_milestones (
    name TEXT PRIMARY KEY,
    at TEXT NOT NULL
  )`);
  const hasChats = database.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_metadata'").get();
  if (!hasChats) return;
  database.exec(`CREATE TRIGGER IF NOT EXISTS install_milestone_first_chat
    AFTER INSERT ON session_metadata
    BEGIN
      INSERT OR IGNORE INTO install_milestones (name, at) VALUES ('${FIRST_CHAT_MILESTONE}', datetime('now'));
    END`);
  database.exec(`INSERT OR IGNORE INTO install_milestones (name, at)
    SELECT '${FIRST_CHAT_MILESTONE}', datetime('now') WHERE EXISTS (SELECT 1 FROM session_metadata)`);
}
