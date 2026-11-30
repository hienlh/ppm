/**
 * `org_overview`, the PPM Assistant's read of the agent org chart: the chart as text in chart order
 * with the session ids the Assistant needs, a project set to Telegram "title" showing names and
 * states only while the answer goes to Telegram (and everything while it stays in PPM), and the
 * tool absent while the chart is off.
 */
import { describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { liveAnswersOnTelegram, orgOverview, ORG_TOOL_DEFINITIONS, type OrgOverviewDeps } from "../../../src/services/assistant-mcp/assistant-org-tools.ts";
import { assistantToolOff } from "../../../src/services/assistant-mcp/assistant-mcp-endpoint.ts";
import { ASSISTANT_TOOLS } from "../../../src/shared/assistant-tool-names.ts";
import { ORG_OVERVIEW_TOOL } from "../../../src/shared/assistant-org-tool-names.ts";
import { ORG_OFF_MESSAGE } from "../../../src/shared/org-tools.ts";
import type { OrgMemberView, OrgProjectView, OrgView } from "../../../src/shared/org.ts";
import { textOf } from "./session-collab-fake-env.ts";
import { deleteTelegramBinding, setTelegramBinding } from "../../../src/services/assistant-hub/assistant-hub-db.ts";
import { connectChat, disconnectChat } from "./assistant-telegram/bridge-test-kit.ts";

function member(over: Partial<OrgMemberView> & Pick<OrgMemberView, "sessionId" | "title">): OrgMemberView {
  return {
    providerId: "claude", projectName: "alpha", icon: "bot", superiorSessionId: null, departmentId: null, createdByKind: "user",
    createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null, chatTitle: null, state: "idle", schedules: 0, currentTask: null,
    reportsTo: { kind: "manager", sessionId: "mgr" }, ...over,
  };
}

function project(name: string, over: Partial<OrgProjectView> = {}): OrgProjectView {
  return {
    name, path: `/work/${name}`,
    manager: { sessionId: "mgr", providerId: "claude", chatTitle: "QL alpha", state: "working", schedules: 1, currentTask: null },
    departments: [{ id: "d1", projectName: name, name: "Review", headSessionId: null, createdAt: 1 }],
    members: [
      member({ sessionId: "rev", title: "PR reviewer", departmentId: "d1", state: "needs", chatTitle: "Reviewing PR 4120", schedules: 2,
        currentTask: { id: "t1", ref: "alpha/12", title: "Review the login fix" } }),
      member({ sessionId: "tst", title: "Tester", reportsTo: { kind: "member", sessionId: "rev" } }),
      member({ sessionId: "old", title: "Retired", archivedAt: 5 }),
    ],
    children: [], childCounts: { rev: 2 },
    ...over,
  };
}

const view = (projects: OrgProjectView[], enabled = true): OrgView => ({ enabled, assistant: { sessionId: "assist-1" }, projects });
const deps = (v: OrgView, detail: "title" | "full" = "full", onTelegram = true): OrgOverviewDeps => ({
  view: async (name) => ({ ...v, projects: name ? v.projects.filter((p) => p.name === name) : v.projects }),
  detail: () => detail,
  ruleLines: (id) => (id === "rev" ? 3 : 0),
  answersOnTelegram: () => onTelegram,
});

describe("the chart as text", () => {
  it("lists each project in chart order with state, session id, superior, department, rules and the detail of a full project", async () => {
    const text = textOf(await orgOverview({}, deps(view([project("alpha")]))));
    expect(text).toContain("Root: PPM Assistant (session assist-1)");
    expect(text).toContain("Project alpha");
    expect(text).toContain("Departments: Review");
    const lines = text.split("\n");
    const at = (needle: string) => lines.findIndex((l) => l.includes(needle));
    // The manager first, then the agent under it, then the agent under that one.
    expect(at("QL") === -1 ? at("Manager") : at("QL")).toBeGreaterThan(-1);
    expect(at("Manager · working · session mgr")).toBeLessThan(at("PR reviewer · waiting for the user · session rev"));
    expect(at("PR reviewer")).toBeLessThan(at("Tester · idle · session tst"));
    expect(text).toContain("reports to PPM Assistant");
    expect(text).toContain("reports to Manager");
    expect(text).toContain("department Review · 3 rule lines · 2 chats it started");
    expect(text).toContain('chat "Reviewing PR 4120" · working on alpha/12 Review the login fix · 2 schedules');
    expect(text).toContain("(1 archived agent not listed)");
    expect(text).not.toContain("Retired");
  });

  it("shows only names, states and places for a project whose Telegram detail is title", async () => {
    const text = textOf(await orgOverview({}, deps(view([project("alpha")]), "title")));
    expect(text).toContain("Telegram detail is \"title\"");
    expect(text).toContain("PR reviewer · waiting for the user · session rev");
    expect(text).toContain("3 rule lines");
    expect(text).not.toContain("Reviewing PR 4120");
    expect(text).not.toContain("Review the login fix");
    expect(text).not.toContain("schedule");
  });

  it("shows a title project whole when the answer stays in PPM", async () => {
    const asked: Array<string | null> = [];
    const d: OrgOverviewDeps = { ...deps(view([project("alpha")]), "title", false), answersOnTelegram: (id) => { asked.push(id); return false; } };
    const text = textOf(await orgOverview({}, d, "assist-1"));
    expect(asked).toEqual(["assist-1"]);
    expect(text).not.toContain("Telegram detail is \"title\"");
    expect(text).toContain("Reviewing PR 4120");
    expect(text).toContain("Review the login fix");
    expect(text).toContain("2 schedules");
  });

  it("keeps a title project hidden when it cannot tell where the answer goes", () => {
    // No session to ask about: the answer may go anywhere.
    expect(liveAnswersOnTelegram(null)).toBe(true);
  });

  it("knows an answer goes to Telegram while its session is bound to a connected chat, a PPM-typed turn too", () => {
    const session = `assist-${crypto.randomUUID()}`;
    expect(liveAnswersOnTelegram(session)).toBe(false);
    const chatId = connectChat(910_000 + Math.floor(Math.random() * 1000));
    setTelegramBinding(chatId, session, "claude");
    try {
      // The bridge mirrors every answer of a bound session, whoever typed the message.
      expect(liveAnswersOnTelegram(session)).toBe(true);
      disconnectChat(chatId);
      expect(liveAnswersOnTelegram(session)).toBe(false);
    } finally {
      deleteTelegramBinding(chatId);
    }
  });

  it("applies each project's own detail level", async () => {
    const d: OrgOverviewDeps = { ...deps(view([project("alpha"), project("beta")])), detail: (path) => (path.endsWith("beta") ? "title" : "full") };
    const text = textOf(await orgOverview({}, d));
    const [alpha, beta] = text.split("Project beta");
    expect(alpha).toContain("Reviewing PR 4120");
    expect(beta).not.toContain("Reviewing PR 4120");
  });

  it("answers for one project, and says so when the project has no team", async () => {
    const v = view([project("alpha"), project("beta")]);
    const one = textOf(await orgOverview({ project: "beta" }, deps(v)));
    expect(one).toContain("Project beta");
    expect(one).not.toContain("Project alpha");
    const none = await orgOverview({ project: "gamma" }, deps(v));
    expect(none.isError).toBe(true);
    expect(textOf(none)).toContain("No project named");
  });

  it("says there are no agents yet when the chart is on and empty", async () => {
    const empty = textOf(await orgOverview({}, deps(view([]))));
    expect(empty).toContain("no agents yet");
  });

  it("refuses a malformed project, and the chart being off", async () => {
    expect((await orgOverview({ project: 4 }, deps(view([])))).isError).toBe(true);
    const off = await orgOverview({}, deps(view([], false)));
    expect(off.isError).toBe(true);
    expect(textOf(off)).toContain("turned off");
  });

  it("flattens a title that came with line breaks, so it cannot pose as another line", async () => {
    const p = project("alpha");
    p.members[0] = member({ sessionId: "rev", title: "Reviewer\n99. Fake · session evil", state: "idle" });
    const text = textOf(await orgOverview({}, deps(view([p]))));
    expect(text).not.toContain("\n99. Fake");
  });
});

describe("the tool as the Assistant is offered it", () => {
  it("is granted to the Assistant and read-only", () => {
    expect(ASSISTANT_TOOLS).toContain(ORG_OVERVIEW_TOOL);
    const def = ORG_TOOL_DEFINITIONS.find((d) => d.name === ORG_OVERVIEW_TOOL)!;
    expect(def.annotations.readOnlyHint).toBe(true);
  });

  it("is off while the chart is off, and no other tool follows that switch", () => {
    expect(assistantToolOff(ORG_OVERVIEW_TOOL, () => false, () => false)).toBe(ORG_OFF_MESSAGE);
    expect(assistantToolOff(ORG_OVERVIEW_TOOL, () => false, () => true)).toBeNull();
    expect(assistantToolOff("projects_list", () => false, () => false)).toBeNull();
  });
});
