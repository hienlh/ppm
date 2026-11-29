/**
 * `/team`'s list as data: chart order and depth, who hangs under whom, which agents are left out,
 * the project filter and the ten-a-page paging. Pure — it reads an `OrgView` and nothing else.
 */
import { describe, expect, it } from "bun:test";
import type { OrgChatState, OrgDepartment, OrgMemberView, OrgProjectView, OrgView } from "../../../../src/shared/org.ts";
import { pageOf, teamProjectNames, teamRows, TEAM_PAGE_SIZE } from "../../../../src/services/assistant-telegram/assistant-telegram-team-list.ts";

let n = 0;
function member(project: string, title: string, over: Partial<OrgMemberView> = {}): OrgMemberView {
  n++;
  return {
    sessionId: `s-${title}`, providerId: "claude", projectName: project, title, icon: "bot", superiorSessionId: null, departmentId: null,
    createdByKind: "user", createdBySession: null, createdAt: n, updatedAt: n, archivedAt: null,
    chatTitle: `chat of ${title}`, state: "idle" as OrgChatState, schedules: 0, currentTask: null,
    reportsTo: { kind: "manager", sessionId: `mgr-${project}` },
    ...over,
  };
}
function project(name: string, members: OrgMemberView[], over: Partial<OrgProjectView> = {}): OrgProjectView {
  return {
    name, path: `/p/${name}`,
    manager: { sessionId: `mgr-${name}`, providerId: "claude", chatTitle: "manager chat", state: "working", schedules: 0, currentTask: null },
    departments: [], members, children: [], childCounts: {}, ...over,
  };
}
const view = (...projects: OrgProjectView[]): OrgView => ({ enabled: true, assistant: { sessionId: "asst" }, projects });
const roles = (v: OrgView, filter: string | null = null) => teamRows(v, filter).map((r) => `${r.depth}:${r.role}`);

describe("team rows in chart order", () => {
  it("lists the manager first, then agents under it, each followed by the agents reporting to it", () => {
    const lead = member("alpha", "Lead");
    const v = view(project("alpha", [
      lead,
      member("alpha", "Mail", { reportsTo: { kind: "member", sessionId: lead.sessionId }, superiorSessionId: lead.sessionId }),
      member("alpha", "Billing"),
    ]));
    expect(roles(v)).toEqual(["0:Manager", "1:Lead", "2:Mail", "1:Billing"]);
  });

  it("orders siblings by department, agents with none last", () => {
    const depts: OrgDepartment[] = [
      { id: "d1", projectName: "alpha", name: "Support", headSessionId: null, createdAt: 1 },
      { id: "d2", projectName: "alpha", name: "Billing", headSessionId: null, createdAt: 2 },
    ];
    const v = view(project("alpha", [
      member("alpha", "Loose"), member("alpha", "Help", { departmentId: "d1" }), member("alpha", "Invoices", { departmentId: "d2" }),
    ], { departments: depts }));
    expect(teamRows(v, null).map((r) => r.role)).toEqual(["Manager", "Invoices", "Help", "Loose"]);
    expect(teamRows(v, null).find((r) => r.role === "Help")!.departmentName).toBe("Support");
  });

  it("uses the agent row's title for a manager that is also an agent, and does not list it twice", () => {
    const v = view(project("alpha", [member("alpha", "Captain", { sessionId: "mgr-alpha", reportsTo: { kind: "assistant", sessionId: "asst" } }), member("alpha", "Mail")]));
    const rows = teamRows(v, null);
    expect(rows.map((r) => `${r.depth}:${r.role}`)).toEqual(["0:Captain", "1:Mail"]);
    expect(rows[0]!.isManager).toBe(true);
    expect(rows[0]!.reportsTo).toBe("PPM Assistant");
  });

  it("hangs agents from the top when the project has no manager, and leaves archived agents out", () => {
    const v = view(project("alpha", [member("alpha", "Mail", { reportsTo: { kind: "assistant", sessionId: "asst" } }), member("alpha", "Old", { archivedAt: 5 })], { manager: null }));
    expect(roles(v)).toEqual(["0:Mail"]);
  });

  it("does not loop on agents that report to each other", () => {
    const a = member("alpha", "A", { reportsTo: { kind: "member", sessionId: "s-B" } });
    const b = member("alpha", "B", { reportsTo: { kind: "member", sessionId: "s-A" } });
    const rows = teamRows(view(project("alpha", [a, b], { manager: null })), null);
    expect(rows.map((r) => r.role).sort()).toEqual(["A", "B"]);
  });

  it("carries the child-chat count, the state and who each agent reports to", () => {
    const lead = member("alpha", "Lead", { state: "needs" });
    const mail = member("alpha", "Mail", { reportsTo: { kind: "member", sessionId: lead.sessionId } });
    const rows = teamRows(view(project("alpha", [lead, mail], { childCounts: { [lead.sessionId]: 3 } })), null);
    expect(rows.find((r) => r.role === "Lead")).toMatchObject({ childChats: 3, state: "needs", reportsTo: "Manager" });
    expect(rows.find((r) => r.role === "Mail")!.reportsTo).toBe("Lead");
  });
});

describe("the project filter and paging", () => {
  const v = view(project("alpha", [member("alpha", "A1")]), project("beta", [member("beta", "B1")]), project("empty", [], { manager: null }));

  it("names the projects that have someone, and filters to one", () => {
    expect(teamProjectNames(v)).toEqual(["alpha", "beta"]);
    expect(teamRows(v, "beta").map((r) => r.projectName)).toEqual(["beta", "beta"]);
    expect(teamRows(v, "gone")).toEqual([]);
  });

  it("pages ten to a page and clamps the page number", () => {
    const rows = Array.from({ length: 23 }, (_, i) => i);
    expect(pageOf(rows, 0)).toMatchObject({ pages: 3, page: 0 });
    expect(pageOf(rows, 0).rows).toHaveLength(TEAM_PAGE_SIZE);
    expect(pageOf(rows, 2).rows).toEqual([20, 21, 22]);
    expect(pageOf(rows, 9).page).toBe(2);
    expect(pageOf([], 4)).toEqual({ rows: [], page: 0, pages: 1 });
  });
});
