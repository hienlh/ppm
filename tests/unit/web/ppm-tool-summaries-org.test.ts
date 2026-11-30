/**
 * The cards of the agent org chart's tools: `org_rules_propose`, `org_member_update`, the PPM
 * Assistant's `org_overview`, and `create_session` with a `role`. Each is read from real tool
 * output, from a refusal and from odd output, under Claude's name and Codex's; nothing missing or
 * malformed is ever shown as "undefined".
 */
import { describe, expect, it } from "bun:test";
import { ppmToolIcon, ppmToolSummary } from "../../../src/web/lib/ppm-tool-call";
import { sessionCollabToolCall, sessionCollabToolResult } from "../../../src/web/lib/session-collab-tool-call";

const claude = (tool: string) => `mcp__ppm-sessions__${tool}`;
const codex = (tool: string) => `ppm_sessions:${tool}`;
const json = (value: unknown) => JSON.stringify(value, null, 1);

function summary(name: string, input: unknown, output?: string, isError = false) {
  return ppmToolSummary(name, input, { output, isError });
}

describe("org_rules_propose", () => {
  const input = { scope: "self", text: "- never force push", reason: "safer" };

  it("says cautious lines were added, with the layer and how many", () => {
    const out = json({ applied: true, layer: "Own", lines: 2, note: "PPM checked these lines." });
    for (const name of [claude("org_rules_propose"), codex("org_rules_propose")]) {
      expect(summary(name, input, out)).toEqual({ label: "Added rules", detail: "Own", badge: "2 lines" });
    }
  });

  it("says how many lines a change in force added and removed", () => {
    const added = json({ applied: true, layer: "Own", added: 3, removed: 0, note: "In force." });
    expect(summary(claude("org_rules_propose"), input, added)).toEqual({ label: "Added rules", detail: "Own", badge: "3 lines" });
    const rewritten = json({ applied: true, layer: "Own", added: 1, removed: 2, note: "In force." });
    expect(summary(claude("org_rules_propose"), input, rewritten)).toEqual({ label: "Changed rules", detail: "Own", badge: "+1 −2" });
  });

  it("says which new duty lines wait for the user when the rest is in force", () => {
    const out = json({ applied: true, held: true, layer: "Project alpha", reason: "duty", waiting: ["- run x", "- post y"], added: 1, removed: 0 });
    expect(summary(claude("org_rules_propose"), input, out)).toEqual({ label: "Changed rules", detail: "Project alpha", badge: "2 lines wait for the user" });
  });

  it("says a held change waits for the user", () => {
    const out = json({ applied: false, held: true, layer: "Project alpha", reason: "relaxes_or_unclear", note: "Not in force." });
    expect(summary(claude("org_rules_propose"), input, out)).toEqual({ label: "Proposed a rule change", detail: "Project alpha", badge: "waits for the user" });
  });

  it("reads Codex's wrapped arguments while it runs, and a refusal from the input alone", () => {
    expect(summary(codex("org_rules_propose"), { server: "ppm_sessions", tool: "org_rules_propose", arguments: input })).toEqual({ label: "Propose rules", detail: "its own rules" });
    const refused = summary(claude("org_rules_propose"), { scope: "global", text: "- x", reason: "r" }, "The global rules are the user's alone: no AI may propose a change to them.", true);
    expect(refused).toEqual({ label: "Propose rules", detail: "global" });
  });

  it("names a no-change answer, and survives odd output", () => {
    expect(summary(claude("org_rules_propose"), input, json({ applied: false, layer: "Own", note: "That text changes nothing." }))).toMatchObject({ badge: "no change" });
    for (const odd of ["", "plain words", "[1,2]", json({ applied: "yes", layer: 4, lines: -1 })]) {
      const s = summary(claude("org_rules_propose"), input, odd);
      expect(s?.label).toBeTruthy();
      expect(JSON.stringify(s)).not.toContain("undefined");
    }
    expect(summary(claude("org_rules_propose"), { scope: 7 })).toEqual({ label: "Propose rules" });
  });
});

