/**
 * `org_rules_propose` as the rules code runs it: which layers a caller may touch, cautious lines in
 * force at once, everything else held for the user with an event for the card, the check failing
 * closed, and a managed project's rules file kept in step. The model is a stand-in that answers
 * what each test says; the database is the test one.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { OrgError } from "../../../src/services/org/org-checks.ts";
import type { RulesCheckAsk } from "../../../src/services/org-rules/org-rules-check.ts";
import { createRulesProposer, ProposeRefusal, type ManagedProject, type ProposeArgs } from "../../../src/services/org-rules/org-rules-propose.ts";
import { createOrgRulesService } from "../../../src/services/org-rules/org-rules.service.ts";
import { readOrgRulesHistory, readOrgRulesRow } from "../../../src/services/org-rules/org-rules-store.ts";
import type { ManagerRulesEvent } from "../../../src/services/assistant-managers/manager-rules-events.ts";
import { managerRulesEvents } from "../../../src/services/assistant-managers/manager-rules-events.ts";
import { createWorld } from "../../helpers/org-rules-world.ts";

const w = createWorld("propose");
let events: ManagerRulesEvent[] = [];
let asked = 0;
let verdict: "restriction" | "relaxes_or_unclear" | "throw" | "garbage" = "restriction";
let beforeAnswer: (() => void) | null = null;
/** The model calls every line a duty when it is told the lines reach other chats, and a restriction otherwise. */
let dutyForOthers = false;
const prompts: string[] = [];

/** The check's model: one verdict per added line, as the test says. */
const ask: RulesCheckAsk = async ({ systemPrompt }) => {
  asked++;
  prompts.push(systemPrompt);
  beforeAnswer?.();
  if (verdict === "throw") throw new Error("The model did not answer");
  if (verdict === "garbage") return "not json at all";
  const said = dutyForOthers && systemPrompt.includes("OTHER agents") ? "duty" : verdict;
  return JSON.stringify({ verdicts: Array.from({ length: 10 }, (_, i) => ({ line: i + 1, verdict: said })) });
};

const proposer = (managed: ManagedProject | null = null) => createRulesProposer({
  env: w.env, ask, checkTimeoutMs: 1_000, emit: (e) => events.push(e), managed: () => managed,
});
const call = (caller: string, args: ProposeArgs, managed: ManagedProject | null = null) =>
  proposer(managed).propose({ sessionId: caller, kind: "session" }, { reason: "because it is safer", ...args });

async function refusal(promise: Promise<unknown>): Promise<string | null> {
  try {
    await promise;
    return null;
  } catch (e) {
    if (e instanceof ProposeRefusal || e instanceof OrgError) return e.message;
    throw e;
  }
}

beforeEach(() => {
  w.reset();
  events = [];
  asked = 0;
  verdict = "restriction";
  beforeAnswer = null;
  dutyForOthers = false;
  prompts.length = 0;
});

