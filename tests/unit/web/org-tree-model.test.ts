/**
 * The chart's pure model: the tree built from `GET /api/org` (who sits under whom, departments,
 * chats, attention counts), the phone's level-by-level reading of it and the pickers' list of valid
 * superiors. These decide what both the desktop tree and the phone list show.
 */
import { describe, expect, it } from "bun:test";
import type { OrgChatInfo, OrgChildChat, OrgDepartment, OrgMemberView, OrgProjectView, OrgView } from "../../../src/shared/org";
import { ASSISTANT_NODE_ID, buildOrgTree, countTree, descendantIds, groupReports, projectChips } from "../../../src/web/lib/org/org-tree";
import { ascend, descend, hasLevelBelow, levelAt } from "../../../src/web/lib/org/org-levels";
import { validSuperiors } from "../../../src/web/lib/org/org-superiors";
import { canDragNode, dropSuperior } from "../../../src/web/lib/org/org-reparent";

const info = (sessionId: string, over: Partial<OrgChatInfo> = {}): OrgChatInfo => ({
  sessionId, providerId: "claude", chatTitle: null, state: "idle", schedules: 0, currentTask: null, ...over,
});

function member(sessionId: string, over: Partial<OrgMemberView> = {}): OrgMemberView {
  return {
    ...info(sessionId, { chatTitle: over.chatTitle ?? null }),
    projectName: "ppm", title: `Title ${sessionId}`, icon: "bot", superiorSessionId: null, departmentId: null,
    createdByKind: "user", createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null,
    reportsTo: { kind: "manager", sessionId: "mgr" }, ...over,
  } as OrgMemberView;
}

const dept = (id: string, name: string, projectName = "ppm"): OrgDepartment => ({ id, projectName, name, headSessionId: null, createdAt: 1 });
const child = (sessionId: string, parentSessionId: string, over: Partial<OrgChatInfo> = {}): OrgChildChat => ({ ...info(sessionId, over), parentSessionId });

function project(over: Partial<OrgProjectView> = {}): OrgProjectView {
  return { name: "ppm", path: "/p/ppm", manager: info("mgr", { chatTitle: "QL PPM" }), departments: [], members: [], children: [], childCounts: {}, ...over };
}
const view = (projects: OrgProjectView[], enabled = true): OrgView => ({ enabled, assistant: { sessionId: "asst" }, projects });

/** ppm: manager mgr; agents rev (Review dept) and rel (Release dept); rev has agent sub; chats under rev. */
function team(): OrgView {
  return view([project({
    departments: [dept("d-rev", "Review"), dept("d-rel", "Release")],
    members: [
      member("rev", { departmentId: "d-rev", state: "needs" }),
      member("rel", { departmentId: "d-rel" }),
      member("sub", { superiorSessionId: "rev", reportsTo: { kind: "member", sessionId: "rev" } }),
      member("solo", { reportsTo: { kind: "assistant", sessionId: "asst" } }),
    ],
    children: [child("c1", "rev", { chatTitle: "Review PR 91", state: "working" }), child("c2", "rev", { state: "needs" })],
    childCounts: { rev: 5 },
  }), project({ name: "nx", path: "/p/nx", manager: null, members: [member("mail", { projectName: "nx", reportsTo: { kind: "assistant", sessionId: "asst" } })] })]);
}

