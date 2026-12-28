/**
 * "Open in a window" on a report card's file: the same editor tab as Open, in a floating window
 * beside the cards. A new file goes straight into its window; a tab the user already has is lent to
 * the window and comes back when it closes; at the window cap and on a phone it is the ordinary tab.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act, createElement } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { CardFiles } = await import("../../src/web/components/assistant/cards/card-files");
const { beside } = await import("../../src/web/components/assistant/cards/open-card-file");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { useWindowStore } = await import("../../src/web/components/floating-window/window-store");
const { MAX_WINDOWS } = await import("../../src/web/components/floating-window/window-geometry");
const { DOCK_PANEL_ID, windowIdFromPanelId } = await import("../../src/web/stores/panel-utils");
const { toast } = await import("sonner");
const { TEXT_CONTROL_HEIGHT } = await import("../../src/web/lib/control-size");
type CardFile = import("../../src/shared/card-files").CardFile;
type Panel = import("../../src/web/stores/panel-utils").Panel;

const ID = "a".repeat(32);
const file = (over: Partial<CardFile> = {}): CardFile =>
  ({ id: ID, name: "budget.xlsx", size: 4000, kind: "other", mime: "application/octet-stream", sha256: "0".repeat(64), ...over });

let target: { filePath: string; projectName: string | null };
let view: Mounted | null = null;
const realFetch = globalThis.fetch;
const realIsMobile = usePanelStore.getState().isMobile;
const emptyPanel = (id: string): Panel => ({ id, tabs: [], activeTabId: null, tabHistory: [] });

beforeEach(() => {
  target = { filePath: "plans/budget.xlsx", projectName: "demo" };
  localStorage.setItem("ppm-auth-token", "tok");
  usePanelStore.setState({
    panels: { "panel-A": emptyPanel("panel-A"), [DOCK_PANEL_ID]: emptyPanel(DOCK_PANEL_ID) },
    grid: [["panel-A"]], focusedPanelId: "panel-A", currentProject: "demo",
    projectGrids: {}, projectFocused: {}, dock: { visible: false, height: 30 }, projectDock: {},
  });
  useWindowStore.setState({ windows: {}, restored: true, bounds: { w: 1440, h: 860 } });
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) =>
    (String(input).endsWith("/open") && init?.method === "POST" ? Response.json({ ok: true, data: target }) : new Response("bytes"))) as typeof fetch;
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  globalThis.fetch = realFetch;
  usePanelStore.setState({ isMobile: realIsMobile });
});

const flush = () => act(async () => { for (let i = 0; i < 3; i++) await new Promise((r) => setTimeout(r, 0)); });
const q = <T extends Element>(sel: string) => view!.container.querySelector<T>(sel);
const press = async (sel: string) => { await click(q(sel)); await flush(); };
const show = async (files: CardFile[]) => { view = await mount(createElement(CardFiles, { files })); };
/** Every editor tab, with whether it sits in a window. */
const editors = () => Object.entries(usePanelStore.getState().panels)
  .flatMap(([panelId, p]) => p.tabs.filter((t) => t.type === "editor").map((tab) => ({ tab, inWindow: !!windowIdFromPanelId(panelId) })));
const windows = () => Object.values(useWindowStore.getState().windows);

