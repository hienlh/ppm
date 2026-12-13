/**
 * The agent chart's vertical tree and the agent/chat split (ppm/279): when it is drawn vertically,
 * what a manager row counts, and how a manager's chats are listed (in use first, older folded,
 * "Keep as agent" on each).
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";
import type { OrgChildChat, OrgView } from "../../src/shared/org";

installDom();
afterAll(uninstallDom);
const { buildOrgTree, countTree, splitChats, nodeCountsText, chatsPillText } = await import("../../src/web/lib/org/org-tree");
const { isCrowded, resolveOrgLayout, defaultExpanded } = await import("../../src/web/lib/org/org-layout");
const { OrgTreeOutline } = await import("../../src/web/components/org-chart/org-tree-outline");

const info = (sessionId: string, chatTitle: string, state: "idle" | "working" | "needs" = "idle", schedules = 0) =>
  ({ sessionId, providerId: "claude", chatTitle, state, schedules, currentTask: null });
const member = (sessionId: string, title: string, superior: string) => ({
  ...info(sessionId, title), title, icon: "bot" as const, projectName: "ppm", superiorSessionId: superior, departmentId: null,
  createdByKind: "user", createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null,
  reportsTo: { kind: "manager" as const, sessionId: superior },
});
const chat = (id: string, title: string, parent: string, inUse: boolean, state: "idle" | "working" | "needs" = "idle", schedules = 0): OrgChildChat =>
  ({ ...info(id, title, state, schedules), parentSessionId: parent, inUse, lastActiveAt: inUse ? Date.now() : Date.now() - 30 * 86400000 });
const project = (name: string, manager: string, extra: Partial<OrgView["projects"][number]> = {}): OrgView["projects"][number] => ({
  name, path: `/p/${name}`, manager: info(manager, `QL ${name}`), departments: [], members: [], children: [], childCounts: {}, ...extra,
});

/** The case from the screenshot: five managers under the Assistant, Nxsys with no agents and many chats, ppm with two agents. */
const VIEW = {
  enabled: true,
  assistant: { sessionId: "asst" },
  projects: [
    project("ppm", "m-ppm", { members: [member("a-test", "Rust tester", "m-ppm") as never, member("a-rel", "Release", "m-ppm") as never] }),
    project("Nxsys", "m-nx", {
      children: [chat("c-slack", "QL Slack", "m-nx", true, "working", 2), chat("c-mail", "QL Mail", "m-nx", true, "idle", 1), chat("c-old1", "Old 1", "m-nx", false), chat("c-old2", "Old 2", "m-nx", false)],
      childCounts: { "m-nx": 286 }, activeChildCounts: { "m-nx": 2 },
    }),
    project("Personal", "m-per"),
    project("trading", "m-tr"),
    project("affiliate", "m-af"),
  ],
} as unknown as OrgView;

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

it("goes vertical by itself once five managers sit side by side, and a phone is always vertical unless it asks for levels", () => {
  const model = buildOrgTree(VIEW);
  expect(isCrowded(model)).toBe(true);
  expect(resolveOrgLayout("auto", model, false)).toBe("vertical");
  expect(resolveOrgLayout("horizontal", model, false)).toBe("horizontal");
  const small = buildOrgTree({ ...VIEW, projects: VIEW.projects.slice(0, 2) });
  expect(isCrowded(small)).toBe(false);
  expect(resolveOrgLayout("auto", small, false)).toBe("horizontal");
  expect(resolveOrgLayout("auto", small, true)).toBe("vertical");
  expect(resolveOrgLayout("horizontal", small, true)).toBe("levels");
});

it("counts agents apart from chats, and only the chats in use", () => {
  const model = buildOrgTree(VIEW);
  const nx = model.nodes.get("m-nx")!;
  expect(nodeCountsText(nx)).toBe("0 agents · 2 chats");
  expect(nodeCountsText(model.nodes.get("m-ppm")!)).toBe("2 agents · 0 chats");
  expect(nodeCountsText(model.root)).toBeNull();
  // An agent with no agents under it and no chat in use says nothing rather than "0 agents · 0 chats".
  expect(nodeCountsText(model.nodes.get("a-test")!)).toBeNull();
  expect(nodeCountsText(model.nodes.get("m-tr")!)).toBeNull();
  expect(chatsPillText(nx)).toBe("2 chats in use");
  const split = splitChats(nx);
  expect(split.inUse.map((c) => c.id)).toEqual(["c-slack", "c-mail"]);
  expect(split.older.map((c) => c.id)).toEqual(["c-old1", "c-old2"]);
  expect(split.total).toBe(286);
  expect(split.notListed).toBe(282);
  expect(countTree(model)).toMatchObject({ managers: 5, agents: 2, members: 7, chatsInUse: 2 });
});

