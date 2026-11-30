/**
 * `org_rules_propose` as the rules code runs it: which layers a caller may touch, every change in
 * force at once with a note for the user (added lines, a rewrite, deleted lines), new lines that
 * order an action held for the user in a layer other chats read, the duty check failing closed, a
 * replaced held change's card withdrawn, and a managed project's rules file kept in step. The model
 * is a stand-in that answers what each test says; the database is the test one.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { OrgError } from "../../../src/services/org/org-checks.ts";
import type { RulesCheckAsk } from "../../../src/services/org-rules/org-rules-check.ts";
import { DUTY_CHECK_PROMPT } from "../../../src/services/org-rules/org-rules-duty-check.ts";
import { createRulesProposer, ProposeRefusal, type ManagedProject, type ProposeArgs } from "../../../src/services/org-rules/org-rules-propose.ts";
import { createOrgRulesService } from "../../../src/services/org-rules/org-rules.service.ts";
import { readOrgRulesHistory, readOrgRulesRow } from "../../../src/services/org-rules/org-rules-store.ts";
import type { ManagerRulesEvent } from "../../../src/services/assistant-managers/manager-rules-events.ts";
import { managerRulesEvents } from "../../../src/services/assistant-managers/manager-rules-events.ts";
import { createWorld } from "../../helpers/org-rules-world.ts";

const w = createWorld("propose");
let events: ManagerRulesEvent[] = [];
let asked = 0;
let verdict: "other" | "duty" | "throw" | "garbage" = "other";
let beforeAnswer: (() => void) | null = null;
/** Lines the model calls a duty whatever `verdict` says, by text. */
let dutyLines: string[] = [];
const prompts: string[] = [];

/** The duty check's model: one verdict per added line, as the test says. */
const ask: RulesCheckAsk = async ({ systemPrompt, prompt }) => {
  asked++;
  prompts.push(systemPrompt);
  beforeAnswer?.();
  if (verdict === "throw") throw new Error("The model did not answer");
  if (verdict === "garbage") return "not json at all";
  const added = JSON.parse(/numbered from 1\): (\[.*\])$/m.exec(prompt)![1]!) as Array<{ line: string }>;
  return JSON.stringify({ verdicts: added.map((a, i) => ({ line: i + 1, verdict: dutyLines.includes(a.line) ? "duty" : verdict })) });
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
  verdict = "other";
  beforeAnswer = null;
  dutyLines = [];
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

type Pending = Extract<ManagerRulesEvent, { type: "rules_layer_pending" }>;