describe("org_member_update", () => {
  const input = { session: "agent-1", title: "Release manager", icon: "git-merge" };

  it("says which agent changed and which fields, and opens its chat", () => {
    const out = json({ updated: true, agent: { session: "agent-1", title: "Release manager", changed: ["Title", "Icon"] }, note: "The user allowed it." });
    for (const name of [claude("org_member_update"), codex("org_member_update")]) {
      expect(summary(name, input, out)).toEqual({
        label: "Changed agent", detail: "“Release manager” · title, icon", session: { sessionId: "agent-1" },
      });
    }
  });

  it("says an agent was archived, while it runs and once it is done", () => {
    const args = { session: "agent-1", archive: true };
    expect(summary(claude("org_member_update"), args)).toMatchObject({ label: "Archive agent", session: { sessionId: "agent-1" } });
    const out = json({ updated: true, agent: { session: "agent-1", title: "Reviewer", changed: ["Archived"] } });
    expect(summary(claude("org_member_update"), args, out)).toEqual({ label: "Archived agent", detail: "“Reviewer”", session: { sessionId: "agent-1" } });
  });

  it("says what was asked while it waits on the card, and why it did not happen when it was declined", () => {
    expect(summary(claude("org_member_update"), input)).toEqual({
      label: "Change agent", detail: "“Release manager” · title, icon", session: { sessionId: "agent-1" },
    });
    const denied = json({ done: false, outcome: "denied", note: "The user said no. The agent was not changed." });
    expect(summary(claude("org_member_update"), input, denied, true)).toMatchObject({ label: "Change agent", badge: "denied" });
    const stale = json({ done: false, outcome: "stale", note: "The agent changed meanwhile." });
    expect(summary(claude("org_member_update"), { session: "agent-1", superior: null }, stale, true)).toMatchObject({ badge: "stale", detail: "superior" });
  });

  it("falls back to the input on a plain refusal and never shows undefined for odd output", () => {
    const refusal = summary(claude("org_member_update"), input, "That chat is not an active agent of a team.", true);
    expect(refusal).toMatchObject({ label: "Change agent", session: { sessionId: "agent-1" } });
    for (const odd of ["", "{", json({ updated: true }), json({ updated: true, agent: { session: 3, changed: "x" } }), json({ agent: null })]) {
      const s = summary(claude("org_member_update"), input, odd);
      expect(s?.label).toBeTruthy();
      expect(JSON.stringify(s)).not.toContain("undefined");
    }
    expect(summary(claude("org_member_update"), {})).toEqual({ label: "Change agent" });
  });
});

describe("org_overview (the PPM Assistant's)", () => {
  const text = [
    "Agent org chart. Root: PPM Assistant (session a1).",
    "",
    "Project alpha",
    "Departments: Review",
    "1. Manager · working · session mgr",
    "   reports to PPM Assistant · 0 rule lines",
    "2. PR reviewer · idle · session rev",
    "   reports to Manager · department Review · 3 rule lines",
    "  └ 3. Tester · idle · session tst",
  ].join("\n");

  it("counts the agents it listed under either provider's name", () => {
    for (const name of ["mcp__ppm-assistant__org_overview", "ppm_assistant:org_overview"]) {
      expect(summary(name, { project: "alpha" }, text)).toEqual({ label: "Showed agent team", detail: "alpha", badge: "3 agents" });
    }
  });

  it("says when there is no team, while it runs, and when it was refused", () => {
    const none = "The agent org chart has no agents yet: no project has a manager chat or an agent.";
    expect(summary("mcp__ppm-assistant__org_overview", {}, none)).toEqual({ label: "Showed agent team", detail: undefined, badge: "0 agents" });
    expect(summary("mcp__ppm-assistant__org_overview", { project: "alpha" })).toEqual({ label: "Show agent team", detail: "alpha" });
    expect(summary("mcp__ppm-assistant__org_overview", {}, "The agent org chart is turned off.", true)).toEqual({ label: "Show agent team", detail: undefined });
  });

  it("survives odd output", () => {
    for (const odd of ["", "{}", "null"]) expect(JSON.stringify(summary("mcp__ppm-assistant__org_overview", {}, odd))).not.toContain("undefined");
  });
});

describe("the chip", () => {
  it("is the team's for the org tools and nothing else's", () => {
    expect(ppmToolIcon(claude("org_rules_propose"))).toBe("org");
    expect(ppmToolIcon(claude("org_member_update"))).toBe("org");
    expect(ppmToolIcon(claude("ppm_task_list"))).toBe("task");
  });
});

describe("create_session with a role", () => {
  const input = { title: "Mail", task: "Go through the inbox.", role: { title: "Mail manager", department: "Ops", rules: "- never send without asking" } };

  it("reads the role from the call, under both names, and leaves it out when there is none", () => {
    const call = sessionCollabToolCall(claude("create_session"), input);
    expect(call).toMatchObject({ tool: "create_session", role: { title: "Mail manager", department: "Ops", rules: "- never send without asking" } });
    expect(sessionCollabToolCall(codex("create_session"), { server: "ppm_sessions", tool: "create_session", arguments: input })).toMatchObject({ role: { title: "Mail manager" } });
    expect(sessionCollabToolCall(claude("create_session"), { title: "Plain", task: "Do it." })).not.toHaveProperty("role");
  });

  it("ignores a role that is not an object with a title", () => {
    for (const role of ["agent", 4, null, {}, { title: "  " }, { title: 7 }]) {
      expect(sessionCollabToolCall(claude("create_session"), { ...input, role })).not.toHaveProperty("role");
    }
  });

  it("reads the agent and the note back from the answer", () => {
    const answer = json({ sessionId: "s1", title: "Mail", providerId: "claude", model: null, agent: { title: "Mail manager", icon: "send" }, note: "the agent exists, but its rules were not saved" });
    expect(sessionCollabToolResult(answer)).toMatchObject({ sessionId: "s1", agent: { title: "Mail manager" }, note: "the agent exists, but its rules were not saved" });
    expect(sessionCollabToolResult(json({ sessionId: "s1", agent: "x", note: 4 }))).not.toHaveProperty("agent");
  });
});