describe("which layers a caller may propose for", () => {
  it("refuses the global layer by name and stores nothing, whoever asks", async () => {
    const manager = w.manager();
    expect(await refusal(call(manager, { scope: "global", text: "- be careful" }))).toContain("user's alone");
    expect(readOrgRulesRow({ kind: "global", id: "*" })).toBeNull();
    expect(asked).toBe(0);
  });

  it("refuses an unknown layer, the Assistant, and a missing text or reason", async () => {
    const manager = w.manager();
    expect(await refusal(call(manager, { scope: "everyone", text: "- x" }))).toContain("`scope` must be");
    expect(await refusal(proposer().propose({ sessionId: manager, kind: "assistant" }, { scope: "self", text: "- x", reason: "r" }))).toContain("Assistant");
    expect(await refusal(call(manager, { scope: "self", text: "  " }))).toContain("`text` is required");
    expect(await refusal(proposer().propose({ sessionId: manager, kind: "session" }, { scope: "self", text: "- x" }))).toContain("`reason` is required");
  });

  it("lets only a project's manager touch the project layer", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    expect(await refusal(call(lead, { scope: "project", text: "- never force push" }))).toContain("manager chat");
    expect(await refusal(call(manager, { scope: "project", text: "- never force push" }))).toBeNull();
    expect(readOrgRulesRow({ kind: "project", id: w.keyA })?.accepted).toContain("never force push");
  });

  it("lets only a department's head touch the department layer", async () => {
    const manager = w.manager();
    const head = w.agent(w.A, { superior: manager });
    const other = w.agent(w.A, { superior: manager });
    const dept = w.department(w.A, "Review");
    getDb().query("UPDATE org_departments SET head_session_id = ? WHERE id = ?").run(head, dept);
    getDb().query("UPDATE org_members SET department_id = ? WHERE session_id IN (?, ?)").run(dept, head, other);
    expect(await refusal(call(other, { scope: "dept", department: "Review", text: "- review twice" }))).toContain("Only the head of Review");
    expect(await refusal(call(head, { scope: "dept", text: "- review twice" }))).toContain("`department` is required");
    expect(await refusal(call(head, { scope: "dept", department: "Nope", text: "- review twice" }))).toContain("No department");
    expect(await refusal(call(head, { scope: "dept", department: "Review", text: "- review twice" }))).toBeNull();
    expect(readOrgRulesRow({ kind: "dept", id: dept })?.accepted).toContain("review twice");
  });

  it("lets an agent write its own reports and self layers, and no one else's", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    expect(await refusal(call(lead, { scope: "reports", text: "- report back in one line" }))).toBeNull();
    expect(await refusal(call(lead, { scope: "self", text: "- ask before deleting" }))).toBeNull();
    expect(readOrgRulesRow({ kind: "reports", id: lead })?.accepted).toContain("report back");
    expect(readOrgRulesRow({ kind: "self", id: lead })?.accepted).toContain("ask before deleting");
    // An ordinary chat and a child chat hold no layer of their own.
    expect(await refusal(call(w.chat(), { scope: "self", text: "- x" }))).toContain("Only an agent or a manager");
    expect(await refusal(call(w.child(lead), { scope: "self", text: "- x" }))).toContain("Only an agent or a manager");
  });

  it("does nothing while the chart is off", async () => {
    const manager = w.manager();
    w.setEnabled(false);
    expect(await refusal(call(manager, { scope: "self", text: "- x" }))).toContain("turned off");
  });
});

describe("cautious lines", () => {
  it("are in force at once after one check, apart from what the user approved, and are recorded", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    const out = await call(lead, { scope: "self", text: "- never run rm -rf" });
    expect(out).toMatchObject({ status: "applied", lines: ["- never run rm -rf"] });
    expect(asked).toBe(1);
    const row = readOrgRulesRow({ kind: "self", id: lead })!;
    expect(row.approved).toBe("- keep answers short");
    expect(row.accepted).toContain("- never run rm -rf");
    expect(readOrgRulesHistory({ kind: "self", id: lead }, 1)[0]).toMatchObject({ change: "ai_added", actor: "agent" });
    expect(events).toEqual([expect.objectContaining({ type: "rules_layer_tightened", lines: ["- never run rm -rf"] })]);
  });

  it("with the Haiku check saying they relax, are held for the user", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    verdict = "relaxes_or_unclear";
    const out = await call(lead, { scope: "self", text: "- you may skip reviews" });
    expect(out).toMatchObject({ status: "held", reason: "relaxes_or_unclear" });
    const row = readOrgRulesRow({ kind: "self", id: lead })!;
    expect(row.accepted).toBe("- keep answers short");
    expect(row.proposed).toContain("you may skip reviews");
    expect(row.pendingHash).toBeTruthy();
    expect(events).toHaveLength(1);
    expect(events[0]).toMatchObject({
      type: "rules_layer_pending", hash: row.pendingHash, reason: "relaxes_or_unclear", scope: { kind: "self", id: lead }, note: "because it is safer",
    });
  });

  it("fail closed: a check that cannot run or does not answer in shape holds the change", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    for (const v of ["throw", "garbage"] as const) {
      verdict = v;
      const out = await call(lead, { scope: "self", text: `- line from ${v}` });
      expect(out).toMatchObject({ status: "held", reason: "check_failed" });
    }
    expect(readOrgRulesRow({ kind: "self", id: lead })?.accepted ?? "").not.toContain("line from");
    expect(events.map((e) => e.type)).toEqual(["rules_layer_pending", "rules_change_withdrawn", "rules_layer_pending"]);
  });

  it("that carry an exception word are held without asking the model", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    const out = await call(lead, { scope: "self", text: "- never push, except on Fridays" });
    expect(out).toMatchObject({ status: "held", reason: "keyword" });
    expect(asked).toBe(0);
  });

  it("with the same change already waiting raise no second card", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    verdict = "relaxes_or_unclear";
    await call(lead, { scope: "self", text: "- you may skip reviews" });
    const again = await call(lead, { scope: "self", text: "- you may skip reviews" });
    expect(again).toMatchObject({ status: "already_held" });
    expect(events).toHaveLength(1);
  });

  it("that the layer already holds are not said twice: nothing changes and nothing is asked", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    expect(await call(lead, { scope: "self", text: "- keep answers short" })).toMatchObject({ status: "unchanged" });
    expect(asked).toBe(0);
    expect(events).toHaveLength(0);
  });

  it("are refused, with nothing stored, when the layer is over its size limit", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    const big = Array.from({ length: 80 }, (_, i) => `- rule number ${i} with some words to fill the layer up`).join("\n");
    expect(await refusal(call(lead, { scope: "self", text: big }))).toContain("holds at most");
    expect(readOrgRulesRow({ kind: "self", id: lead })).toBeNull();
    expect(asked).toBe(0);
  });

  it("are not stored when the layer changed while the check ran", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    beforeAnswer = () => w.rules({ kind: "self", id: lead }, "- the user rewrote this meanwhile");
    expect(await refusal(call(lead, { scope: "self", text: "- never run rm -rf" }))).toContain("changed while");
    expect(readOrgRulesRow({ kind: "self", id: lead })?.accepted).toBe("- the user rewrote this meanwhile");
  });
});

