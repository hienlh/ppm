/**
 * Branch Review with several tabs and with uncommitted changes: which tab is opened or focused, what each tab keeps, what it
 * asks the server, and whose ticks are whose.
 */
import { describe, it, expect, afterAll, afterEach } from "bun:test";
import { installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom.tsx";

const memory: Record<string, string> = {};
installGlobal("localStorage", {
  getItem: (key: string) => memory[key] ?? null,
  setItem: (key: string, value: string) => { memory[key] = value; },
  removeItem: (key: string) => { delete memory[key]; },
  clear: () => { for (const k of Object.keys(memory)) delete memory[k]; },
});

/** What the fake server holds. `requests` is every GET it was sent. */
const server = {
  requests: [] as string[],
  rootIsRepo: true,
  repos: [{ path: "/w/app", name: "app", relative: "." }],
  branches: [{ name: "main" }, { name: "feat/x", current: true }] as { name: string; current?: boolean }[],
  /** `old` answers without the field, `refuses` answers false to `uncommitted=1`. */
  mode: "new" as "new" | "old" | "refuses",
  branchesFail: false,
  files: [{ path: "a.ts", status: "M", additions: 1, deletions: 0, binary: false, blob: "1".repeat(40) }],
  /** While set, `branch-diff` answers wait for it. */
  gate: null as Promise<void> | null,
  branchGate: null as Promise<void> | null,
};

installGlobal("fetch", async (input: unknown, init?: { signal?: AbortSignal }) => {
  const url = new URL(String(input), "http://ppm");
  server.requests.push(`${url.pathname}${url.search}`);
  let data: unknown = [];
  if (url.pathname.endsWith("/git/repos")) data = { rootIsRepo: server.rootIsRepo, repos: server.repos };
  else if (url.pathname.endsWith("/git/branches")) {
    await server.branchGate;
    if (server.branchesFail) return new Response(JSON.stringify({ ok: false, error: "git is busy" }), { status: 500 });
    data = server.branches.map((b) => ({ remote: false, current: false, ...b }));
  }
  else if (url.pathname.endsWith("/git/file-full-diff")) await server.gate;
  else if (url.pathname.endsWith("/git/branch-diff")) {
    await server.gate;
    if (init?.signal?.aborted) throw new DOMException("aborted", "AbortError");
    const asked = url.searchParams.get("uncommitted");
    data = {
      base: url.searchParams.get("base"), head: url.searchParams.get("head"), mode: "three-dot",
      mergeBase: "b".repeat(40), headCommit: "c".repeat(40), files: server.files, omitted: 0,
      ...(server.mode === "old" || asked === null ? {} : { uncommitted: asked === "1" && server.mode === "new" }),
    };
  }
  return new Response(JSON.stringify({ ok: true, data }), { headers: { "content-type": "application/json" } });
});
afterAll(uninstallDom);

// Imported after the stubs.
const React = await import("react");
const { act } = React;
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { useGitRepoStore } = await import("../../src/web/stores/git-repo-store");
const { DOCK_PANEL_ID, deriveTabId, windowPanelId } = await import("../../src/web/stores/panel-utils");
const tabs = await import("../../src/web/lib/branch-review-tabs");
const { openBranchReview, openNewComparison } = await import("../../src/web/lib/open-branch-review");
const { openAiBranchReviewTab } = await import("../../src/web/lib/open-ai-tab");
const state = await import("../../src/web/lib/branch-review-state");
const { useBranchComparison } = await import("../../src/web/components/branch-review/use-branch-comparison");
const { useReviewedFiles } = await import("../../src/web/components/branch-review/use-reviewed-files");
const { DiffViewer } = await import("../../src/web/components/editor/diff-viewer");

type Tab = ReturnType<typeof usePanelStore.getState>["panels"][string]["tabs"][number];
let project = 0;
const mounted: Mounted[] = [];

/** A fresh project (discovery is cached per project name) with the given Branch Review tabs, the first one in front. */
function seed(...metadata: Record<string, unknown>[]): { name: string; ids: string[] } {
  const name = `p${++project}`;
  const open: Tab[] = metadata.map((m) => {
    const full = { projectName: name, ...m };
    return { id: deriveTabId("branch-review", full), type: "branch-review", title: "Review branch", projectId: name, closable: true, metadata: full };
  });
  usePanelStore.setState({
    panels: {
      main: { id: "main", tabs: open, activeTabId: open[0]?.id ?? null, tabHistory: open.map((t) => t.id) },
      [DOCK_PANEL_ID]: { id: DOCK_PANEL_ID, tabs: [], activeTabId: null, tabHistory: [] },
    },
    grid: [["main"]],
    focusedPanelId: "main",
    currentProject: name,
  });
  Object.assign(server, { requests: [], rootIsRepo: true, mode: "new", gate: null, branchGate: null, branchesFail: false, repos: [{ path: "/w/app", name: "app", relative: "." }], branches: [{ name: "main" }, { name: "feat/x", current: true }] });
  return { name, ids: open.map((t) => t.id) };
}

const allTabs = () => Object.values(usePanelStore.getState().panels).flatMap((p) => p.tabs);
const tabById = (id: string) => allTabs().find((t) => t.id === id)!;

async function settle(ms = 20): Promise<void> {
  await act(async () => { await new Promise((r) => setTimeout(r, ms)); });
}

/** The tab's data, mounted the way a tab body is: metadata from the store. */
async function open(tabId: string) {
  const seen = {} as { current: ReturnType<typeof useBranchComparison> };
  function Probe() {
    const metadata = usePanelStore((s) => Object.values(s.panels).flatMap((p) => p.tabs).find((t) => t.id === tabId)?.metadata);
    seen.current = useBranchComparison(metadata, tabId);
    return null;
  }
  mounted.push(await mount(<Probe />));
  await settle();
  return seen;
}

const diffRequests = () => server.requests.filter((r) => r.includes("/git/branch-diff"));
const branchRequests = () => server.requests.filter((r) => r.includes("/git/branches"));

afterEach(async () => {
  for (const m of mounted.splice(0)) await m.unmount();
});

describe("tab ids and titles", () => {
  it("keeps the id of a tab saved before and gives each new one its own", () => {
    expect(deriveTabId("branch-review", { projectName: "p" })).toBe("branch-review:p");
    expect(deriveTabId("branch-review", { projectName: "p", reviewId: "abc12345" })).toBe("branch-review:p:abc12345");
    expect(tabs.newReviewId()).toHaveLength(8);
  });

  it("names the pair, and the repository only in a project holding several", () => {
    expect(tabs.branchReviewTitle("main", "feat/x")).toBe("main ← feat/x");
    expect(tabs.branchReviewTitle("main", "feat/x", "services/api")).toBe("main ← feat/x · services/api");
  });

  it("matches a tab by project, repository, base and head", () => {
    const meta = { projectName: "p", base: "main", head: "feat" };
    expect(tabs.showsPair(meta, { projectName: "p", repo: null, base: "main", head: "feat" })).toBe(true);
    expect(tabs.showsPair(meta, { projectName: "p", repo: "/w/api", base: "main", head: "feat" })).toBe(false);
    expect(tabs.showsPair({ projectName: "p" }, { projectName: "p", base: "main", head: "feat" })).toBe(false);
  });
});

describe("opening", () => {
  const url = (name: string) => (suffix: string) => `/api/project/${name}/git${suffix}`;

  it("focuses the tab already showing the default pair, else opens one", async () => {
    const { name, ids } = seed({ base: "main", head: "other", reviewId: "one" });
    await openBranchReview(name, url(name));
    expect(allTabs()).toHaveLength(2);
    const made = allTabs()[1]!;
    expect(made.title).toBe("main ← feat/x");
    expect(made.metadata).toMatchObject({ base: "main", head: "feat/x" });

    usePanelStore.getState().setActiveTab(ids[0]!);
    await openBranchReview(name, url(name));
    expect(allTabs()).toHaveLength(2);
    expect(usePanelStore.getState().panels.main!.activeTabId).toBe(made.id);
  });

  it("goes back to the tab with no pair when there is still none", async () => {
    const { name } = seed();
    server.branches = [{ name: "main", current: true }];
    await openBranchReview(name, url(name));
    await openBranchReview(name, url(name));
    expect(allTabs()).toHaveLength(1);
  });

  it("copies a comparison into a second tab, without the AI's marker", () => {
    const { name, ids } = seed({ base: "main", head: "feat/x", uncommitted: true, aiOpenAt: 5, reviewId: "one" });
    openNewComparison(tabById(ids[0]!).metadata!, "main ← feat/x");
    expect(allTabs()).toHaveLength(2);
    const copy = allTabs()[1]!;
    expect(copy.id).not.toBe(ids[0]);
    expect(copy.metadata).toMatchObject({ projectName: name, base: "main", head: "feat/x", uncommitted: true });
    expect(copy.metadata!.aiOpenAt).toBeUndefined();
  });

  it("never repoints another comparison when the AI asks for a different pair", () => {
    const { name, ids } = seed({ base: "main", head: "feat/x", uncommitted: true, reviewId: "one" });
    const chat = { projectName: name, sessionId: "s", tabId: undefined } as unknown as Parameters<typeof openAiBranchReviewTab>[1];
    openAiBranchReviewTab({ projectName: name, repo: null as unknown as undefined, base: "main", head: "other" }, chat);
    expect(tabById(ids[0]!).metadata).toMatchObject({ head: "feat/x" });
    expect(allTabs()).toHaveLength(2);

    openAiBranchReviewTab({ projectName: name, repo: undefined, base: "main", head: "feat/x" }, chat);
    expect(allTabs()).toHaveLength(2);
    expect(tabById(ids[0]!).metadata).toMatchObject({ uncommitted: true });
    expect(tabById(ids[0]!).metadata!.aiOpenAt).toBeNumber();
  });
});

describe("a tab's own comparison", () => {
  it("offers the box only for the checked-out branch and sends the choice", async () => {
    const { ids } = seed({ base: "main", head: "feat/x", reviewId: "a" });
    const tab = await open(ids[0]!);
    expect(tab.current.offersUncommitted).toBe(true);
    expect(diffRequests().at(-1)).toContain("uncommitted=0");
    await act(async () => tab.current.setIncludeUncommitted(true));
    await settle();
    expect(diffRequests().at(-1)).toContain("uncommitted=1");
    expect(tabById(ids[0]!).metadata!.uncommitted).toBe(true);
    await act(async () => tab.current.setIncludeUncommitted(false));
    await settle();
    expect("uncommitted" in tabById(ids[0]!).metadata!).toBe(false);
  });

  it("sends today's request for a branch that is not checked out", async () => {
    const { ids } = seed({ base: "feat/x", head: "main", uncommitted: true, reviewId: "a" });
    const tab = await open(ids[0]!);
    expect(tab.current.offersUncommitted).toBe(false);
    expect(diffRequests().every((r) => !r.includes("uncommitted"))).toBe(true);
  });

  it("offers no box to a server that does not answer the field", async () => {
    const { ids } = seed({ base: "main", head: "feat/x", uncommitted: true, reviewId: "a" });
    server.mode = "old";
    const tab = await open(ids[0]!);
    expect(tab.current.offersUncommitted).toBe(false);
    expect(tab.current.diff?.uncommitted).toBeUndefined();
    expect(branchRequests()).toHaveLength(1);
  });

  it("follows a no from the server: reads the branches once more, and does not loop", async () => {
    const { ids } = seed({ base: "main", head: "feat/x", uncommitted: true, reviewId: "a" });
    server.mode = "refuses";
    const tab = await open(ids[0]!);
    await settle(50);
    expect(tab.current.diff?.uncommitted).toBe(false);
    expect(branchRequests()).toHaveLength(2);
    expect(diffRequests()).toHaveLength(1);
  });

  it("keeps each tab's pair and repository apart, and leaves Source Control's choice alone", async () => {
    const { name, ids } = seed({ repo: "/w/api", base: "main", head: "feat/x", reviewId: "a" }, { repo: "/w/web", base: "main", head: "feat/x", reviewId: "b" });
    server.rootIsRepo = false;
    server.repos = [{ path: "/w/api", name: "api", relative: "api" }, { path: "/w/web", name: "web", relative: "web" }];
    const first = await open(ids[0]!);
    expect(first.current.repo?.path).toBe("/w/api");
    expect(tabById(ids[0]!).title).toBe("main ← feat/x · api");
    await act(async () => first.current.chooseRepo("/w/web"));
    await settle();
    expect(tabById(ids[0]!).metadata!.repo).toBe("/w/web");
    expect(tabById(ids[1]!).metadata).toMatchObject({ repo: "/w/web", base: "main", head: "feat/x" });
    expect(useGitRepoStore.getState().chosen[name]).toBeUndefined();
  });

  it("asks, and writes nothing, when the tab's repository is gone", async () => {
    const { ids } = seed({ repo: "/w/gone", base: "main", head: "feat/x", reviewId: "a" });
    server.rootIsRepo = false;
    server.repos = [{ path: "/w/api", name: "api", relative: "api" }];
    const tab = await open(ids[0]!);
    expect(tab.current.repoMissing).toBe(true);
    expect(diffRequests()).toHaveLength(0);
    expect(tabById(ids[0]!).metadata!.repo).toBe("/w/gone");
  });

  it("pins the default pair on a tab saved before, only once it is looked at", async () => {
    const { ids } = seed({ base: "main", head: "feat/x", reviewId: "front" }, {});
    await open(ids[1]!);
    expect(tabById(ids[1]!).metadata!.base).toBeUndefined();
    await act(async () => usePanelStore.getState().setActiveTab(ids[1]!));
    await settle();
    expect(tabById(ids[1]!).metadata).toMatchObject({ base: "main", head: "feat/x" });
    expect(tabById(ids[1]!).title).toBe("main ← feat/x");
    expect(tabById(ids[1]!).id).toBe(ids[1]!);
  });

  it("restores a tab in a floating window from its metadata", async () => {
    const { ids } = seed({ base: "main", head: "feat/x", uncommitted: true, reviewId: "a" });
    const panel = usePanelStore.getState().panels.main!;
    const id = windowPanelId("w1");
    await act(async () => usePanelStore.setState((s) => ({
      panels: { ...s.panels, main: { ...panel, tabs: [], activeTabId: null }, [id]: { ...panel, id } },
    })));
    const tab = await open(ids[0]!);
    expect(tab.current).toMatchObject({ base: "main", head: "feat/x", includeUncommitted: true });
    expect(tab.current.diff?.uncommitted).toBe(true);
  });

  it("reads again after a change, only with the box on, without joining an older read", async () => {
    const { name, ids } = seed({ base: "main", head: "feat/x", reviewId: "a" });
    const tab = await open(ids[0]!);
    const changed = () => window.dispatchEvent(new CustomEvent("file:changed", { detail: { projectName: name } }));
    changed();
    await settle(700);
    expect(diffRequests()).toHaveLength(1);

    await act(async () => tab.current.setIncludeUncommitted(true));
    await settle();
    let release = () => {};
    server.gate = new Promise<void>((r) => { release = r; });
    await act(async () => tab.current.reload());
    await act(async () => tab.current.reload());
    // Two identical requests are out: the second was sent, not handed the first one's answer.
    expect(diffRequests()).toHaveLength(4);
    server.gate = null;
    release();
    await settle();
    changed();
    await settle(700);
    expect(diffRequests()).toHaveLength(5);
  });
});

describe("a working file's content", () => {
  it("is asked for again while an older identical request is still out", async () => {
    const { name } = seed();
    let release = () => {};
    server.gate = new Promise<void>((r) => { release = r; });
    const viewer = <DiffViewer metadata={{ filePath: "a.ts", projectName: name, ref1: "b".repeat(40), fresh: true }} />;
    mounted.push(await mount(viewer));
    await settle();
    mounted.push(await mount(viewer));
    await settle();
    expect(server.requests.filter((r) => r.includes("/git/file-full-diff"))).toHaveLength(2);
    // Before the answers: an editor has nothing to draw on here.
    for (const m of mounted.splice(0)) await m.unmount();
    server.gate = null;
    release();
    await settle();
  });
});

describe("ticks while the branches cannot be read", () => {
  it("keeps the tick of a file the committed list does not have", async () => {
    const { name, ids } = seed({ base: "main", head: "feat/x", reviewId: "a" });
    const key = state.reviewKey(name, "main", "feat/x");
    state.saveReviewed(key, { "untracked.ts": "2" });
    server.branchesFail = true;
    function Probe() {
      const metadata = usePanelStore((s) => s.panels.main?.tabs.find((t) => t.id === ids[0])?.metadata);
      const { base, head, diff, pruneBy } = useBranchComparison(metadata, ids[0]);
      useReviewedFiles({ projectName: name, base, head, repoRelative: undefined, pruneBy });
      return <span>{diff ? diff.files.length : "none"}</span>;
    }
    const probe = await mount(<Probe />);
    mounted.push(probe);
    await settle(50);
    expect(probe.container.textContent).toBe("1");
    expect(state.loadReviewed(key)).toEqual({ "untracked.ts": "2" });
  });
});

describe("a tab in the dock", () => {
  function dock() {
    const made = seed({ base: "main", head: "feat/x", reviewId: "a" });
    usePanelStore.setState((s) => ({
      panels: {
        ...s.panels,
        main: { ...s.panels.main!, tabs: [], activeTabId: null, tabHistory: [] },
        [DOCK_PANEL_ID]: { ...s.panels.main!, id: DOCK_PANEL_ID },
      },
      dock: { ...s.dock, visible: true },
    }));
    return made;
  }

  it("follows changes while the dock is shown", async () => {
    const { name, ids } = dock();
    usePanelStore.setState((s) => ({ panels: { ...s.panels, [DOCK_PANEL_ID]: { ...s.panels[DOCK_PANEL_ID]!, tabs: s.panels[DOCK_PANEL_ID]!.tabs.map((t) => ({ ...t, metadata: { ...t.metadata, uncommitted: true } })) } } }));
    await open(ids[0]!);
    expect(tabById(ids[0]!).title).toBe("main ← feat/x");
    window.dispatchEvent(new CustomEvent("file:changed", { detail: { projectName: name } }));
    await settle(700);
    expect(diffRequests()).toHaveLength(2);
  });

  it("is the tab “Review branch…” goes back to, and shows the dock", async () => {
    const { name, ids } = dock();
    usePanelStore.setState((s) => ({ dock: { ...s.dock, visible: false } }));
    await openBranchReview(name, (suffix) => `/api/project/${name}/git${suffix}`);
    expect(allTabs()).toHaveLength(1);
    expect(usePanelStore.getState().panels[DOCK_PANEL_ID]!.activeTabId).toBe(ids[0]!);
    expect(usePanelStore.getState().dock.visible).toBe(true);
  });
});

describe("switching project while the branches are read", () => {
  it("opens nothing", async () => {
    const { name } = seed();
    let release = () => {};
    server.branchGate = new Promise<void>((r) => { release = r; });
    const opening = openBranchReview(name, (suffix) => `/api/project/${name}/git${suffix}`);
    usePanelStore.setState({ currentProject: "elsewhere" });
    server.branchGate = null;
    release();
    await opening;
    expect(allTabs()).toHaveLength(0);
  });
});

describe("ticks", () => {
  const file = (path: string, blob = "1") => ({ path, blob, status: "M", additions: 1, deletions: 0, binary: false }) as never;

  async function ticks(comparison: Parameters<typeof useReviewedFiles>[0]) {
    const seen = {} as { current: ReturnType<typeof useReviewedFiles> };
    function Probe() {
      seen.current = useReviewedFiles(comparison);
      return null;
    }
    mounted.push(await mount(<Probe />));
    return seen;
  }

  const pair = { projectName: "t", base: "main", head: "feat", repoRelative: undefined, pruneBy: null };

  it("two tabs on one comparison see and keep each other's ticks", async () => {
    const one = await ticks(pair);
    const two = await ticks(pair);
    await act(async () => one.current.toggle(file("a")));
    await act(async () => two.current.toggle(file("b")));
    expect(one.current.reviewed).toEqual({ a: "1", b: "1" });
    // Clearing the listed files leaves a tick on a file this list does not have.
    await act(async () => one.current.markAll([file("a")], false));
    expect(two.current.reviewed).toEqual({ b: "1" });
  });

  it("keeps two repositories' ticks apart, reading the old record once", async () => {
    state.saveReviewed(state.reviewKey("c", "main", "feat"), { a: "1" });
    const api = await ticks({ ...pair, projectName: "c", repoRelative: "api" });
    expect(api.current.reviewed).toEqual({ a: "1" });
    await act(async () => api.current.toggle(file("a")));
    expect(api.current.reviewed).toEqual({});
    const web = await ticks({ ...pair, projectName: "c", repoRelative: "web" });
    expect(web.current.reviewed).toEqual({ a: "1" });
  });

  it("forgets a file that left the list only when given the list to prune by", async () => {
    const key = state.reviewKey("d", "main", "feat");
    state.saveReviewed(key, { a: "1", untracked: "2" });
    await ticks({ ...pair, projectName: "d" });
    expect(state.loadReviewed(key)).toEqual({ a: "1", untracked: "2" });
    await ticks({ ...pair, projectName: "d", pruneBy: [file("a")] });
    expect(state.loadReviewed(key)).toEqual({ a: "1" });
  });
});

describe("automatic reads", () => {
  it("has one in flight and one waiting, however many changes arrive", async () => {
    let reads = 0;
    let release = () => {};
    const reloader = tabs.createReloader(() => {
      reads++;
      return new Promise<void>((r) => { release = r; });
    }, 5);
    for (let i = 0; i < 10; i++) reloader.poke();
    await new Promise((r) => setTimeout(r, 30));
    expect(reads).toBe(1);
    for (let i = 0; i < 10; i++) reloader.poke();
    release();
    await new Promise((r) => setTimeout(r, 80));
    expect(reads).toBe(2);
    release();
    reloader.dispose();
  });
});