it("an older server's chats count as in use when busy or scheduled", () => {
  const old = JSON.parse(JSON.stringify(VIEW)) as OrgView;
  for (const c of old.projects[1].children) { delete c.inUse; delete c.lastActiveAt; }
  delete old.projects[1].activeChildCounts;
  const nx = buildOrgTree(old).nodes.get("m-nx")!;
  expect(nx.activeChats).toBe(2);
  expect(splitChats(nx).inUse.map((c) => c.id)).toEqual(["c-slack", "c-mail"]);
});

it("draws the Agents section before the Chats section, folds the older chats, and offers Keep as agent", async () => {
  const model = buildOrgTree(VIEW);
  const expanded = new Set([...defaultExpanded(model), "m-nx"]);
  const dialogs: unknown[] = [];
  view = await mount(
    <OrgTreeOutline model={model} expanded={expanded} onToggleExpanded={() => {}} selectedId={null} onSelect={() => {}} onDialog={(d) => dialogs.push(d)} />,
  );
  const c = view.container;
  // ppm opens by default (it has agents); Nxsys was opened here.
  expect(c.querySelector('[data-org-row="a-test"]')).not.toBeNull();
  const nxKids = c.querySelector('[data-org-children="m-nx"]')!;
  const sections = [...nxKids.querySelectorAll("[data-org-section]")].map((s) => s.textContent);
  expect(sections).toEqual(["Agents · 0", "Chats · 2 in use"]);
  expect(nxKids.querySelector('[data-org-no-agents="m-nx"]')).not.toBeNull();
  // In use listed, older folded behind one line.
  expect(nxKids.querySelector('[data-org-row="c-slack"]')).not.toBeNull();
  expect(nxKids.querySelector('[data-org-row="c-old1"]')).toBeNull();
  expect(nxKids.querySelector('[data-org-older="m-nx"]')!.textContent).toContain("+284 older chats");
  // The row counts agents and chats in use apart.
  expect(c.querySelector('[data-org-counts="m-nx"]')!.textContent).toBe("0 agents · 2 chats");
  // Keep as agent opens the add form for that chat under the manager that opened it.
  await click(nxKids.querySelector('[data-org-row="c-slack"] [data-org-action="keep-as-agent"]'));
  expect(dialogs).toEqual([{ kind: "add", project: "Nxsys", sessionId: "c-slack", superiorSessionId: "m-nx", title: "QL Slack", providerId: "claude" }]);
  // Show all opens the older ones and says how many are not listed.
  await click(nxKids.querySelector('[data-org-action="show-all-chats"]'));
  expect(nxKids.querySelector('[data-org-row="c-old1"]')).not.toBeNull();
  expect(nxKids.querySelector('[data-org-older="m-nx"]')!.textContent).toContain("286 chats in all · 282 not listed here");
});

it("leaves a node without agents or chats nothing to unfold", async () => {
  const model = buildOrgTree(VIEW);
  view = await mount(
    <OrgTreeOutline model={model} expanded={defaultExpanded(model)} onToggleExpanded={() => {}} selectedId={null} onSelect={() => {}} onDialog={() => {}} />,
  );
  expect(view.container.querySelector('[data-org-toggle-row="m-tr"]')).toBeNull();
  expect(view.container.querySelector('[data-org-counts="m-tr"]')).toBeNull();
  expect(view.container.querySelector('[data-org-counts="a-test"]')).toBeNull();
  expect(view.container.querySelector('[data-org-counts="m-ppm"]')!.textContent).toBe("2 agents · 0 chats");
  expect(view.container.querySelector('[data-org-toggle-row="m-nx"]')).not.toBeNull();
});