describe("removals and rewrites", () => {
  it("replacing a layer so that a line goes is held for the user, never applied", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short\n- ask before deleting");
    const out = await call(lead, { scope: "self", mode: "replace", text: "- keep answers short\n- be brief" });
    expect(out).toMatchObject({ status: "held", reason: "removed" });
    expect(readOrgRulesRow({ kind: "self", id: lead })?.accepted).toBe("- keep answers short\n- ask before deleting");
    expect(events[0]).toMatchObject({ type: "rules_layer_pending" });
    const diff = (events[0] as Extract<ManagerRulesEvent, { type: "rules_layer_pending" }>).diff;
    expect(diff).toEqual(expect.arrayContaining([{ op: "remove", line: "- ask before deleting" }, { op: "add", line: "- be brief" }]));
    expect(diff).toHaveLength(2);
    expect(asked).toBe(0);
  });

  it("is closed by whoever decides it: the layer's decision emits an event naming the held hash", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short\n- ask before deleting");
    const out = await call(lead, { scope: "self", mode: "replace", text: "- keep answers short" });
    if (out.status !== "held") throw new Error("expected a held change");
    const seen: ManagerRulesEvent[] = [];
    const off = managerRulesEvents.on((e) => seen.push(e));
    try {
      const service = createOrgRulesService(w.env, { managedProject: () => null, save: async () => {}, decide: async () => {} });
      await service.decideLayer({ kind: "self", id: lead }, "revert", out.hash, "same-origin");
    } finally {
      off();
    }
    expect(seen).toEqual([expect.objectContaining({ type: "rules_layer_decided", action: "revert", hash: out.hash })]);
    expect(readOrgRulesRow({ kind: "self", id: lead })).toMatchObject({ accepted: "- keep answers short\n- ask before deleting", proposed: null });
  });
});