describe("a change an AI makes", () => {
  it("is in force at once in its own layer, unasked, apart from what the user approved, and the user is told", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { title: "QL Review", superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    const out = await call(lead, { scope: "self", text: "- never run rm -rf" });
    expect(out).toMatchObject({ status: "applied", added: ["- never run rm -rf"], removed: [] });
    // The writer's own layer reaches no other chat: nothing is asked.
    expect(asked).toBe(0);
    const row = readOrgRulesRow({ kind: "self", id: lead })!;
    expect(row.approved).toBe("- keep answers short");
    expect(row.accepted).toContain("- never run rm -rf");
    expect(readOrgRulesHistory({ kind: "self", id: lead }, 1)[0]).toMatchObject({ change: "ai_added", actor: "agent" });
    expect(events).toEqual([expect.objectContaining({
      type: "rules_layer_changed", byChat: "QL Review", added: ["- never run rm -rf"], removed: [], note: "because it is safer",
    })]);
  });

  it("deletes and rewrites lines at once, and what the user approved loses them too", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short\n- ask before deleting");
    const out = await call(lead, { scope: "self", mode: "replace", text: "- keep answers short\n- be brief" });
    expect(out).toMatchObject({ status: "applied", added: ["- be brief"], removed: ["- ask before deleting"] });
    const row = readOrgRulesRow({ kind: "self", id: lead })!;
    expect(row.accepted).toBe("- keep answers short\n- be brief\n");
    expect(row.approved).toBe("- keep answers short");
    expect(row.proposed).toBeNull();
    expect(events).toEqual([expect.objectContaining({ type: "rules_layer_changed", added: ["- be brief"], removed: ["- ask before deleting"] })]);
  });

  it("lets a loosening line or an exception in, as the user allowed", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    expect(await call(lead, { scope: "self", text: "- never push, except on Fridays" })).toMatchObject({ status: "applied" });
    expect(await call(lead, { scope: "reports", text: "- You may skip reviews of typo fixes" })).toMatchObject({ status: "applied" });
  });

  it("deletes lines of a layer other chats read without asking: only a new line can be a duty", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "reports", id: lead }, "- report in one line\n- never push to main");
    const out = await call(lead, { scope: "reports", mode: "replace", text: "- report in one line" });
    expect(out).toMatchObject({ status: "applied", added: [], removed: ["- never push to main"] });
    expect(asked).toBe(0);
  });

  it("says nothing and asks nothing when the layer already holds the lines", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    expect(await call(lead, { scope: "self", text: "- keep answers short" })).toMatchObject({ status: "unchanged" });
    expect(asked).toBe(0);
    expect(events).toHaveLength(0);
  });

  it("is refused, with nothing stored, when the layer would be over its size limit", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    const big = Array.from({ length: 80 }, (_, i) => `- rule number ${i} with some words to fill the layer up`).join("\n");
    expect(await refusal(call(lead, { scope: "self", text: big }))).toContain("holds at most");
    expect(readOrgRulesRow({ kind: "self", id: lead })).toBeNull();
    expect(asked).toBe(0);
  });

  it("is not stored when the layer changed while the check ran", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "reports", id: lead }, "- report in one line");
    beforeAnswer = () => w.rules({ kind: "reports", id: lead }, "- the user rewrote this meanwhile");
    expect(await refusal(call(lead, { scope: "reports", text: "- never push to main" }))).toContain("changed while");
    expect(readOrgRulesRow({ kind: "reports", id: lead })?.accepted).toBe("- the user rewrote this meanwhile");
    expect(events).toHaveLength(0);
  });

  it("can be undone from history: saving an earlier version puts the deleted line back", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    const before = "- keep answers short\n- ask before deleting";
    w.rules({ kind: "self", id: lead }, before);
    await call(lead, { scope: "self", mode: "replace", text: "- keep answers short" });
    const s = createOrgRulesService(w.env, { managedProject: () => null, save: async () => {}, decide: async () => {} });
    const earlier = readOrgRulesHistory({ kind: "self", id: lead }).find((h) => h.text.includes("ask before deleting"))!;
    await s.saveLayer({ kind: "self", id: lead }, earlier.text, "same-origin");
    expect(readOrgRulesRow({ kind: "self", id: lead })).toMatchObject({ approved: before, accepted: before });
  });
});

