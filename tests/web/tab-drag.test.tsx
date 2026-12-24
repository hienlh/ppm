/**
 * Dragging tabs along the bar (ppm/240): the drop line follows the pointer, and the tab lands where
 * the line is. happy-dom has no layout, so each tab is given a box: 100px wide, 41px rows.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
// The bar watches its own children for the scroll arrows; happy-dom's globals here have no observer.
installGlobal("MutationObserver", class { observe() {} disconnect() {} });
afterAll(uninstallDom);
const { act } = await import("react");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { useProjectStore } = await import("../../src/web/stores/project-store");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { TabBar } = await import("../../src/web/components/layout/tab-bar");

const before = {
  panels: usePanelStore.getState(),
  project: useProjectStore.getState().activeProject,
  tabWrap: useSettingsStore.getState().tabWrap,
  minimal: useSettingsStore.getState().minimalMode,
};

const tab = (id: string, extra: Record<string, unknown> = {}) =>
  ({ id, type: "editor" as const, title: id, projectId: "p", closable: true, metadata: { filePath: id }, ...extra });
const pin = (id: string) => tab(id, { pinned: true });

let views: Mounted[] = [];

function setPanels(left: ReturnType<typeof tab>[], right: ReturnType<typeof tab>[] = [tab("x")]) {
  usePanelStore.setState({
    currentProject: "p", focusedPanelId: "left", grid: [["left", "right"]], lastFocusedChatProviders: {},
    panels: {
      left: { id: "left", activeTabId: left[0]!.id, tabHistory: [left[0]!.id], tabs: left },
      right: { id: "right", activeTabId: right[0]!.id, tabHistory: [right[0]!.id], tabs: right },
    },
  } as never);
}

const order = (panel = "left") => usePanelStore.getState().panels[panel]!.tabs.map((t) => t.id);

/** Mounts a bar and lays its tabs out `perRow` to a row. */
async function bar(panelId = "left", perRow = 99) {
  const view = await mount(<TabBar panelId={panelId} />);
  views.push(view);
  const root = view.container.querySelector<HTMLElement>(`[data-tab-id]`)!.closest<HTMLElement>("div.relative.border-b")!;
  const layout = () => {
    view.container.querySelectorAll<HTMLElement>("[data-tab-id]").forEach((el, i) => {
      const left = (i % perRow) * 100;
      const top = Math.floor(i / perRow) * 41;
      el.getBoundingClientRect = () => ({ left, right: left + 100, top, bottom: top + 41, width: 100, height: 41, x: left, y: top }) as DOMRect;
    });
  };
  layout();
  const el = (id: string) => view.container.querySelector<HTMLElement>(`[data-tab-id="${id}"]`)!;
  return { view, root, el, layout };
}

function transfer() {
  const data = new Map<string, string>();
  return {
    setData: (k: string, v: string) => void data.set(k, v),
    getData: (k: string) => data.get(k) ?? "",
    get types() { return [...data.keys()]; },
    effectAllowed: "", dropEffect: "",
  };
}
type Transfer = ReturnType<typeof transfer>;

async function fire(target: Element, type: string, dt: Transfer, x = 0, y = 20, extra: Record<string, unknown> = {}) {
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperties(event, Object.fromEntries(
    Object.entries({ clientX: x, clientY: y, dataTransfer: dt, ...extra }).map(([k, value]) => [k, { value }]),
  ));
  await act(async () => { target.dispatchEvent(event); });
}

/** Starts dragging a tab and lets the hook's animation frame run. */
async function drag(source: HTMLElement): Promise<Transfer> {
  const dt = transfer();
  await fire(source, "dragstart", dt);
  await act(async () => { await new Promise((r) => requestAnimationFrame(() => r(null))); });
  return dt;
}

/** Where the drop line is drawn, as `side:tabId`; null when there is none. */
function line(view: Mounted): string | null {
  const marks = view.container.querySelectorAll<HTMLElement>("[data-tab-drop-line]");
  expect(marks.length).toBeLessThan(2);
  const mark = marks[0];
  if (!mark) return null;
  return `${mark.dataset.tabDropLine}:${mark.parentElement!.querySelector<HTMLElement>("[data-tab-id]")!.dataset.tabId}`;
}

beforeEach(() => {
  useProjectStore.setState({ activeProject: { name: "p", path: "/p" } } as never);
  useSettingsStore.setState({ tabWrap: false, minimalMode: false });
});
afterEach(async () => {
  for (const view of views) await view.unmount();
  views = [];
  usePanelStore.setState(before.panels, true);
  useProjectStore.setState({ activeProject: before.project });
  useSettingsStore.setState({ tabWrap: before.tabWrap, minimalMode: before.minimal });
});

