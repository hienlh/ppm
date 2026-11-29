/**
 * The layered rules store: one write function changes a layer's row and its history together,
 * compare-and-sets on the held hash, keeps the global layer the user's alone, and mirrors the
 * project layer into the old manager columns in the same transaction.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { deleteManagerChatRow } from "../../../src/services/assistant-managers/manager-chats-db.ts";
import { readManagerColumns } from "../../../src/services/org-rules/org-rules-manager-columns.ts";
import { readOrgRulesHistory, readOrgRulesRow, readProjectRules, writeOrgRules } from "../../../src/services/org-rules/org-rules-store.ts";
import type { OrgRuleChange } from "../../../src/shared/org.ts";
import { createWorld } from "../../helpers/org-rules-world.ts";

const w = createWorld("store");
beforeEach(() => w.reset());

const SELF = { kind: "self" as const, id: "chat-1" };
const user = (scope = SELF) => (text: string, now = 10) => writeOrgRules({
  scope, change: "user_edit", actor: "user", now,
  next: () => ({ approved: text, accepted: text, proposed: null, pendingHash: null, approvedAt: now }),
});
const historyOf = (scope = SELF) => readOrgRulesHistory(scope).map((h) => [h.change, h.actor, h.text]);

describe("writeOrgRules", () => {
  it("stores the row and its history row together, and answers the stored values", () => {
    const stored = user()("- a");
    expect(stored).toEqual({ approved: "- a", accepted: "- a", proposed: null, pendingHash: null, approvedAt: 10 });
    expect(readOrgRulesRow(SELF)).toMatchObject({ approved: "- a", accepted: "- a", updatedAt: 10 });
    expect(historyOf()).toEqual([["user_edit", "user", "- a"]]);
  });

  it("records what each kind of change is about in its history row", () => {
    const base = { scope: SELF, actor: "manager" };
    user()("- a");
    writeOrgRules({ ...base, change: "ai_added", next: (c) => ({ ...c, accepted: "- a\n- b" }) });
    writeOrgRules({ ...base, change: "ai_proposed", next: (c) => ({ ...c, proposed: "- c", pendingHash: "h1" }) });
    writeOrgRules({ scope: SELF, actor: "user", change: "declined", next: (c) => c.pendingHash === "h1" ? { ...c, proposed: null, pendingHash: null } : null });
    expect(historyOf().reverse()).toEqual([
      ["user_edit", "user", "- a"], ["ai_added", "manager", "- a\n- b"], ["ai_proposed", "manager", "- c"], ["declined", "user", "- c"],
    ]);
  });

  it("changes nothing, and writes no history, when the caller declines", () => {
    user()("- a");
    const result = writeOrgRules({ scope: SELF, change: "approved", actor: "user", next: () => null });
    expect(result).toBeNull();
    expect(historyOf()).toHaveLength(1);
    expect(readOrgRulesRow(SELF)?.updatedAt).toBe(10);
  });

  it("is compare-and-set on the held hash: the first answer wins, the second finds nothing waiting", () => {
    user()("- a");
    writeOrgRules({ scope: SELF, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- b", pendingHash: "h" }) });
    const decide = (change: OrgRuleChange) => writeOrgRules({
      scope: SELF, change, actor: "user",
      next: (c) => c.pendingHash === "h" && c.proposed !== null
        ? change === "approved" ? { approved: c.proposed, accepted: c.proposed, proposed: null, pendingHash: null, approvedAt: 20 } : { ...c, proposed: null, pendingHash: null }
        : null,
    });
    expect(decide("approved")).toMatchObject({ approved: "- b", pendingHash: null });
    expect(decide("declined")).toBeNull();
    expect(readOrgRulesRow(SELF)).toMatchObject({ approved: "- b", proposed: null });
  });

  it("is atomic: when the history row cannot be written the layer row is not either", () => {
    user()("- before");
    expect(() => writeOrgRules({
      scope: SELF, change: "not-a-change" as never, actor: "user",
      next: () => ({ approved: "- after", accepted: "- after", proposed: null, pendingHash: null, approvedAt: 30 }),
    })).toThrow();
    expect(readOrgRulesRow(SELF)?.approved).toBe("- before");
    expect(historyOf()).toHaveLength(1);
  });

  it("is atomic for a project too: the old manager columns do not move when the write fails", () => {
    w.manager();
    w.rules({ kind: "project", id: w.keyA }, "- before");
    expect(() => writeOrgRules({
      scope: { kind: "project", id: w.keyA }, change: "not-a-change" as never, actor: "user",
      next: () => ({ approved: "- after", accepted: "- after", proposed: null, pendingHash: null, approvedAt: 30 }),
    })).toThrow();
    expect(readManagerColumns(w.keyA)?.approved).toBe("- before");
  });

  it("lets only the user write the global layer", () => {
    const global = { kind: "global" as const, id: "*" };
    const write = (actor: string) => writeOrgRules({
      scope: global, change: "ai_added", actor, next: () => ({ approved: "- x", accepted: "- x", proposed: null, pendingHash: null, approvedAt: 1 }),
    });
    expect(() => write("manager")).toThrow("user's alone");
    expect(() => write("session:abc")).toThrow("user's alone");
    expect(readOrgRulesRow(global)).toBeNull();
    expect(write("user")).not.toBeNull();
  });
});

describe("the project layer and the old manager columns", () => {
  const scope = () => ({ kind: "project" as const, id: w.keyA });

  it("every write reaches both in one step: the user's text, an AI's addition, a held change and its approval", () => {
    w.manager();
    w.rules(scope(), "- base");
    expect(readManagerColumns(w.keyA)).toMatchObject({ approved: "- base", accepted: "- base" });
    writeOrgRules({ scope: scope(), change: "ai_added", actor: "manager", next: (c) => ({ ...c, accepted: "- base\n- more" }) });
    writeOrgRules({ scope: scope(), change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- other", pendingHash: "hh" }) });
    const held = readOrgRulesRow(scope())!;
    expect(readManagerColumns(w.keyA)).toEqual({
      approved: "- base", accepted: "- base\n- more", proposed: "- other", pendingHash: "hh", approvedAt: held.approvedAt,
    });
    writeOrgRules({
      scope: scope(), change: "approved", actor: "user", now: 77,
      next: (c) => c.pendingHash === "hh" ? { approved: c.proposed, accepted: c.proposed, proposed: null, pendingHash: null, approvedAt: 77 } : null,
    });
    const row = readOrgRulesRow(scope())!;
    expect(readManagerColumns(w.keyA)).toEqual({ approved: row.approved, accepted: row.accepted, proposed: row.proposed, pendingHash: row.pendingHash, approvedAt: row.approvedAt });
    expect(row).toMatchObject({ approved: "- other", approvedAt: 77 });
  });

  it("goes to the settings kept for a project whose manager left, so the next manager finds it", () => {
    w.manager();
    w.rules(scope(), "- kept");
    deleteManagerChatRow(w.keyA);
    w.rules(scope(), "- edited while no manager");
    expect(getDb().query("SELECT rules_approved FROM manager_project_settings WHERE project_key = ?").get(w.keyA)).toEqual({ rules_approved: "- edited while no manager" });
  });

  it("is read from the org layer while the chart is on and from the old columns while it is off", () => {
    w.manager();
    w.rules(scope(), "- in step");
    // Make the two disagree on purpose to see which one a reader gets.
    getDb().query("UPDATE manager_chats SET rules_approved = '- old column' WHERE project_key = ?").run(w.keyA);
    w.setEnabled(true);
    expect(readProjectRules(w.keyA)?.approved).toBe("- in step");
    w.setEnabled(false);
    expect(readProjectRules(w.keyA)?.approved).toBe("- old column");
  });

  it("falls back to the old columns for a project the org layer has no row for yet", () => {
    w.manager();
    getDb().query("UPDATE manager_chats SET rules_approved = '- only here', rules_accepted = '- only here' WHERE project_key = ?").run(w.keyA);
    w.setEnabled(true);
    expect(readProjectRules(w.keyA)).toMatchObject({ approved: "- only here" });
  });
});

describe("rules written to a project that had no manager", () => {
  it("go to the manager it gets later, so turning the chart off cannot seed the template over them", () => {
    // The Rules screen can write the project layer before the project has any manager row.
    w.rules({ kind: "project", id: w.keyB }, "- Written before any manager.", "- Written before any manager.\n- And one line more.");
    expect(readManagerColumns(w.keyB)).toBeNull();
    w.manager(w.B);
    expect(readManagerColumns(w.keyB)).toMatchObject({ approved: "- Written before any manager.", accepted: "- Written before any manager.\n- And one line more." });
    w.setEnabled(false);
    expect(readProjectRules(w.keyB)).toMatchObject({ approved: "- Written before any manager." });
  });
});

describe("history", () => {
  it("keeps the latest 200 rows of a layer and drops older ones as new ones are written", () => {
    for (let i = 0; i < 205; i++) user()(`- version ${i}`, 100 + i);
    const rows = readOrgRulesHistory(SELF, 500);
    expect(rows).toHaveLength(200);
    expect(rows[0]!.text).toBe("- version 204");
    expect(rows.at(-1)!.text).toBe("- version 5");
    // Another layer's history is not touched.
    user({ kind: "self", id: "chat-2" })("- other");
    expect(readOrgRulesHistory(SELF, 500)).toHaveLength(200);
  });
});