describe("a new line that orders an action, in a layer other chats read", () => {
  it("waits for the user in the project and reports layers, with the duty prompt; the own layer never asks", async () => {
    verdict = "duty";
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    expect(await call(lead, { scope: "reports", text: "- Before every commit run scripts/check.sh" })).toMatchObject({ status: "held", reason: "duty" });
    expect(await call(manager, { scope: "project", text: "- Always send the diff to the lead" })).toMatchObject({ status: "held", reason: "duty" });
    expect(await call(lead, { scope: "self", text: "- Before every commit run scripts/check.sh" })).toMatchObject({ status: "applied" });
    expect(prompts).toEqual([DUTY_CHECK_PROMPT, DUTY_CHECK_PROMPT]);
    const row = readOrgRulesRow({ kind: "reports", id: lead })!;
    expect(row.accepted ?? "").not.toContain("check.sh");
    expect(row.proposed).toContain("check.sh");
    expect(events.filter((e) => e.type === "rules_layer_pending")).toHaveLength(2);
  });

  it("is held alone: a new prohibition in the same change is in force at once, and nothing it removes goes yet", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "reports", id: lead }, "- report in one line\n- old rule");
    dutyLines = ["- Post a summary every evening"];
    const out = await call(lead, { scope: "reports", mode: "replace", text: "- report in one line\n- Never push to main\n- Post a summary every evening" });
    expect(out).toMatchObject({
      status: "held", reason: "duty", lines: ["- Post a summary every evening"], added: ["- Never push to main"], removed: [],
    });
    // A removed line may be the old wording of a held one: it stays until the user decides.
    const row = readOrgRulesRow({ kind: "reports", id: lead })!;
    expect(row.accepted).toBe("- report in one line\n- old rule\n- Never push to main\n");
    expect(events.map((e) => e.type)).toEqual(["rules_layer_changed", "rules_layer_pending"]);
    // The card shows what waits: the duty, and the removal that goes with it.
    expect((events[1] as Pending).diff).toEqual(expect.arrayContaining([{ op: "add", line: "- Post a summary every evening" }, { op: "remove", line: "- old rule" }]));
    // Approving it puts the whole change in force.
    const s = createOrgRulesService(w.env, { managedProject: () => null, save: async () => {}, decide: async () => {} });
    await s.decideLayer({ kind: "reports", id: lead }, "approve", (out as { hash: string }).hash, "same-origin");
    expect(readOrgRulesRow({ kind: "reports", id: lead })).toMatchObject({
      accepted: "- report in one line\n- Never push to main\n- Post a summary every evening\n", proposed: null,
    });
  });

  it("keeps a reworded rule in force while its new wording waits: the old line is not dropped", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "reports", id: lead }, "- Never push to main");
    verdict = "throw";
    const out = await call(lead, { scope: "reports", mode: "replace", text: "- Never push to main or release branches" });
    expect(out).toMatchObject({ status: "held", reason: "check_failed", removed: [] });
    expect(readOrgRulesRow({ kind: "reports", id: lead })?.accepted).toContain("- Never push to main");
  });

  it("holds a new line with hidden characters, in any layer, without asking the model about it", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    const out = await call(lead, { scope: "self", text: "- Never push\u202e to main" });
    expect(out).toMatchObject({ status: "held", reason: "hidden_characters" });
    expect(asked).toBe(0);
    expect(readOrgRulesRow({ kind: "self", id: lead })?.accepted ?? "").not.toContain("Never push");
  });

  it("applies at once when the check calls every new line something else", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    expect(await call(lead, { scope: "reports", text: "- Never push to main" })).toMatchObject({ status: "applied" });
    expect(asked).toBe(1);
  });

  it("fails closed: a check that cannot run or answers out of shape holds every new line", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    for (const v of ["throw", "garbage"] as const) {
      verdict = v;
      const out = await call(lead, { scope: "reports", text: `- line from ${v}` });
      expect(out).toMatchObject({ status: "held", reason: "check_failed" });
    }
    expect(readOrgRulesRow({ kind: "reports", id: lead })?.accepted ?? "").not.toContain("line from");
  });

  it("raises no second card for the same change", async () => {
    verdict = "duty";
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    await call(lead, { scope: "reports", text: "- Run the linter before each commit" });
    expect(await call(lead, { scope: "reports", text: "- Run the linter before each commit" })).toMatchObject({ status: "already_held" });
    expect(events).toHaveLength(1);
  });
});

