/**
 * What the org store derives from one `GET /api/org` read: the agent marks beside chat titles, the
 * count of chats waiting on the user, and the rules for offering "Turn into agent".
 */
import { describe, expect, it } from "bun:test";
import type { OrgMemberView, OrgView } from "../../../src/shared/org";
import { countNeeds, nextLiveDelay, ORG_LIVE_THROTTLE_MS, reduceOrgView } from "../../../src/web/stores/org-store";
import { canTurnIntoAgent, indexAgents } from "../../../src/web/lib/org/org-agent-index";
import { ORG_ICON_COMPONENTS, orgIconComponent } from "../../../src/web/components/org-chart/org-icons";
import { ORG_ICONS } from "../../../src/shared/org";

function member(sessionId: string, over: Partial<OrgMemberView> = {}): OrgMemberView {
  return {
    sessionId, providerId: "claude", chatTitle: null, state: "idle", schedules: 0, currentTask: null,
    projectName: "ppm", title: `T ${sessionId}`, icon: "bug", superiorSessionId: null, departmentId: null,
    createdByKind: "user", createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null,
    reportsTo: { kind: "manager", sessionId: "mgr" }, ...over,
  };
}

function view(enabled = true): OrgView {
  return {
    enabled, assistant: { sessionId: "asst" },
    projects: [{
      name: "ppm", path: "/p", departments: [],
      manager: { sessionId: "mgr", providerId: "claude", chatTitle: "QL", state: "needs", schedules: 0, currentTask: null },
      members: [member("a"), member("b", { archivedAt: 9, state: "needs" }), member("mgr", { title: "Lead" }), member("c", { state: "needs" })],
      children: [{ sessionId: "k1", providerId: "claude", chatTitle: null, state: "needs", schedules: 0, currentTask: null, parentSessionId: "a" }],
      childCounts: { a: 1 },
    }],
  };
}

describe("reduceOrgView", () => {
  it("derives the marks and the waiting count, and marks the store as loaded", () => {
    const out = reduceOrgView(view());
    expect(out.loaded).toBe(true);
    expect(out.error).toBeNull();
    expect(out.agents.get("a")).toEqual({ title: "T a", icon: "bug", projectName: "ppm", archived: false, manager: false });
    // Manager (1) + member c (1) + listed child chat (1); the archived member and the manager row are not counted again.
    expect(out.needs).toBe(3);
  });

  it("gives no marks while the feature is off", () => {
    const out = reduceOrgView(view(false));
    expect(out.agents.size).toBe(0);
  });
});

describe("normalizeOrgView", () => {
  it("reads a response without a projects list as a chart that is off, so it is not read again on every mount", () => {
    for (const raw of [null, undefined, "<html>", { sessions: [] }, { projects: "x" }]) {
      const state = reduceOrgView(raw as never);
      expect(state).toMatchObject({ loaded: true, needs: 0, view: { enabled: false, projects: [] } });
      expect(state.agents.size).toBe(0);
    }
  });
});

describe("indexAgents", () => {
  it("marks archived agents as archived and the manager's own row as the manager", () => {
    const marks = indexAgents(view());
    expect(marks.get("b")!.archived).toBe(true);
    expect(marks.get("mgr")!.manager).toBe(true);
    expect(marks.has("k1")).toBe(false);
    expect(indexAgents(null).size).toBe(0);
  });
});

describe("countNeeds", () => {
  it("is zero for a quiet chart", () => {
    expect(countNeeds({ enabled: true, assistant: { sessionId: null }, projects: [] })).toBe(0);
  });
});

describe("canTurnIntoAgent", () => {
  const v = view();
  const marks = indexAgents(v);

  it("is offered for an ordinary chat while the feature is on", () => {
    expect(canTurnIntoAgent(v, marks, { sessionId: "plain" })).toBe(true);
  });
  it("is hidden for an agent (archived too), a design chat, an Assistant session and while the feature is off or unread", () => {
    expect(canTurnIntoAgent(v, marks, { sessionId: "a" })).toBe(false);
    expect(canTurnIntoAgent(v, marks, { sessionId: "b" })).toBe(false);
    expect(canTurnIntoAgent(v, marks, { sessionId: "plain", design: true })).toBe(false);
    expect(canTurnIntoAgent(v, marks, { sessionId: "plain", assistant: true })).toBe(false);
    expect(canTurnIntoAgent(view(false), indexAgents(view(false)), { sessionId: "plain" })).toBe(false);
    expect(canTurnIntoAgent(null, new Map(), { sessionId: "plain" })).toBe(false);
  });
  it("is offered for the project's manager chat, which takes a title and an icon, until it has one", () => {
    expect(canTurnIntoAgent(v, marks, { sessionId: "mgr-plain" })).toBe(true);
    const titled = indexAgents({ ...v, projects: v.projects.map((p) => ({ ...p, members: [...p.members, member("mgr-plain")] })) });
    expect(canTurnIntoAgent(v, titled, { sessionId: "mgr-plain" })).toBe(false);
  });
});

describe("agent icons", () => {
  it("has a component for every icon the server accepts, and falls back to the bot for an unknown name", () => {
    for (const name of ORG_ICONS) expect(ORG_ICON_COMPONENTS[name]).toBeDefined();
    expect(orgIconComponent("not-an-icon")).toBe(ORG_ICON_COMPONENTS.bot);
    expect(orgIconComponent(null)).toBe(ORG_ICON_COMPONENTS.bot);
  });
});

describe("nextLiveDelay", () => {
  it("waits out the rest of the window since the last live read, and not at all after it", () => {
    expect(nextLiveDelay(10_000, 0)).toBe(0);
    expect(nextLiveDelay(10_000, 9_500)).toBe(ORG_LIVE_THROTTLE_MS - 500);
    expect(nextLiveDelay(10_000, 10_000)).toBe(ORG_LIVE_THROTTLE_MS);
    expect(nextLiveDelay(10_000, 20_000)).toBe(ORG_LIVE_THROTTLE_MS);
  });
});
