/**
 * Migration 88: every project's manager rules are copied into the `project/<projectKey>` layer of
 * the org rules and checked. Four cases are covered: a change still waiting on the user keeps its
 * hash, a project that changed manager keeps its rules from `manager_project_settings`, a project
 * with no rules is copied as empty, and Unicode survives byte for byte. A copy that does not match
 * stops the migration and leaves the database at 87 with nothing of the copy kept.
 */
import { Database } from "bun:sqlite";
import { describe, expect, it } from "bun:test";
import { applyDbPragmas, CURRENT_SCHEMA_VERSION, runMigrations } from "../../../src/services/db.service.ts";
import { copyManagerRulesToOrgRules } from "../../../src/services/org-rules/org-rules-manager-import.ts";

/** A database at schema 87: every table exists and no project's rules have been copied. */
function databaseAt87(): Database {
  const db = new Database(":memory:");
  applyDbPragmas(db);
  runMigrations(db);
  db.exec("DELETE FROM org_rules");
  db.exec("DELETE FROM org_rules_history");
  db.exec("PRAGMA user_version = 87");
  return db;
}

interface Rules { approved: string | null; accepted: string | null; proposed: string | null; hash: string | null; at: number | null }
const NONE: Rules = { approved: null, accepted: null, proposed: null, hash: null, at: null };

function manager(db: Database, key: string, r: Rules = NONE): void {
  db.query(
    `INSERT INTO manager_chats (project_key, project_path, session_id, provider_id, assigned_by, assigned_at,
       rules_approved, rules_accepted, rules_proposed, rules_pending_hash, rules_approved_at)
     VALUES (?, ?, ?, 'claude', 'user', 1, ?, ?, ?, ?, ?)`,
  ).run(key, key, `session-${key}`, r.approved, r.accepted, r.proposed, r.hash, r.at);
}

function kept(db: Database, key: string, r: Rules): void {
  db.query(
    `INSERT INTO manager_project_settings (project_key, rules_approved, rules_accepted, rules_proposed, rules_pending_hash, rules_approved_at)
     VALUES (?, ?, ?, ?, ?, ?)`,
  ).run(key, r.approved, r.accepted, r.proposed, r.hash, r.at);
}

const orgRow = (db: Database, key: string) => db.query(
  "SELECT approved, accepted, proposed, pending_hash AS hash, approved_at AS at FROM org_rules WHERE scope_kind = 'project' AND scope_id = ?",
).get(key) as Rules | null;

const version = (db: Database) => (db.query("PRAGMA user_version").get() as { user_version: number }).user_version;