describe("the window button", () => {
  it("stands beside Open wherever Open is offered, on a desktop only", async () => {
    await show([
      file(),
      file({ id: "b".repeat(32), name: "clip.mp4", kind: "video", mime: "video/mp4" }),
      file({ id: "c".repeat(32), name: "take.wav" }),
      file({ id: "d".repeat(32), name: "build.zip" }),
      file({ id: "e".repeat(32), name: "dump.log", size: 40 * 1024 * 1024 }),
    ]);
    const rows = [...view!.container.querySelectorAll("[data-card-file]")];
    const has = (sel: string) => rows.map((r) => !!r.querySelector(sel));
    expect(has("[data-card-file-open]")).toEqual([true, true, false, false, false]);
    expect(has("[data-card-file-window]")).toEqual(has("[data-card-file-open]"));
    const button = q("[data-card-file-window]")!;
    expect(button.className).toContain("max-md:hidden");
    expect(button.getAttribute("aria-label")).toBe("Open budget.xlsx in a window");
    // A labelled text button by the design rule, not the bare icon that was dropped as unclear.
    expect(button.textContent).toBe("Open in a window");
    expect(button.className).toContain(TEXT_CONTROL_HEIGHT);
  });

  it("opens the file straight in a window, marked as coming from a card", async () => {
    await show([file()]);
    await press("[data-card-file-window]");
    expect(editors().map((e) => e.inWindow)).toEqual([true]);
    const { tab } = editors()[0]!;
    expect([tab.title, tab.projectId]).toEqual(["budget.xlsx", "demo"]);
    expect(tab.metadata).toMatchObject({ filePath: "plans/budget.xlsx", projectName: "demo", fromCard: true });
    expect(windows()).toHaveLength(1);
    expect(windows()[0]!.payload).toMatchObject({ closeTabsOnClose: true });
  });

  it("brings up the window already showing the file, from either button", async () => {
    await show([file()]);
    await press("[data-card-file-window]");
    await press("[data-card-file-window]");
    await press("[data-card-file-open]");
    expect(windows()).toHaveLength(1);
    expect(editors()).toHaveLength(1);
  });

  it("lends a tab already on the grid to the window, and closing the window hands it back", async () => {
    await show([file()]);
    await press("[data-card-file-open]");
    expect(editors().map((e) => e.inWindow)).toEqual([false]);
    const { id } = editors()[0]!.tab;
    await press("[data-card-file-window]");
    expect(editors().map((e) => [e.tab.id, e.inWindow])).toEqual([[id, true]]);
    expect(windows()[0]!.payload?.closeTabsOnClose).toBeUndefined();
    usePanelStore.getState().redockFromWindow(windows()[0]!.id, windows()[0]!.payload?.originPanelId as string);
    expect(editors().map((e) => [e.tab.id, e.inWindow])).toEqual([[id, false]]);
  });

  it("opens the ordinary tab when no more windows fit", async () => {
    for (let i = 0; i < MAX_WINDOWS; i++) useWindowStore.getState().open("os-explorer", {});
    await show([file()]);
    await press("[data-card-file-window]");
    expect(windows()).toHaveLength(MAX_WINDOWS);
    expect(editors().map((e) => e.inWindow)).toEqual([false]);
  });

  it("opens the ordinary tab on a phone", async () => {
    usePanelStore.setState({ isMobile: () => true });
    await show([file()]);
    await press("[data-card-file-window]");
    expect(windows()).toHaveLength(0);
    expect(editors().map((e) => e.inWindow)).toEqual([false]);
  });

  it("downloads PPM's own copy and opens no window for it", async () => {
    target = { filePath: `/home/u/.ppm-rs/uploads/card-files/${ID}/budget.xlsx`, projectName: null };
    const proto = (window as unknown as { HTMLAnchorElement: { prototype: { click(): void } } }).HTMLAnchorElement.prototype;
    const realClick = proto.click;
    const realInfo = toast.info;
    const clicked: string[] = [];
    proto.click = function (this: HTMLAnchorElement) { clicked.push(this.getAttribute("href") ?? ""); };
    toast.info = (() => 0) as unknown as typeof toast.info;
    try {
      await show([file()]);
      await press("[data-card-file-window]");
      expect(clicked).toEqual([`/api/card-files/${ID}?download=1&token=tok`]);
      expect(windows()).toHaveLength(0);
      expect(editors()).toHaveLength(0);
    } finally {
      proto.click = realClick;
      toast.info = realInfo;
    }
  });
});

describe("where the window opens", () => {
  it("left of a floating Assistant window when there is room, so the card stays readable", () => {
    const bounds = { w: 1440, h: 860 };
    expect(beside({ x: 942, y: 16, w: 470, h: 620 }, bounds)).toEqual({ x: 16, y: 16, w: 910, h: 720 });
    // Too little room beside it: the caller cascades instead.
    expect(beside({ x: 400, y: 16, w: 470, h: 620 }, bounds)).toBeNull();
  });
});
