/**
 * Migration 89: `install_milestones` and the trigger that records `first_chat`, which deleting
 * chats never removes. A database with a chat today gets the milestone at once, and a database
 * that has no `session_metadata` table (a bare test database started at a later version) still
 * completes every migration.
 */
import { Database } from "bun:sqlite";
import { describe, expect, it } from "bun:test";
import { applyDbPragmas, CURRENT_SCHEMA_VERSION, runMigrations } from "../../../src/services/db.service.ts";
import { applyInstallMilestonesSchema, FIRST_CHAT_MILESTONE } from "../../../src/services/install-milestones-schema.ts";

const version = (db: Database) => (db.query("PRAGMA user_version").get() as { user_version: number }).user_version;
const milestone = (db: Database) => db.query("SELECT 1 FROM install_milestones WHERE name = ?").get(FIRST_CHAT_MILESTONE) !== null;

function fullDatabase(): Database {
  const db = new Database(":memory:");
  applyDbPragmas(db);
  runMigrations(db);
  return db;
}

describe("migration 89", () => {
  // Later migrations move the schema on, so the version is checked against the constant, never a
  // literal: a new migration must not fail this file.
  it("is part of the migration chain a full database ends at", () => {
    expect(CURRENT_SCHEMA_VERSION).toBeGreaterThanOrEqual(89);
    expect(version(fullDatabase())).toBe(CURRENT_SCHEMA_VERSION);
  });

  it("records the first chat when it is recorded, and keeps it after every chat is deleted", () => {
    const db = fullDatabase();
    expect(milestone(db)).toBe(false);
    db.query("INSERT INTO session_metadata (session_id) VALUES ('first')").run();
    expect(milestone(db)).toBe(true);
    db.exec("DELETE FROM session_metadata");
    expect(milestone(db)).toBe(true);
  });

  it("gives an install that already has a chat the milestone when it upgrades", () => {
    const db = fullDatabase();
    db.exec("DROP TRIGGER install_milestone_first_chat");
    db.exec("DROP TABLE install_milestones");
    db.query("INSERT INTO session_metadata (session_id) VALUES ('before-89')").run();
    db.exec("PRAGMA user_version = 88");
    runMigrations(db);
    expect(version(db)).toBe(CURRENT_SCHEMA_VERSION);
    expect(milestone(db)).toBe(true);
  });

  it("completes on a database with no chats table, creating the table alone", () => {
    const db = new Database(":memory:");
    applyInstallMilestonesSchema(db);
    expect(db.query("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'install_milestones'").get()).not.toBeNull();
    expect(db.query("SELECT name FROM sqlite_master WHERE type = 'trigger'").all()).toEqual([]);
    expect(milestone(db)).toBe(false);
  });
});