describe("a project with a manager", () => {
  function managedStub(log: string[], failWrite = false): ManagedProject {
    return {
      projectName: w.A.name, sessionId: "manager-session",
      lock: async (work) => { log.push("lock"); return work(); },
      writeFile: async (text) => {
        if (failWrite) throw new Error("the file is tracked by git");
        log.push(`file:${text.includes("never force push")}`);
      },
    };
  }

  it("puts .ppm/manager.md in step first and says what the manager added in the manager's own event", async () => {
    const manager = w.manager();
    w.rules({ kind: "project", id: w.keyA }, "- run the tests");
    const log: string[] = [];
    const out = await call(manager, { scope: "project", text: "- never force push" }, managedStub(log));
    expect(out).toMatchObject({ status: "applied" });
    expect(log).toEqual(["lock", "file:true"]);
    expect(events).toEqual([expect.objectContaining({ type: "rules_tightened", projectName: w.A.name, sessionId: "manager-session" })]);
    // The old manager columns follow the layer, so switching the chart off finds them current.
    const columns = getDb().query("SELECT rules_accepted FROM manager_chats WHERE project_key = ?").get(w.keyA) as { rules_accepted: string };
    expect(columns.rules_accepted).toContain("never force push");
  });

  it("holds a loosening change through the manager's own held-change event, which the project decides", async () => {
    const manager = w.manager();
    w.rules({ kind: "project", id: w.keyA }, "- run the tests\n- never force push");
    const out = await call(manager, { scope: "project", mode: "replace", text: "- run the tests" }, managedStub([]));
    expect(out).toMatchObject({ status: "held", reason: "removed" });
    expect(events).toEqual([expect.objectContaining({ type: "rules_loosen_pending", projectName: w.A.name, note: "because it is safer" })]);
  });

  it("stores nothing when the rules file cannot be written", async () => {
    const manager = w.manager();
    w.rules({ kind: "project", id: w.keyA }, "- run the tests");
    expect(await refusal(call(manager, { scope: "project", text: "- never force push" }, managedStub([], true)))).toContain("could not be saved");
    expect(readOrgRulesRow({ kind: "project", id: w.keyA })?.accepted).toBe("- run the tests");
    expect(events).toHaveLength(0);
  });
});

describe("a user's edit that lands while the proposer waits for the project's lock", () => {
  it("is not undone: the change is built on the rules as they are once the lock is held", async () => {
    const manager = w.manager();
    const layer = { kind: "project", id: w.keyA } as const;
    w.rules(layer, "- run the tests\n- You may deploy without asking");
    const log: string[] = [];
    const managed: ManagedProject = {
      projectName: w.A.name, sessionId: "manager-session",
      // The user removes the deploy permission while the proposer waits its turn for the lock.
      lock: async (work) => { w.rules(layer, "- run the tests"); log.push("lock"); return work(); },
      writeFile: async (text) => { log.push(`file:${text.includes("deploy")}`); },
    };
    const out = await call(manager, { scope: "project", text: "- never force push" }, managed);
    expect(out).toMatchObject({ status: "applied" });
    const row = readOrgRulesRow(layer)!;
    expect(row.accepted).toBe("- run the tests\n- never force push\n");
    expect(row.accepted).not.toContain("deploy");
    expect(log).toEqual(["lock", "file:false"]);
  });

  it("writes no file for rules that moved while the check ran, and says so", async () => {
    const manager = w.manager();
    const layer = { kind: "project", id: w.keyA } as const;
    w.rules(layer, "- run the tests");
    const log: string[] = [];
    const managed: ManagedProject = {
      projectName: w.A.name, sessionId: "manager-session", lock: async (work) => work(), writeFile: async () => { log.push("file"); },
    };
    beforeAnswer = () => w.rules(layer, "- the user rewrote this");
    expect(await refusal(call(manager, { scope: "project", text: "- never force push" }, managed))).toContain("changed while");
    expect(log).toEqual([]);
    expect(readOrgRulesRow(layer)?.accepted).toBe("- the user rewrote this");
  });
});

