/**
 * The Rules screen's service: a chat's merged view layer by layer, one layer with who receives it,
 * the user's own edit in force at once, approving or keeping the rules against a held change, and
 * every call refused while the agent org chart is off.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { OrgError } from "../../../src/services/org/org-checks.ts";
import { createOrgRulesService } from "../../../src/services/org-rules/org-rules.service.ts";
import { readOrgRulesHistory, readOrgRulesRow, writeOrgRules } from "../../../src/services/org-rules/org-rules-store.ts";
import { managerRulesEvents } from "../../../src/services/assistant-managers/manager-rules-events.ts";
import { createWorld } from "../../helpers/org-rules-world.ts";

const w = createWorld("service");
const service = () => createOrgRulesService(w.env, { managedProject: () => null, save: async () => {}, decide: async () => {} });
beforeEach(() => w.reset());

async function failure(promise: Promise<unknown> | (() => unknown)): Promise<{ status: number; message: string } | null> {
  try {
    await (typeof promise === "function" ? promise() : promise);
    return null;
  } catch (e) {
    return e instanceof OrgError ? { status: e.status, message: e.message } : { status: -1, message: String(e) };
  }
}

const GLOBAL = { kind: "global", id: "*" } as const;

describe("the merged view", () => {
  it("shows an agent's layers in merge order with the text the chat is sent", () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { title: "QL Review", superior: manager });
    w.rules(GLOBAL, "- G");
    w.rules({ kind: "project", id: w.keyA }, "- P", "- P\n- P-added");
    w.rules({ kind: "self", id: lead }, "- S");
    const view = service().mergedView({ session: lead });
    expect(view.subject).toMatchObject({ kind: "agent", sessionId: lead, name: "QL Review" });
    expect(view.layers.map((l) => l.scope.kind)).toEqual(["global", "project", "reports", "self"]);
    expect(view.layers[1]).toMatchObject({ approved: "- P", added: ["- P-added"], lines: 2 });
    expect(view.lines).toBe(4);
    expect(view.text.indexOf("- G")).toBeLessThan(view.text.indexOf("- S"));
    expect(view.bytes).toBe(Buffer.byteLength(view.text));
  });

  it("shows a child chat only the layers it receives", () => {
    const manager = w.manager();
    const view = service().mergedView({ session: w.child(manager) });
    expect(view.subject.kind).toBe("child");
    expect(view.layers.map((l) => l.scope.kind)).toEqual(["global", "project", "reports"]);
  });

  it("answers for a project with a manager through its manager, and for one without as global and project only", () => {
    const manager = w.manager(w.A);
    expect(service().mergedView({ project: w.A.name }).subject).toMatchObject({ kind: "manager", sessionId: manager });
    const bare = service().mergedView({ project: w.B.name });
    expect(bare.subject).toMatchObject({ kind: "project", sessionId: null, name: w.B.name });
    expect(bare.layers.map((l) => l.scope.kind)).toEqual(["global", "project"]);
  });

  it("says why when no rules reach a chat or the project is unknown", async () => {
    expect(await failure(() => service().mergedView({ session: w.chat() }))).toMatchObject({ status: 404 });
    expect(await failure(() => service().mergedView({ project: "nope" }))).toMatchObject({ status: 404 });
    expect(await failure(() => service().mergedView({}))).toMatchObject({ status: 400 });
  });

  it("carries a held change as the lines it adds and removes against the rules in force", () => {
    const manager = w.manager();
    w.rules({ kind: "reports", id: manager }, "- keep\n- drop");
    writeOrgRules({ scope: { kind: "reports", id: manager }, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- keep\n- new", pendingHash: "h1" }) });
    const lead = w.agent(w.A, { superior: manager });
    const layer = service().mergedView({ session: lead }).layers.find((l) => l.scope.kind === "reports" && l.scope.id === manager)!;
    expect(layer.held).toEqual({ hash: "h1", proposed: "- keep\n- new", added: ["- new"], removed: ["- drop"] });
    expect(layer.lastChange).toMatchObject({ change: "ai_proposed", actor: "manager" });
  });
});

describe("one layer", () => {
  it("lists who receives it: agents and the child chats they started", () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { title: "QL Review", superior: manager });
    w.child(lead);
    w.child(lead);
    const project = service().layerDetail({ kind: "project", id: w.keyA });
    expect(project.receivers).toMatchObject({ agents: 2, childChats: 2 });
    expect(project.receivers.names.sort()).toEqual(["QL Review", expect.any(String)].sort());
    // Nobody but the chat itself gets its own layer.
    expect(service().layerDetail({ kind: "self", id: lead }).receivers).toMatchObject({ agents: 1, childChats: 0 });
  });

  it("gives its history newest first", async () => {
    const s = service();
    w.manager();
    await s.saveLayer(GLOBAL, "- one");
    await s.saveLayer(GLOBAL, "- two");
    expect(s.layerDetail(GLOBAL).history.map((h) => [h.change, h.text])).toEqual([["user_edit", "- two"], ["user_edit", "- one"]]);
  });

  it("refuses a layer that does not exist", async () => {
    const s = service();
    expect(await failure(() => s.layerDetail({ kind: "project", id: "/nowhere" }))).toMatchObject({ status: 404 });
    expect(await failure(() => s.layerDetail({ kind: "dept", id: "nope" }))).toMatchObject({ status: 404 });
    expect(await failure(() => s.layerDetail({ kind: "self", id: w.chat() }))).toMatchObject({ status: 404 });
    expect(await failure(() => s.layerDetail({ kind: "global", id: "x" }))).toMatchObject({ status: 400 });
    expect(await failure(() => s.layerDetail({ kind: "weird", id: "x" }))).toMatchObject({ status: 400 });
  });
});

describe("the user's own edit", () => {
  it("is approved and in force at once, drops a held change, and is recorded as the user's", async () => {
    const manager = w.manager();
    const scope = { kind: "reports" as const, id: manager };
    w.rules(scope, "- old");
    writeOrgRules({ scope, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- ai", pendingHash: "h" }) });
    const layer = await service().saveLayer(scope, "- fresh\n- lines");
    expect(layer).toMatchObject({ approved: "- fresh\n- lines", held: null, lines: 2 });
    expect(readOrgRulesRow(scope)).toMatchObject({ approved: "- fresh\n- lines", accepted: "- fresh\n- lines", proposed: null, pendingHash: null });
    expect(readOrgRulesHistory(scope)[0]).toMatchObject({ change: "user_edit", actor: "user" });
  });

  it("refuses text past the limits with the reason, and stores nothing", async () => {
    const result = await failure(service().saveLayer(GLOBAL, "- x\n".repeat(2000)));
    expect(result).toMatchObject({ status: 400 });
    expect(result?.message).toContain("at most 4.0 KB");
    expect(readOrgRulesRow(GLOBAL)).toBeNull();
    expect(await failure(service().saveLayer(GLOBAL, 12))).toMatchObject({ status: 400 });
  });
});

describe("deciding a held change", () => {
  function held(): { scope: { kind: "reports"; id: string }; hash: string } {
    const manager = w.manager();
    const scope = { kind: "reports" as const, id: manager };
    w.rules(scope, "- base");
    writeOrgRules({ scope, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- base\n- more", pendingHash: "hold-1" }) });
    return { scope, hash: "hold-1" };
  }

  it("approving makes the held text the rules in force", async () => {
    const { scope, hash } = held();
    const layer = await service().decideLayer(scope, "approve", hash);
    expect(layer).toMatchObject({ approved: "- base\n- more", held: null });
    expect(readOrgRulesHistory(scope)[0]).toMatchObject({ change: "approved", actor: "user" });
  });

  it("keeping the rules drops the held text and changes nothing else", async () => {
    const { scope, hash } = held();
    const layer = await service().decideLayer(scope, "revert", hash);
    expect(layer).toMatchObject({ approved: "- base", held: null });
    expect(readOrgRulesHistory(scope)[0]).toMatchObject({ change: "declined", text: "- base\n- more" });
  });

  it("answers a stale or already decided hash with 409 and leaves the rules alone", async () => {
    const { scope, hash } = held();
    const s = service();
    expect(await failure(s.decideLayer(scope, "approve", "other"))).toMatchObject({ status: 409 });
    await s.decideLayer(scope, "revert", hash);
    expect(await failure(s.decideLayer(scope, "approve", hash))).toMatchObject({ status: 409 });
    expect(readOrgRulesRow(scope)?.approved).toBe("- base");
  });

  it("says a stale hash is gone, so the card still showing it closes; a decision that went through says it was decided", async () => {
    const { scope, hash } = held();
    const seen: Array<{ type: string; hash?: string; why?: string }> = [];
    const off = managerRulesEvents.on((e) => { if (e.type === "rules_change_withdrawn" || e.type === "rules_layer_decided") seen.push(e as never); });
    try {
      const s = service();
      await failure(s.decideLayer(scope, "revert", "older-change"));
      await s.decideLayer(scope, "revert", hash);
      await failure(s.decideLayer(scope, "approve", hash));
    } finally {
      off();
    }
    expect(seen).toEqual([
      expect.objectContaining({ type: "rules_change_withdrawn", hash: "older-change", why: "gone" }),
      expect.objectContaining({ type: "rules_layer_decided", hash, action: "revert" }),
      expect.objectContaining({ type: "rules_change_withdrawn", hash, why: "gone" }),
    ]);
  });

  it("refuses to approve a held text that would break a limit", async () => {
    const manager = w.manager();
    const scope = { kind: "reports" as const, id: manager };
    w.rules(scope, "- base");
    writeOrgRules({ scope, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- x\n".repeat(3000), pendingHash: "big" }) });
    expect(await failure(service().decideLayer(scope, "approve", "big"))).toMatchObject({ status: 400 });
    expect(readOrgRulesRow(scope)?.approved).toBe("- base");
  });

  it("validates the action and the hash", async () => {
    const { scope } = held();
    expect(await failure(service().decideLayer(scope, "maybe", "h"))).toMatchObject({ status: 400 });
    expect(await failure(service().decideLayer(scope, "approve", ""))).toMatchObject({ status: 400 });
  });
});

describe("a project's layer when its project has a manager", () => {
  it("goes through the manager rules service, which keeps the rules file in step", async () => {
    const manager = w.manager();
    const calls: string[] = [];
    const s = createOrgRulesService(w.env, {
      managedProject: (key) => key === w.keyA ? w.A.name : null,
      save: async (name, text) => { calls.push(`save ${name} ${text}`); },
      decide: async (name, action, hash) => { calls.push(`decide ${name} ${action} ${hash}`); },
    });
    await s.saveLayer({ kind: "project", id: w.keyA }, "- p");
    await s.decideLayer({ kind: "project", id: w.keyA }, "approve", "hh");
    expect(calls).toEqual([`save ${w.A.name} - p`, `decide ${w.A.name} approve hh`]);
    // A project without a manager is written directly.
    await s.saveLayer({ kind: "project", id: w.keyB }, "- b");
    expect(readOrgRulesRow({ kind: "project", id: w.keyB })?.approved).toBe("- b");
    expect(manager).toBeTruthy();
  });
});

describe("the switch", () => {
  it("refuses every call while the chart is off, and changes nothing", async () => {
    const manager = w.manager();
    w.setEnabled(false);
    const s = service();
    expect(await failure(() => s.mergedView({ session: manager }))).toMatchObject({ status: 409 });
    expect(await failure(() => s.layerDetail(GLOBAL))).toMatchObject({ status: 409 });
    expect(await failure(s.saveLayer(GLOBAL, "- x"))).toMatchObject({ status: 409 });
    expect(await failure(s.decideLayer(GLOBAL, "approve", "h"))).toMatchObject({ status: 409 });
    expect(readOrgRulesRow(GLOBAL)).toBeNull();
  });
});

describe("a write that did not come from PPM's own page", () => {
  const seen: Array<Record<string, unknown>> = [];
  const off = managerRulesEvents.on((e) => { if (e.type === "rules_layer_foreign") seen.push(e as never); });
  beforeEach(() => { seen.length = 0; });

  it("is said for an edit of any non-manager layer, with the lines it changed and the fetch-site it came from", async () => {
    w.manager();
    await service().saveLayer(GLOBAL, "- one", "same-origin");
    expect(seen).toEqual([]);
    await service().saveLayer(GLOBAL, "- one\n- two", null);
    await service().saveLayer(GLOBAL, "- two", "cross-site");
    expect(seen).toEqual([
      { type: "rules_layer_foreign", layer: "Global", action: "edit", fetchSite: null, added: ["- two"], removed: [] },
      { type: "rules_layer_foreign", layer: "Global", action: "edit", fetchSite: "cross-site", added: [], removed: ["- one"] },
    ]);
  });

  it("is said for a decision too, and not for the same-origin one", async () => {
    const manager = w.manager();
    const scope = { kind: "reports" as const, id: manager };
    w.rules(scope, "- base");
    writeOrgRules({ scope, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- base\n- more", pendingHash: "x1" }) });
    await service().decideLayer(scope, "approve", "x1", "same-origin");
    expect(seen).toEqual([]);
    writeOrgRules({ scope, change: "ai_proposed", actor: "manager", next: (c) => ({ ...c, proposed: "- other", pendingHash: "x2" }) });
    await service().decideLayer(scope, "revert", "x2", null);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({ action: "keep", fetchSite: null });
    off();
  });
});