describe("buildOrgTree", () => {
  it("puts the Assistant on top, managers under it and agents under whoever they report to", () => {
    const m = buildOrgTree(team());
    expect(m.root.id).toBe(ASSISTANT_NODE_ID);
    expect(m.root.reports.map((n) => n.id).sort()).toEqual(["mail", "mgr", "solo"]);
    const mgr = m.nodes.get("mgr")!;
    expect(mgr.kind).toBe("manager");
    expect(mgr.name).toBe("QL PPM");
    expect(mgr.reports.map((n) => n.id).sort()).toEqual(["rel", "rev"]);
    expect(m.nodes.get("rev")!.reports.map((n) => n.id)).toEqual(["sub"]);
    expect(m.nodes.get("sub")!.parentId).toBe("rev");
  });

  it("names a node by its chat title, else its agent title, and gives chats a bubble not an icon", () => {
    const m = buildOrgTree(team());
    expect(m.nodes.get("rev")!.name).toBe("Title rev");
    expect(m.nodes.get("rev")!.icon).toBe("bot");
    const c1 = m.nodes.get("c1")!;
    expect([c1.kind, c1.name, c1.icon]).toEqual(["chat", "Review PR 91", null]);
    expect(m.nodes.get("c2")!.name).toBe("Chat");
  });

  it("lists child chats under their org chat with the rest counted from childCounts", () => {
    const rev = buildOrgTree(team()).nodes.get("rev")!;
    expect(rev.chats.map((c) => c.id)).toEqual(["c1", "c2"]);
    expect(rev.moreChats).toBe(3);
    expect(buildOrgTree(team()).nodes.get("rel")!.moreChats).toBe(0);
  });

  it("counts chats that wait on the user up through every ancestor", () => {
    const m = buildOrgTree(team());
    expect(m.nodes.get("rev")!.needs).toBe(2);
    expect(m.nodes.get("mgr")!.needs).toBe(2);
    expect(m.root.needs).toBe(2);
    expect(m.nodes.get("rel")!.needs).toBe(0);
  });

  it("hides archived agents unless asked, and an agent below a hidden one falls back to the manager", () => {
    const v = team();
    v.projects[0]!.members.find((x) => x.sessionId === "rev")!.archivedAt = 5;
    const hidden = buildOrgTree(v);
    expect(hidden.nodes.has("rev")).toBe(false);
    expect(hidden.nodes.get("sub")!.parentId).toBe("mgr");
    const shown = buildOrgTree(v, { showArchived: true });
    expect(shown.nodes.get("rev")!.archived).toBe(true);
    expect(shown.nodes.get("sub")!.parentId).toBe("rev");
  });

  it("filters to one project but still knows every project for the forms", () => {
    const m = buildOrgTree(team(), { project: "nx" });
    expect(m.root.reports.map((n) => n.id)).toEqual(["mail"]);
    expect(m.nodes.has("mgr")).toBe(false);
    expect(m.projects.map((p) => p.name)).toEqual(["ppm", "nx"]);
  });

  it("merges a manager's own member row into the manager node instead of drawing it twice", () => {
    const v = team();
    v.projects[0]!.members.push(member("mgr", { title: "Project lead", icon: "users", reportsTo: { kind: "assistant", sessionId: "asst" } }));
    const m = buildOrgTree(v);
    expect([...m.nodes.keys()].filter((k) => k === "mgr")).toHaveLength(1);
    expect(m.nodes.get("mgr")!.kind).toBe("manager");
    expect(m.nodes.get("mgr")!.subtitle).toBe("Project lead");
    expect(m.nodes.get("mgr")!.member).not.toBeNull();
  });

  it("survives a loop in the superior links by hanging the agent under the manager", () => {
    const v = view([project({
      members: [
        member("a", { reportsTo: { kind: "member", sessionId: "b" } }),
        member("b", { reportsTo: { kind: "member", sessionId: "a" } }),
      ],
    })]);
    const m = buildOrgTree(v);
    expect(m.nodes.get("a")).toBeDefined();
    expect(m.nodes.get("b")).toBeDefined();
    // Walking up from either reaches the root.
    for (const id of ["a", "b"]) {
      let at = m.nodes.get(id)!;
      for (let i = 0; i < 5 && at.id !== ASSISTANT_NODE_ID; i++) at = m.nodes.get(at.parentId!)!;
      expect(at.id).toBe(ASSISTANT_NODE_ID);
    }
  });

  it("falls back to the Assistant for a project with no manager", () => {
    const m = buildOrgTree(view([project({ manager: null, members: [member("x", { reportsTo: { kind: "manager", sessionId: null } })] })]));
    expect(m.nodes.get("x")!.parentId).toBe(ASSISTANT_NODE_ID);
  });
});