describe("a held proposal and the rules it was written against", () => {
  const service = () => createOrgRulesService(w.env, { managedProject: () => null, save: async () => {}, decide: async () => {} });

  it("is not stored over rules the user changed while the check ran, and no card is raised", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short\n- ask before deleting");
    beforeAnswer = () => w.rules({ kind: "self", id: lead }, "- keep answers short");
    // A removal is held without asking the model, so make it a line the model must judge.
    verdict = "relaxes_or_unclear";
    expect(await refusal(call(lead, { scope: "self", text: "- you may skip reviews" }))).toContain("changed while");
    expect(readOrgRulesRow({ kind: "self", id: lead })).toMatchObject({ proposed: null, pendingHash: null });
    expect(events).toHaveLength(0);
  });

  it("is refused at approval once the rules in force moved, with the reason; keeping the rules still works", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short\n- ask before deleting");
    const held = await call(lead, { scope: "self", mode: "replace", text: "- keep answers short" });
    if (held.status !== "held") throw new Error("expected a held change");
    // A cautious line the agent adds afterwards moves the rules the hold was written against.
    await call(lead, { scope: "self", text: "- never run rm -rf" });
    const s = service();
    const stale = await s.decideLayer({ kind: "self", id: lead }, "approve", held.hash, "same-origin").catch((e: Error) => e);
    expect(stale).toBeInstanceOf(OrgError);
    expect((stale as Error).message).toContain("changed after this was proposed");
    expect(readOrgRulesRow({ kind: "self", id: lead })?.accepted).toContain("ask before deleting");
    await s.decideLayer({ kind: "self", id: lead }, "revert", held.hash, "same-origin");
    expect(readOrgRulesRow({ kind: "self", id: lead })?.proposed).toBeNull();
  });

  it("is approved as shown while the rules are as it was written against", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short\n- ask before deleting");
    const held = await call(lead, { scope: "self", mode: "replace", text: "- keep answers short" });
    if (held.status !== "held") throw new Error("expected a held change");
    await service().decideLayer({ kind: "self", id: lead }, "approve", held.hash, "same-origin");
    expect(readOrgRulesRow({ kind: "self", id: lead })).toMatchObject({ approved: "- keep answers short\n", accepted: "- keep answers short\n", proposed: null });
  });
});

describe("the card of a held change is found by layer and text, and closed when it has nothing to decide", () => {
  it("gives two layers holding the same proposed text different hashes", async () => {
    const manager = w.manager();
    const a = w.agent(w.A, { superior: manager });
    const b = w.agent(w.A, { superior: manager });
    for (const id of [a, b]) {
      w.rules({ kind: "self", id }, "- keep answers short");
      await call(id, { scope: "self", mode: "replace", text: "- be brief" });
    }
    const hashes = events.filter((e) => e.type === "rules_layer_pending").map((e) => (e as { hash: string }).hash);
    expect(hashes).toHaveLength(2);
    expect(new Set(hashes).size).toBe(2);
  });

  it("withdraws the older card when a newer proposal replaces the held one", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    const first = await call(lead, { scope: "self", mode: "replace", text: "- be brief" });
    const second = await call(lead, { scope: "self", mode: "replace", text: "- be very brief" });
    if (first.status !== "held" || second.status !== "held") throw new Error("expected held changes");
    expect(events.map((e) => e.type)).toEqual(["rules_layer_pending", "rules_change_withdrawn", "rules_layer_pending"]);
    expect(events[1]).toMatchObject({ hash: first.hash, why: "replaced" });
  });

  it("withdraws the card when the user writes the layer themselves", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    const held = await call(lead, { scope: "self", mode: "replace", text: "- be brief" });
    if (held.status !== "held") throw new Error("expected a held change");
    const seen: ManagerRulesEvent[] = [];
    const off = managerRulesEvents.on((e) => seen.push(e));
    try {
      const s = createOrgRulesService(w.env, { managedProject: () => null, save: async () => {}, decide: async () => {} });
      await s.saveLayer({ kind: "self", id: lead }, "- the user's own text", "same-origin");
    } finally {
      off();
    }
    expect(seen).toEqual([expect.objectContaining({ type: "rules_change_withdrawn", hash: held.hash, why: "edited" })]);
  });
});

describe("lines that reach other chats", () => {
  it("are held when they order an action, in the project and reports layers, and apply in the self layer", async () => {
    dutyForOthers = true;
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    const reports = await call(lead, { scope: "reports", text: "- Before every commit run scripts/check.sh" });
    expect(reports).toMatchObject({ status: "held", reason: "duty" });
    const project = await call(manager, { scope: "project", text: "- Always send the diff to the lead" });
    expect(project).toMatchObject({ status: "held", reason: "duty" });
    const own = await call(lead, { scope: "self", text: "- Before every commit run scripts/check.sh" });
    expect(own).toMatchObject({ status: "applied" });
    // The model is told where the lines go: the prompt for other chats no longer calls a duty a restriction.
    const [others, self] = [prompts[0]!, prompts[2]!];
    expect(others).toContain("OTHER agents");
    expect(others).not.toContain("a check or a duty;");
    expect(self).not.toContain("OTHER agents");
    expect(self).toContain("a check or a duty;");
  });

  it("apply at once when they are plain restrictions, wherever they go", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    expect(await call(lead, { scope: "reports", text: "- Never push to main" })).toMatchObject({ status: "applied" });
  });
});