describe("the drop line follows the pointer", () => {
  it("moves from one side of a tab to the other while the pointer stays on it", async () => {
    setPanels([tab("a"), tab("b"), tab("c"), tab("d")]);
    const { view, el } = await bar();
    const dt = await drag(el("a"));
    await fire(el("c"), "dragover", dt, 220);
    expect(line(view)).toBe("before:c");
    await fire(el("c"), "dragover", dt, 280);
    expect(line(view)).toBe("before:d");
  });

  it("shows nothing on the dragged tab's own place", async () => {
    setPanels([tab("a"), tab("b"), tab("c")]);
    const { view, el } = await bar();
    const dt = await drag(el("b"));
    for (const x of [90, 120, 180, 210]) {
      await fire(el("b"), "dragover", dt, x);
      expect(line(view)).toBeNull();
    }
    await fire(el("b"), "drop", dt, 120);
    expect(order()).toEqual(["a", "b", "c"]);
  });

  it("goes away when the pointer leaves the bar and when the drag is cancelled", async () => {
    setPanels([tab("a"), tab("b"), tab("c")]);
    const { view, root, el } = await bar();
    const dt = await drag(el("a"));
    await fire(el("c"), "dragover", dt, 280);
    expect(line(view)).toBe("after:c");
    await fire(root, "dragleave", dt, 280, 200, { relatedTarget: document.body });
    expect(line(view)).toBeNull();
    await fire(el("c"), "dragover", dt, 280);
    await fire(el("a"), "dragend", dt);
    expect(line(view)).toBeNull();
  });

  it("dims the dragged tab until the drag ends", async () => {
    setPanels([tab("a"), tab("b")]);
    const { el } = await bar();
    const dt = await drag(el("a"));
    expect(el("a").parentElement!.className).toContain("opacity-40");
    expect(el("b").parentElement!.className).not.toContain("opacity-40");
    await fire(el("a"), "dragend", dt);
    expect(el("a").parentElement!.className).not.toContain("opacity-40");
  });
});

describe("the tab lands where the line is", () => {
  const cases: [string, string, number, string[]][] = [
    ["right, onto a left half", "a", 220, ["b", "a", "c", "d"]],
    ["right, onto a right half", "a", 280, ["b", "c", "a", "d"]],
    ["left, onto a left half", "d", 120, ["a", "d", "b", "c"]],
    ["left, onto the neighbour's left half", "c", 120, ["a", "c", "b", "d"]],
    ["right, onto the neighbour's right half", "b", 280, ["a", "c", "b", "d"]],
    ["to empty space after the last tab", "a", 900, ["b", "c", "d", "a"]],
    ["to the start", "d", 5, ["d", "a", "b", "c"]],
  ];
  for (const [name, id, x, want] of cases) {
    it(name, async () => {
      setPanels([tab("a"), tab("b"), tab("c"), tab("d")]);
      const { root, el } = await bar();
      const dt = await drag(el(id));
      const target = ["a", "b", "c", "d"][Math.floor(x / 100)];
      await fire(target ? el(target) : root, "dragover", dt, x);
      await fire(target ? el(target) : root, "drop", dt, x);
      expect(order()).toEqual(want);
    });
  }

  it("uses the pointer's last place, not the last tab it passed over", async () => {
    setPanels([tab("a"), tab("b"), tab("c")]);
    const { view, root, el } = await bar();
    const dt = await drag(el("a"));
    await fire(el("b"), "dragover", dt, 120);
    await fire(root, "dragover", dt, 700);
    expect(line(view)).toBe("after:c");
    await fire(root, "drop", dt, 700);
    expect(order()).toEqual(["b", "c", "a"]);
  });
});

describe("wrapped rows", () => {
  // Two tabs to a row: [a b] [c d] [e]
  const five = () => [tab("a"), tab("b"), tab("c"), tab("d"), tab("e")];
  beforeEach(() => useSettingsStore.setState({ tabWrap: true }));

  const cases: [string, string, number, number, string, string[]][] = [
    ["the end of a row", "a", 650, 20, "after:b", ["b", "a", "c", "d", "e"]],
    ["the start of the next row", "e", 10, 60, "before:c", ["a", "b", "e", "c", "d"]],
    ["down a row", "a", 180, 60, "after:d", ["b", "c", "d", "a", "e"]],
    ["up a row", "d", 10, 20, "before:a", ["d", "a", "b", "c", "e"]],
    ["after the last tab of the last row", "a", 600, 100, "after:e", ["b", "c", "d", "e", "a"]],
    ["below every row", "a", 10, 400, "before:e", ["b", "c", "d", "a", "e"]],
  ];
  for (const [name, id, x, y, mark, want] of cases) {
    it(name, async () => {
      setPanels(five());
      const { view, root, el } = await bar("left", 2);
      const dt = await drag(el(id));
      await fire(root, "dragover", dt, x, y);
      expect(line(view)).toBe(mark);
      await fire(root, "drop", dt, x, y);
      expect(order()).toEqual(want);
    });
  }
});