describe("groupReports, descendantIds, counts", () => {
  it("groups a node's reports by department in first-seen order with the loose ones last", () => {
    const m = buildOrgTree(team());
    const groups = groupReports(m.nodes.get("mgr")!, m.departments);
    expect(groups.map((g) => [g.department?.name ?? null, g.nodes.map((n) => n.id)])).toEqual([["Review", ["rev"]], ["Release", ["rel"]]]);
    const root = groupReports(m.root, m.departments);
    expect(root).toHaveLength(1);
    expect(root[0]!.department).toBeNull();
  });

  it("draws one Review region when a superior and its report are both in Review: the report sits in its superior's region", () => {
    const v = team();
    // QL Junior reports to QL Review PR, both in Review.
    v.projects[0]!.members.find((x) => x.sessionId === "sub")!.departmentId = "d-rev";
    const m = buildOrgTree(v);
    expect(groupReports(m.nodes.get("mgr")!, m.departments).filter((g) => g.department?.name === "Review").map((g) => g.nodes.map((n) => n.id))).toEqual([["rev"]]);
    // Under the Review lead the junior is no second Review region.
    expect(groupReports(m.nodes.get("rev")!, m.departments)).toEqual([{ department: null, nodes: [m.nodes.get("sub")!] }]);
  });

  it("gives people of one department in two different branches a region each", () => {
    const v = team();
    // The junior is in Review but reports to the Release agent: its region is under Release.
    const sub = v.projects[0]!.members.find((x) => x.sessionId === "sub")!;
    Object.assign(sub, { departmentId: "d-rev", superiorSessionId: "rel", reportsTo: { kind: "member", sessionId: "rel" } });
    const m = buildOrgTree(v);
    expect(groupReports(m.nodes.get("mgr")!, m.departments).find((g) => g.department?.name === "Review")?.nodes.map((n) => n.id)).toEqual(["rev"]);
    expect(groupReports(m.nodes.get("rel")!, m.departments).map((g) => [g.department?.name ?? null, g.nodes.map((n) => n.id)])).toEqual([["Review", ["sub"]]]);
  });

  it("collects everything below a node, chats excluded", () => {
    const m = buildOrgTree(team());
    expect([...descendantIds(m.nodes.get("mgr")!)].sort()).toEqual(["rel", "rev", "sub"]);
    expect(descendantIds(m.nodes.get("sub")!).size).toBe(0);
  });

  it("counts members and what they are doing; the Assistant and chats are not members", () => {
    const v = team();
    v.projects[0]!.members.find((x) => x.sessionId === "rel")!.state = "working";
    expect(countTree(buildOrgTree(v))).toEqual({ members: 6, working: 1, needs: 2 });
  });

  it("offers a chip per project with its active members and its manager", () => {
    expect(projectChips(team())).toEqual([{ name: "ppm", count: 5 }, { name: "nx", count: 1 }]);
  });
});

describe("phone levels", () => {
  const model = buildOrgTree(team());

  it("starts at the Assistant and descends one report at a time", () => {
    const top = levelAt(model, [], false);
    expect(top.current.id).toBe(ASSISTANT_NODE_ID);
    expect(top.crumbs.map((c) => c.id)).toEqual([ASSISTANT_NODE_ID]);
    const down = levelAt(model, descend(descend([], "mgr"), "rev"), true);
    expect(down.crumbs.map((c) => c.id)).toEqual([ASSISTANT_NODE_ID, "mgr", "rev"]);
    expect(down.groups.flatMap((g) => g.nodes.map((n) => n.id))).toEqual(["sub"]);
    expect(down.chats.map((c) => c.id)).toEqual(["c1", "c2"]);
    expect(levelAt(model, ["mgr", "rev"], false).chats).toEqual([]);
  });

  it("keeps only the part of a path that still exists, so a moved node shortens it", () => {
    expect(levelAt(model, ["mgr", "ghost", "rev"], false).path).toEqual(["mgr"]);
    expect(levelAt(model, ["rev"], false).path).toEqual([]);
  });

  it("climbs and knows whether a row leads anywhere", () => {
    expect(ascend(["a", "b", "c"])).toEqual(["a", "b"]);
    expect(ascend([])).toEqual([]);
    expect(ascend(["a", "b", "c"], 2)).toEqual(["a"]);
    expect(hasLevelBelow(model.nodes.get("sub")!, true)).toBe(false);
    expect(hasLevelBelow(model.nodes.get("rev")!, false)).toBe(true);
    const rel = model.nodes.get("rel")!;
    expect(hasLevelBelow(rel, true)).toBe(false);
  });
});