describe("migration 88", () => {
  // Later migrations run after 88, so a database that completes this one ends at the current
  // version; the step itself is what these tests are about.
  it("is a step the current schema includes", () => {
    expect(CURRENT_SCHEMA_VERSION).toBeGreaterThanOrEqual(88);
    expect(version(databaseAt87())).toBe(87);
  });

  it("copies a change still waiting on the user with its hash, and leaves the old columns as they were", () => {
    const db = databaseAt87();
    const held: Rules = { approved: "- a", accepted: "- a\n- b", proposed: "- a\n- c", hash: "f".repeat(64), at: 1234 };
    manager(db, "/work/ppm", held);
    runMigrations(db);
    expect(version(db)).toBe(CURRENT_SCHEMA_VERSION);
    expect(orgRow(db, "/work/ppm")).toEqual(held);
    expect(db.query("SELECT rules_approved, rules_accepted, rules_proposed, rules_pending_hash FROM manager_chats").get())
      .toEqual({ rules_approved: "- a", rules_accepted: "- a\n- b", rules_proposed: "- a\n- c", rules_pending_hash: held.hash });
    // One history row says where the layer came from.
    expect(db.query("SELECT change, actor, text FROM org_rules_history WHERE scope_id = '/work/ppm'").all())
      .toEqual([{ change: "imported", actor: "ppm", text: "- a" }]);
  });

  it("copies the rules of a project that changed manager from manager_project_settings", () => {
    const db = databaseAt87();
    const settings: Rules = { approved: "- kept", accepted: "- kept\n- later", proposed: null, hash: null, at: 99 };
    kept(db, "/work/old", settings);
    manager(db, "/work/live", { approved: "- live", accepted: "- live", proposed: null, hash: null, at: 5 });
    runMigrations(db);
    expect(orgRow(db, "/work/old")).toEqual(settings);
    expect(orgRow(db, "/work/live")?.approved).toBe("- live");
  });

  it("copies a project that never had rules as five empty values and writes no history for it", () => {
    const db = databaseAt87();
    manager(db, "/work/fresh");
    runMigrations(db);
    expect(orgRow(db, "/work/fresh")).toEqual(NONE);
    expect(db.query("SELECT COUNT(*) AS n FROM org_rules_history").get()).toEqual({ n: 0 });
  });

  it("keeps an empty text apart from no text at all", () => {
    const db = databaseAt87();
    manager(db, "/work/cleared", { approved: "", accepted: "", proposed: null, hash: null, at: 7 });
    runMigrations(db);
    expect(orgRow(db, "/work/cleared")).toMatchObject({ approved: "", accepted: "", proposed: null });
  });

  it("keeps Unicode byte for byte: accents, other scripts, emoji, combining marks, CRLF", () => {
    const db = databaseAt87();
    const text = "- Viết bằng tiếng Việt cho Thăng\r\n- 日本語のルール ✅ 👩‍💻\n- é (combining) vs é (precomposed)\n- zero​width and  nbsp";
    manager(db, "/work/ünï", { approved: text, accepted: text, proposed: `${text}\n- more`, hash: "a".repeat(64), at: 1 });
    runMigrations(db);
    const copy = orgRow(db, "/work/ünï")!;
    expect(copy.approved).toBe(text);
    expect(copy.proposed).toBe(`${text}\n- more`);
    expect(Buffer.from(copy.accepted!, "utf8").equals(Buffer.from(text, "utf8"))).toBe(true);
    // The combining and the precomposed forms stay different texts.
    expect(copy.approved!.includes("é")).toBe(true);
  });

  it("keeps a project's existing, different layer row as it is and goes on, with a warning, instead of failing startup", () => {
    const db = databaseAt87();
    manager(db, "/work/good", { approved: "- good", accepted: "- good", proposed: null, hash: null, at: 1 });
    manager(db, "/work/edited", { approved: "- column", accepted: "- column", proposed: null, hash: null, at: 2 });
    db.query("INSERT INTO org_rules (scope_kind, scope_id, approved, accepted, approved_at, updated_at) VALUES ('project', '/work/edited', '- layer', '- layer', 9, 1)").run();
    const warnings: string[] = [];
    copyManagerRulesToOrgRules(db, 5, (m) => warnings.push(m));
    expect(warnings).toEqual(["Migration 88 left the existing rules layer of project /work/edited as it is: it differs from the manager rules columns"]);
    expect(orgRow(db, "/work/edited")).toMatchObject({ approved: "- layer", at: 9 });
    expect(orgRow(db, "/work/good")?.approved).toBe("- good");
    // Through the migration itself: it completes, and the steps after it run too.
    runMigrations(db);
    expect(version(db)).toBe(CURRENT_SCHEMA_VERSION);
  });

  it("stops and keeps nothing when a project's copy does not match, naming the project", () => {
    const db = databaseAt87();
    manager(db, "/work/good", { approved: "- good", accepted: "- good", proposed: null, hash: null, at: 1 });
    manager(db, "/work/bad", { approved: "- bad", accepted: "- bad", proposed: null, hash: null, at: 2 });
    // Something rewrites a copy as it lands, so the check after the copy sees a difference.
    db.exec("CREATE TRIGGER mangle_copy AFTER INSERT ON org_rules WHEN NEW.scope_id = '/work/bad' BEGIN UPDATE org_rules SET approved = '- mangled' WHERE scope_id = NEW.scope_id; END");
    expect(() => runMigrations(db)).toThrow("Migration 88 stopped: the rules of project /work/bad differ after the copy (approved)");
    expect(version(db)).toBe(87);
    // The transaction took the good project's copy back too.
    expect(orgRow(db, "/work/good")).toBeNull();
    expect(db.query("SELECT COUNT(*) AS n FROM org_rules_history").get()).toEqual({ n: 0 });
    expect(db.query("SELECT rules_approved FROM manager_chats WHERE project_key = '/work/bad'").get()).toEqual({ rules_approved: "- bad" });
  });

  it("is safe to run again over rows that are already in step", () => {
    const db = databaseAt87();
    manager(db, "/work/ppm", { approved: "- a", accepted: "- a", proposed: null, hash: null, at: 3 });
    runMigrations(db);
    db.exec("PRAGMA user_version = 87");
    runMigrations(db);
    expect(version(db)).toBe(CURRENT_SCHEMA_VERSION);
    expect(db.query("SELECT COUNT(*) AS n FROM org_rules_history").get()).toEqual({ n: 1 });
  });
});