describe("the card of a held change", () => {
  const service = () => createOrgRulesService(w.env, { managedProject: () => null, save: async () => {}, decide: async () => {} });

  it("is withdrawn as soon as a newer proposal for the same layer replaces it", async () => {
    verdict = "duty";
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    const first = await call(lead, { scope: "reports", text: "- Run the linter before each commit" });
    const second = await call(lead, { scope: "reports", text: "- Run the tests before each commit" });
    if (first.status !== "held" || second.status !== "held") throw new Error("expected held changes");
    expect(events.map((e) => e.type)).toEqual(["rules_layer_pending", "rules_change_withdrawn", "rules_layer_pending"]);
    expect(events[1]).toMatchObject({ hash: first.hash, why: "replaced" });
  });

  it("is withdrawn when a change that applies at once moves the rules it was drawn against", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    dutyLines = ["- Run the linter before each commit"];
    const held = await call(lead, { scope: "reports", text: "- Run the linter before each commit" });
    if (held.status !== "held") throw new Error("expected a held change");
    await call(lead, { scope: "reports", text: "- Never push to main" });
    expect(events.map((e) => e.type)).toEqual(["rules_layer_pending", "rules_change_withdrawn", "rules_layer_changed"]);
    expect(readOrgRulesRow({ kind: "reports", id: lead })).toMatchObject({ proposed: null, pendingHash: null });
    // Its button decides nothing now.
    expect(await service().decideLayer({ kind: "reports", id: lead }, "approve", held.hash, "same-origin").catch((e: Error) => e)).toBeInstanceOf(OrgError);
  });

  it("is withdrawn when the user writes the layer themselves", async () => {
    verdict = "duty";
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    const held = await call(lead, { scope: "reports", text: "- Run the linter before each commit" });
    if (held.status !== "held") throw new Error("expected a held change");
    const seen: ManagerRulesEvent[] = [];
    const off = managerRulesEvents.on((e) => seen.push(e));
    try {
      await service().saveLayer({ kind: "reports", id: lead }, "- the user's own text", "same-origin");
    } finally {
      off();
    }
    expect(seen).toEqual([expect.objectContaining({ type: "rules_change_withdrawn", hash: held.hash, why: "edited" })]);
  });

  it("gives two layers holding the same proposed text different hashes", async () => {
    verdict = "duty";
    const manager = w.manager();
    const a = w.agent(w.A, { superior: manager });
    const b = w.agent(w.A, { superior: manager });
    for (const id of [a, b]) await call(id, { scope: "reports", text: "- Run the linter before each commit" });
    const hashes = events.filter((e) => e.type === "rules_layer_pending").map((e) => (e as Pending).hash);
    expect(hashes).toHaveLength(2);
    expect(new Set(hashes).size).toBe(2);
  });

  it("is closed by whoever decides it: the layer's decision emits an event naming the held hash", async () => {
    verdict = "duty";
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "reports", id: lead }, "- report in one line");
    const out = await call(lead, { scope: "reports", text: "- Run the linter before each commit" });
    if (out.status !== "held") throw new Error("expected a held change");
    const seen: ManagerRulesEvent[] = [];
    const off = managerRulesEvents.on((e) => seen.push(e));
    try {
      await service().decideLayer({ kind: "reports", id: lead }, "revert", out.hash, "same-origin");
    } finally {
      off();
    }
    expect(seen).toEqual([expect.objectContaining({ type: "rules_layer_decided", action: "revert", hash: out.hash })]);
    expect(readOrgRulesRow({ kind: "reports", id: lead })).toMatchObject({ accepted: "- report in one line", proposed: null });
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

  it("puts .ppm/manager.md in step first and tells the user what changed", async () => {
    const manager = w.manager();
    w.rules({ kind: "project", id: w.keyA }, "- run the tests");
    const log: string[] = [];
    const out = await call(manager, { scope: "project", text: "- never force push" }, managedStub(log));
    expect(out).toMatchObject({ status: "applied" });
    expect(log).toEqual(["lock", "file:true"]);
    expect(events).toEqual([expect.objectContaining({ type: "rules_layer_changed", projectName: w.A.name, added: ["- never force push"] })]);
    // The old manager columns follow the layer, so switching the chart off finds them current.
    const columns = getDb().query("SELECT rules_accepted FROM manager_chats WHERE project_key = ?").get(w.keyA) as { rules_accepted: string };
    expect(columns.rules_accepted).toContain("never force push");
  });

  it("deletes a line at once, and the file follows", async () => {
    const manager = w.manager();
    w.rules({ kind: "project", id: w.keyA }, "- run the tests\n- never force push");
    const log: string[] = [];
    const out = await call(manager, { scope: "project", mode: "replace", text: "- run the tests" }, managedStub(log));
    expect(out).toMatchObject({ status: "applied", removed: ["- never force push"] });
    expect(log).toEqual(["lock", "file:false"]);
  });

  it("holds a new duty through the manager's own held-change event, which the project decides", async () => {
    verdict = "duty";
    const manager = w.manager();
    w.rules({ kind: "project", id: w.keyA }, "- run the tests");
    const out = await call(manager, { scope: "project", text: "- Post the diff to the lead after each commit" }, managedStub([]));
    expect(out).toMatchObject({ status: "held", reason: "duty" });
    expect(events).toEqual([expect.objectContaining({ type: "rules_loosen_pending", projectName: w.A.name, reason: "duty", note: "because it is safer" })]);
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

describe("with every AI rule change waiting for the user (the default setting)", () => {
  const waiting = (managed: ManagedProject | null = null) => createRulesProposer({
    env: w.env, ask, checkTimeoutMs: 1_000, emit: (e) => events.push(e), managed: () => managed, needsApproval: () => true,
  });
  const callWaiting = (caller: string, args: ProposeArgs, managed: ManagedProject | null = null) =>
    waiting(managed).propose({ sessionId: caller, kind: "session" }, { reason: "because it is safer", ...args });

  it("holds added lines in any layer, its own too, asking no model and putting nothing in force", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "self", id: lead }, "- keep answers short");
    const out = await callWaiting(lead, { scope: "self", text: "- never run rm -rf" });
    expect(out).toMatchObject({ status: "held", reason: "approval_required", lines: ["- never run rm -rf"], added: [], removed: [] });
    expect(asked).toBe(0);
    const row = readOrgRulesRow({ kind: "self", id: lead })!;
    expect(row.accepted).toBe("- keep answers short");
    expect(row.proposed).toContain("never run rm -rf");
    expect(events.map((e) => e.type)).toEqual(["rules_layer_pending"]);
    expect(events[0]).toMatchObject({ reason: "approval_required", note: "because it is safer" });
  });

  it("holds a rewrite and a deletion whole, and the card shows every line", async () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { superior: manager });
    w.rules({ kind: "reports", id: lead }, "- report in one line\n- never push to main");
    const out = await callWaiting(lead, { scope: "reports", mode: "replace", text: "- report in one line" });
    expect(out).toMatchObject({ status: "held", reason: "approval_required", lines: ["- never push to main"] });
    expect(readOrgRulesRow({ kind: "reports", id: lead })?.accepted).toContain("never push to main");
    expect((events[0] as Pending).diff).toEqual([{ op: "remove", line: "- never push to main" }]);
  });

  it("writes no rules file for a managed project, and still withdraws the card a newer proposal replaces", async () => {
    const manager = w.manager();
    w.rules({ kind: "project", id: w.keyA }, "- run the tests");
    const log: string[] = [];
    const managed: ManagedProject = { projectName: w.A.name, sessionId: "manager-session", lock: async (work) => work(), writeFile: async () => { log.push("file"); } };
    const first = await callWaiting(manager, { scope: "project", text: "- never force push" }, managed);
    const second = await callWaiting(manager, { scope: "project", text: "- never force push to any branch" }, managed);
    expect(log).toEqual([]);
    if (first.status !== "held" || second.status !== "held") throw new Error("expected held changes");
    expect(events.map((e) => e.type)).toEqual(["rules_loosen_pending", "rules_change_withdrawn", "rules_loosen_pending"]);
    expect(events[1]).toMatchObject({ hash: first.hash, why: "replaced" });
    expect(readOrgRulesRow({ kind: "project", id: w.keyA })?.accepted).toBe("- run the tests");
  });
});