describe("validSuperiors", () => {
  const model = buildOrgTree(team());
  const values = (c: ReturnType<typeof validSuperiors>) => c.map((x) => x.value);

  it("offers the default, the Assistant, the manager and the project's other agents", () => {
    expect(values(validSuperiors(model, { projectName: "ppm", selfId: "rel" }))).toEqual([null, "asst", "mgr", "rev", "sub", "solo"]);
  });

  it("leaves out the agent itself and everything below it, which would loop", () => {
    expect(values(validSuperiors(model, { projectName: "ppm", selfId: "rev" }))).toEqual([null, "asst", "mgr", "rel", "solo"]);
  });

  it("offers a manager chat only the Assistant, and a project with no manager no manager choice", () => {
    expect(values(validSuperiors(model, { projectName: "ppm", selfId: "mgr", isManager: true }))).toEqual([null, "asst"]);
    expect(values(validSuperiors(model, { projectName: "nx" }))).toEqual([null, "asst", "mail"]);
  });

  it("never offers an agent of another project or an archived one", () => {
    const v = team();
    v.projects[0]!.members.find((x) => x.sessionId === "solo")!.archivedAt = 2;
    const m = buildOrgTree(v, { showArchived: true });
    expect(values(validSuperiors(m, { projectName: "ppm" }))).not.toContain("solo");
    expect(values(validSuperiors(m, { projectName: "ppm" }))).not.toContain("mail");
  });
});

describe("drag to reparent", () => {
  const model = buildOrgTree(team());

  it("only an active agent can be dragged", () => {
    expect(canDragNode(model.nodes.get("rel")!)).toBe(true);
    expect(canDragNode(model.nodes.get("mgr")!)).toBe(false);
    expect(canDragNode(model.nodes.get("c1")!)).toBe(false);
    expect(canDragNode(model.root)).toBe(false);
    const v = team();
    v.projects[0]!.members.find((x) => x.sessionId === "rel")!.archivedAt = 3;
    expect(canDragNode(buildOrgTree(v, { showArchived: true }).nodes.get("rel")!)).toBe(false);
  });

  it("allows a drop on a valid superior and answers the id to store", () => {
    expect(dropSuperior(model, "rel", "rev")).toBe("rev");
    expect(dropSuperior(model, "sub", "mgr")).toBe("mgr");
    expect(dropSuperior(model, "rel", ASSISTANT_NODE_ID)).toBe("asst");
  });

  it("refuses a drop on itself, on its own report, on a chat, or on its current superior", () => {
    expect(dropSuperior(model, "rev", "rev")).toBeNull();
    expect(dropSuperior(model, "rev", "sub")).toBeNull();
    expect(dropSuperior(model, "rel", "c1")).toBeNull();
    expect(dropSuperior(model, "sub", "rev")).toBeNull();
    expect(dropSuperior(model, "rel", "mgr")).toBeNull();
  });

  it("refuses a drop on another project's node and on anything that does not exist", () => {
    expect(dropSuperior(model, "rel", "mail")).toBeNull();
    expect(dropSuperior(model, "rel", "ghost")).toBeNull();
    expect(dropSuperior(model, "ghost", "rev")).toBeNull();
  });

  it("cannot drop on the Assistant while no Assistant session is set", () => {
    const v = team();
    v.assistant.sessionId = null;
    expect(dropSuperior(buildOrgTree(v), "rel", ASSISTANT_NODE_ID)).toBeNull();
  });
});
