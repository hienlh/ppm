/**
 * The `org` entry a chat is sent and the line count `/team` shows: both inert while the agent org
 * chart is off, built from the same merge, empty only for a chat no layer reaches (or says once
 * that the rules it was sent have all gone).
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { countMergedRuleLines, orgEntryCarriesRules, orgRulesEntryFor } from "../../../src/services/org-rules/org-rules-entry.ts";
import { ORG_RULES_EMPTY_ENTRY } from "../../../src/services/org-rules/org-rules-merge.ts";
import { managerRulesTemplate } from "../../../src/services/assistant-managers/manager-rules-default-template.ts";
import { countRuleLines } from "../../../src/shared/org-rules.ts";
import { orgRuleLineCount } from "../../../src/services/assistant-telegram/assistant-telegram-team-facts.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { createWorld } from "../../helpers/org-rules-world.ts";

const w = createWorld("entry");
beforeEach(() => w.reset());

describe("orgRulesEntryFor", () => {
  it("builds nothing while the chart is off, whatever is stored", () => {
    const manager = w.manager();
    w.rules({ kind: "global", id: "*" }, "- G");
    w.setEnabled(false);
    expect(orgRulesEntryFor(manager, false, w.env)).toBeUndefined();
    expect(orgRulesEntryFor(manager, true, w.env)).toBeUndefined();
  });

  it("is the merged text for an agent, a manager and a chat they started, and nothing for any other chat", () => {
    const manager = w.manager();
    const agent = w.agent(w.A, { superior: manager });
    w.rules({ kind: "global", id: "*" }, "- G");
    for (const id of [manager, agent, w.child(agent)]) expect(orgRulesEntryFor(id, false, w.env)).toContain("- G");
    expect(orgRulesEntryFor(w.chat(), false, w.env)).toBeUndefined();
  });

  it("changes when a layer changes, so the shared-context path sends it again", () => {
    const agent = w.agent(w.A);
    w.rules({ kind: "self", id: agent }, "- one");
    const first = orgRulesEntryFor(agent, false, w.env);
    w.rules({ kind: "self", id: agent }, "- one\n- two");
    expect(orgRulesEntryFor(agent, false, w.env)).not.toBe(first);
  });

  it("says once that the rules are gone when a chat that was sent some has none now, and nothing to a chat never sent any", () => {
    const agent = w.agent(w.B);
    expect(orgRulesEntryFor(agent, false, w.env)).toBeUndefined();
    expect(orgRulesEntryFor(agent, true, w.env)).toBe(ORG_RULES_EMPTY_ENTRY);
  });
});

describe("the line count /team shows", () => {
  it("is the number of lines the chat is sent (a project with a manager and no rules yet counts the manager template), and 0 for a chat no layer reaches", () => {
    const manager = w.manager();
    const agent = w.agent(w.A, { superior: manager });
    w.rules({ kind: "global", id: "*" }, "- G1\n- G2");
    w.rules({ kind: "self", id: agent }, "# heading\n- S1");
    expect(countMergedRuleLines(agent, w.env)).toBe(2 + 1 + countRuleLines(managerRulesTemplate()));
    expect(countMergedRuleLines(w.chat(), w.env)).toBe(0);
  });

  it("is 0 while the chart is off", () => {
    const agent = w.agent(w.A);
    w.rules({ kind: "self", id: agent }, "- S1");
    w.setEnabled(false);
    expect(countMergedRuleLines(agent, w.env)).toBe(0);
  });

  it("is what the /team deck reads", () => {
    const agent = w.agent(w.B);
    w.rules({ kind: "self", id: agent }, "- S1\n- S2\n- S3");
    // The deck reads PPM's own environment, where this project has no manager and nothing else applies.
    expect(orgRuleLineCount(agent)).toBe(3);
    expect(orgRuleLineCount("no-such-chat")).toBe(0);
  });
});

describe("orgEntryCarriesRules", () => {
  it("is true for a manager the entry can be built for, false while the chart is off", () => {
    const manager = w.manager();
    expect(orgEntryCarriesRules(manager, w.env)).toBe(true);
    w.setEnabled(false);
    expect(orgEntryCarriesRules(manager, w.env)).toBe(false);
  });

  it("is false when the entry cannot be built, so the manager's own entry keeps its rules", () => {
    const manager = w.manager();
    const broken = { ...w.env, projects: () => { throw new Error("projects unreadable"); } };
    expect(orgEntryCarriesRules(manager, broken)).toBe(false);
    // Said the other way round for the entry itself: no entry rather than a failed turn.
    expect(orgRulesEntryFor(manager, false, broken)).toBeUndefined();
  });

  it("is false for a chat no rules reach", () => {
    expect(orgEntryCarriesRules(w.chat(), w.env)).toBe(false);
  });
});

describe("a chat that leaves the org", () => {
  it("is told once that its rules are gone when it was sent some, and nothing when it never was", () => {
    const agent = w.agent(w.A);
    w.rules({ kind: "self", id: agent }, "- S1");
    expect(orgRulesEntryFor(agent, false, w.env)).toContain("- S1");
    getDb().query("UPDATE org_members SET archived_at = 1 WHERE session_id = ?").run(agent);
    expect(orgRulesEntryFor(agent, true, w.env)).toBe(ORG_RULES_EMPTY_ENTRY);
    expect(orgRulesEntryFor(agent, false, w.env)).toBeUndefined();
  });

  it("is told nothing when the whole chart is off, even if it was sent rules", () => {
    const agent = w.agent(w.A);
    w.setEnabled(false);
    expect(orgRulesEntryFor(agent, true, w.env)).toBeUndefined();
  });

  it("uses the switch it is handed rather than reading it again", () => {
    const manager = w.manager();
    expect(orgEntryCarriesRules(manager, w.env, false)).toBe(false);
    expect(orgRulesEntryFor(manager, false, w.env, false)).toBeUndefined();
    expect(orgEntryCarriesRules(manager, w.env, true)).toBe(true);
  });
});
