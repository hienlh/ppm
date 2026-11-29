/**
 * Which layers each kind of chat receives, in which order: agents and managers get all five,
 * child chats get global, project and their creator's chain, an ordinary chat and the Assistant
 * get none, and the chain of superiors is read through the chart's own reports-to, never raw.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { getDb } from "../../../src/services/db.service.ts";
import { putManagerChatRow } from "../../../src/services/assistant-managers/manager-chats-db.ts";
import { layerScopes, subjectOf } from "../../../src/services/org-rules/org-rules-layers.ts";
import { composeFor } from "../../../src/services/org-rules/org-rules-compose.ts";
import { createWorld } from "../../helpers/org-rules-world.ts";

const w = createWorld("layers");
beforeEach(() => w.reset());

const scopesOf = (id: string) => layerScopes(subjectOf(w.env, id)!).map((s) => `${s.kind}/${s.id}`);

describe("an agent", () => {
  it("gets global, project, department, each superior from the farthest to the nearest, and its own layer", () => {
    const assistant = w.chat();
    w.setAssistant(assistant);
    const manager = w.manager();
    const dept = w.department(w.A, "Review");
    const lead = w.agent(w.A, { title: "QL Review", superior: manager });
    const worker = w.agent(w.A, { title: "Worker", superior: lead, department: dept });
    expect(scopesOf(worker)).toEqual([
      "global/*", `project/${w.keyA}`, `dept/${dept}`,
      `reports/${assistant}`, `reports/${manager}`, `reports/${lead}`, `self/${worker}`,
    ]);
  });

  it("reads the chain through reports-to: a chat made manager after it joined under someone reports to the Assistant only", () => {
    const assistant = w.chat();
    w.setAssistant(assistant);
    const lead = w.agent(w.A);
    const becomesManager = w.agent(w.A, { superior: lead });
    putManagerChatRow({
      projectKey: w.keyA, projectPath: w.A.path, sessionId: becomesManager, providerId: "claude", assignedBy: "user", assignedAt: 5,
    });
    expect(scopesOf(becomesManager)).toEqual(["global/*", `project/${w.keyA}`, `reports/${assistant}`, `self/${becomesManager}`]);
    // Whoever has no superior of its own now reports to that manager.
    const direct = w.agent(w.A);
    expect(scopesOf(direct)).toEqual(["global/*", `project/${w.keyA}`, `reports/${assistant}`, `reports/${becomesManager}`, `self/${direct}`]);
  });

  it("has no manager layer in a project with none: it reports straight to the Assistant", () => {
    const assistant = w.chat();
    w.setAssistant(assistant);
    const agent = w.agent(w.B);
    expect(scopesOf(agent)).toEqual(["global/*", `project/${w.keyB}`, `reports/${assistant}`, `self/${agent}`]);
  });

  it("ignores an archived agent: it is an ordinary chat again", () => {
    const agent = w.agent(w.A);
    expect(subjectOf(w.env, agent)).not.toBeNull();
    getDb().query("UPDATE org_members SET archived_at = 1 WHERE session_id = ?").run(agent);
    expect(subjectOf(w.env, agent)).toBeNull();
  });
});

describe("a manager chat", () => {
  it("gets all five layers, with the Assistant as its only superior", () => {
    const assistant = w.chat();
    w.setAssistant(assistant);
    const manager = w.manager();
    expect(subjectOf(w.env, manager)?.kind).toBe("manager");
    expect(scopesOf(manager)).toEqual(["global/*", `project/${w.keyA}`, `reports/${assistant}`, `self/${manager}`]);
  });
});

describe("a child chat", () => {
  it("gets global, project and the reports layers of its creator and the creator's superiors: no department, no own layer", () => {
    const assistant = w.chat();
    w.setAssistant(assistant);
    const manager = w.manager();
    const dept = w.department(w.A, "Review");
    const lead = w.agent(w.A, { superior: manager, department: dept });
    const child = w.child(lead);
    expect(subjectOf(w.env, child)?.kind).toBe("child");
    expect(scopesOf(child)).toEqual(["global/*", `project/${w.keyA}`, `reports/${assistant}`, `reports/${manager}`, `reports/${lead}`]);
  });

  it("finds the org chat through a chain of spawned chats", () => {
    const manager = w.manager();
    const grandchild = w.child(w.child(manager));
    expect(subjectOf(w.env, grandchild)?.kind).toBe("child");
    expect(scopesOf(grandchild)).toContain(`reports/${manager}`);
  });

  it("is a child of the manager too", () => {
    const manager = w.manager();
    expect(scopesOf(w.child(manager))).toEqual(["global/*", `project/${w.keyA}`, `reports/${manager}`]);
  });
});

describe("chats no rules reach", () => {
  it("get no layers: an ordinary chat, a chat spawned by one, and the Assistant itself", () => {
    const assistant = w.chat();
    w.setAssistant(assistant);
    const plain = w.chat();
    expect(subjectOf(w.env, plain)).toBeNull();
    expect(subjectOf(w.env, w.child(plain))).toBeNull();
    expect(subjectOf(w.env, assistant)).toBeNull();
  });
});

describe("the merged text of a team", () => {
  it("puts every layer a chat receives in order and shows a child only what its creator's chain wrote", () => {
    const manager = w.manager();
    const lead = w.agent(w.A, { title: "QL Review", superior: manager });
    w.rules({ kind: "global", id: "*" }, "- G");
    w.rules({ kind: "project", id: w.keyA }, "- P");
    w.rules({ kind: "reports", id: manager }, "- FROM-MANAGER");
    w.rules({ kind: "reports", id: lead }, "- FROM-LEAD");
    w.rules({ kind: "self", id: lead }, "- OWN");
    const own = composeFor(w.env, subjectOf(w.env, lead)!).text;
    const child = composeFor(w.env, subjectOf(w.env, w.child(lead))!).text;
    expect(own.indexOf("- G")).toBeLessThan(own.indexOf("- P"));
    expect(own.indexOf("- P")).toBeLessThan(own.indexOf("- FROM-MANAGER"));
    expect(own.indexOf("- FROM-MANAGER")).toBeLessThan(own.indexOf("- OWN"));
    // What a superior wrote for its reports does not apply to itself, only to those below it.
    expect(own).not.toContain("- FROM-LEAD");
    expect(child).toContain("- FROM-LEAD");
    expect(child).toContain("- FROM-MANAGER");
    expect(child).not.toContain("- OWN");
  });
});