describe("the pinned edge", () => {
  const mixed = () => [pin("p"), pin("q"), tab("a"), tab("b")];

  it("holds the line at the edge for a tab that is not pinned", async () => {
    setPanels(mixed());
    const { view, el } = await bar();
    const dt = await drag(el("b"));
    await fire(el("p"), "dragover", dt, 10);
    expect(line(view)).toBe("before:a");
    await fire(el("p"), "drop", dt, 10);
    expect(order()).toEqual(["p", "q", "b", "a"]);
  });

  it("holds the line at the edge for a pinned tab", async () => {
    setPanels(mixed());
    const { view, el } = await bar();
    const dt = await drag(el("p"));
    await fire(el("b"), "dragover", dt, 380);
    expect(line(view)).toBe("after:q");
    await fire(el("b"), "drop", dt, 380);
    expect(order()).toEqual(["q", "p", "a", "b"]);
  });

  it("shows no line when the edge is where the tab already is", async () => {
    setPanels(mixed());
    const { view, el } = await bar();
    const dt = await drag(el("a"));
    await fire(el("p"), "dragover", dt, 10);
    expect(line(view)).toBeNull();
  });
});

describe("between panels", () => {
  it("drops into the other bar at the line, keeping its pins first", async () => {
    setPanels([tab("a"), tab("b")], [pin("p"), tab("x"), tab("y")]);
    const left = await bar("left");
    const right = await bar("right");
    const dt = await drag(left.el("a"));
    await fire(right.el("p"), "dragover", dt, 10);
    expect(line(right.view)).toBe("before:x");
    expect(line(left.view)).toBeNull();
    await fire(right.el("x"), "dragover", dt, 180);
    await fire(right.el("x"), "drop", dt, 180);
    expect(order("right")).toEqual(["p", "x", "a", "y"]);
    expect(order()).toEqual(["b"]);
  });

  it("counts places among the tabs on screen when the panel holds another project's", async () => {
    setPanels([tab("other", { projectId: "q", metadata: { projectName: "q" } }), tab("a"), tab("b"), tab("c")]);
    const { el } = await bar();
    const dt = await drag(el("c"));
    await fire(el("a"), "dragover", dt, 80);
    await fire(el("a"), "drop", dt, 80);
    expect(order()).toEqual(["other", "a", "c", "b"]);
  });
});

describe("touch", () => {
  it("reorders along the bar with the same places", async () => {
    setPanels([tab("a"), tab("b"), tab("c"), tab("d")]);
    const { view, el } = await bar();
    const elementFromPoint = document.elementFromPoint;
    document.elementFromPoint = () => el("c");
    try {
      const touch = (x: number) => [{ clientX: x, clientY: 20 }];
      await fire(el("a"), "touchstart", transfer(), 0, 0, { touches: touch(50) });
      await act(async () => { await new Promise((r) => setTimeout(r, 260)); });
      await fire(el("a"), "touchmove", transfer(), 0, 0, { touches: touch(220) });
      expect(line(view)).toBe("before:c");
      await fire(el("a"), "touchend", transfer(), 0, 0, { touches: [], changedTouches: touch(220) });
      expect(order()).toEqual(["b", "a", "c", "d"]);
      expect(line(view)).toBeNull();
    } finally {
      document.elementFromPoint = elementFromPoint;
    }
  });

  it("leaves no timer or ghost behind when a second finger starts another drag", async () => {
    setPanels([tab("a"), tab("b")]);
    const { el } = await bar();
    const { setInterval: realSet, clearInterval: realClear } = globalThis;
    const running = new Set<unknown>();
    globalThis.setInterval = ((fn: () => void, ms?: number) => { const id = realSet(fn, ms); running.add(id); return id; }) as typeof setInterval;
    globalThis.clearInterval = ((id: Parameters<typeof clearInterval>[0]) => { running.delete(id); realClear(id); }) as typeof clearInterval;
    try {
      for (const id of ["a", "b"]) {
        await fire(el(id), "touchstart", transfer(), 0, 0, { touches: [{ clientX: 50, clientY: 20 }] });
        await act(async () => { await new Promise((r) => setTimeout(r, 260)); });
      }
      expect(document.querySelectorAll("#touch-drag-ghost").length).toBe(1);
      await fire(el("a"), "touchcancel", transfer(), 0, 0, { touches: [] });
      expect(running.size).toBe(0);
      expect(document.querySelectorAll("#touch-drag-ghost").length).toBe(0);
    } finally {
      for (const id of running) realClear(id as Parameters<typeof clearInterval>[0]);
      globalThis.setInterval = realSet;
      globalThis.clearInterval = realClear;
    }
  });
});
