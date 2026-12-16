/**
 * The files on a report card: each row shows name, size, its view button (Read, Play, View, Open)
 * and Download, plus on a desktop a button that opens the view in a floating window; a small
 * picture shows a thumbnail. The view is an ordinary editor tab with the path the server picks
 * (`POST /api/card-files/<id>/open`): the project file, or PPM's copy by its absolute path — the
 * same tab a Telegram card's `/card-file/<id>` link opens. Buttons take the standard sizes with no
 * invisible press area.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, mock } from "bun:test";
import { createElement } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "./helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { CardFiles } = await import("../../src/web/components/assistant/cards/card-files");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { useProjectStore } = await import("../../src/web/stores/project-store");
const { toast } = await import("sonner");
const { useWindowStore } = await import("../../src/web/components/floating-window/window-store");
const { DOCK_PANEL_ID } = await import("../../src/web/stores/panel-utils");
const { parseUrlState } = await import("../../src/web/hooks/use-url-sync");
const { act } = await import("react");
type CardFile = import("../../src/shared/card-files").CardFile;
type Panel = import("../../src/web/stores/panel-utils").Panel;

const ID = "a".repeat(32);
const file = (over: Partial<CardFile>): CardFile => ({
  id: ID, name: "clip.mp4", size: 79 * 1024 * 1024, kind: "video", mime: "video/mp4", sha256: "0".repeat(64), ...over,
});
const other = (name: string, size = 900, id = ID) => file({ id, name, kind: "other", mime: "application/octet-stream", size });

/** What `/open` answers. */
let target: { filePath: string; projectName: string | null } = { filePath: "plans/hal-setup-guide.md", projectName: "nxsys" };
let opened: string[] = [];
let view: Mounted | null = null;
const realFetch = globalThis.fetch;
const realPopOutTab = usePanelStore.getState().popOutTab;
let popOutTab: ReturnType<typeof mock>;

const emptyPanel = (id: string): Panel => ({ id, tabs: [], activeTabId: null, tabHistory: [] });

beforeEach(() => {
  target = { filePath: "plans/hal-setup-guide.md", projectName: "nxsys" };
  opened = [];
  localStorage.setItem("ppm-auth-token", "tok");
  usePanelStore.setState({
    panels: { "panel-A": emptyPanel("panel-A"), [DOCK_PANEL_ID]: emptyPanel(DOCK_PANEL_ID) },
    grid: [["panel-A"]], focusedPanelId: "panel-A", currentProject: "proj1",
    projectGrids: {}, projectFocused: {}, dock: { visible: false, height: 30 }, projectDock: {},
  });
  useWindowStore.setState({ windows: {}, restored: true });
  popOutTab = mock((...args: Parameters<typeof realPopOutTab>) => realPopOutTab(...args));
  usePanelStore.setState({ popOutTab: popOutTab as unknown as typeof realPopOutTab });
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.endsWith("/open") && init?.method === "POST") {
      opened.push(url);
      return Response.json({ ok: true, data: target });
    }
    return new Response("bytes");
  }) as typeof fetch;
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  globalThis.fetch = realFetch;
});
afterAll(() => usePanelStore.setState({ popOutTab: realPopOutTab }));

const flush = () => act(async () => { for (let i = 0; i < 3; i++) await new Promise((r) => setTimeout(r, 0)); });
const q = <T extends Element>(sel: string) => view!.container.querySelector<T>(sel);
const allTabs = () => Object.values(usePanelStore.getState().panels).flatMap((p) => p.tabs);

describe("CardFiles on a card", () => {
  it("lists each file with its size and offers its view button, or only Download", async () => {
    view = await mount(createElement(CardFiles, { files: [
      file({}),
      file({ id: "b".repeat(32), name: "spec.pdf", kind: "pdf", mime: "application/pdf", size: 2048 }),
      other("build.zip", 90, "c".repeat(32)),
      other("for-jim.md", 18 * 1024, "d".repeat(32)),
      other("budget.xlsx", 40 * 1024, "e".repeat(32)),
      other("orders.csv", 900, "f".repeat(32)),
      other("brief.docx", 9000, "1".repeat(32)),
    ] }));
    const rows = [...view.container.querySelectorAll("[data-card-file]")];
    expect(rows.map((r) => r.querySelector("[data-card-file-open]")?.textContent ?? null))
      .toEqual(["Play", "View", null, "Read", "Read", "Read", "Read"]);
    expect(rows.every((r) => r.querySelector("[data-card-file-download]"))).toBe(true);
    expect(view.container.textContent).toContain("79.0 MB");
    const dl = q<HTMLAnchorElement>("[data-card-file-download]")!;
    expect(dl.getAttribute("href")).toBe(`/api/card-files/${ID}?download=1&token=tok`);
    expect(dl.getAttribute("download")).toBe("clip.mp4");
  });

  it("says a file too large to read here is Download only", async () => {
    view = await mount(createElement(CardFiles, { files: [other("dump.log", 40 * 1024 * 1024)] }));
    expect(q("[data-card-file-open]")).toBeNull();
    expect(q("[data-card-file-window]")).toBeNull();
    expect(view.container.textContent).toContain("too large to read here");
  });

  it("shows a small picture's thumbnail straight from the bytes route", async () => {
    view = await mount(createElement(CardFiles, { files: [file({ name: "shot.png", kind: "image", mime: "image/png", size: 5000 })] }));
    expect(q("img")?.getAttribute("src")).toBe(`/api/card-files/${ID}?token=tok`);
  });

  it("plays an audio file right on the card from the bytes route, and keeps Download", async () => {
    view = await mount(createElement(CardFiles, { files: [file({ name: "take-3.wav", kind: "audio", mime: "audio/wav", size: 1_200_000 })] }));
    const row = q("[data-card-file]")!;
    expect(row.getAttribute("data-card-file")).toBe("audio");
    const audio = q<HTMLAudioElement>("audio[data-card-file-audio]")!;
    expect(audio.getAttribute("src")).toBe(`/api/card-files/${ID}?token=tok`);
    expect(audio.hasAttribute("controls")).toBe(true);
    expect(audio.getAttribute("preload")).toBe("metadata");
    expect(audio.getAttribute("aria-label")).toBe("Play take-3.wav");
    // As wide as the card, on a 390 px phone too.
    expect(audio.className).toContain("w-full");
    const dl = q<HTMLAnchorElement>("[data-card-file-download]")!;
    expect(dl.getAttribute("href")).toBe(`/api/card-files/${ID}?download=1&token=tok`);
    expect(dl.getAttribute("download")).toBe("take-3.wav");
    expect(q("[data-card-file-open]")?.textContent).toBe("Open");
    expect(q("img")).toBeNull();
  });

  it("shows no player for a file that is not audio", async () => {
    view = await mount(createElement(CardFiles, { files: [file({}), other("take-3.wav")] }));
    expect(q("audio")).toBeNull();
  });

  it("uses the standard text-button size and adds no invisible press area", async () => {
    view = await mount(createElement(CardFiles, { files: [file({})] }));
    for (const b of view.container.querySelectorAll("[data-card-file-open], [data-card-file-download]")) {
      expect(b.className).toContain("h-7");
      expect(b.className).toContain("max-md:h-[26px]");
      expect(b.className).not.toMatch(/(?:^|\s)after:/);
    }
  });
});

describe("Read opens an ordinary editor tab", () => {
  it("on the project's own file when it is still there, once however often it is pressed", async () => {
    view = await mount(createElement(CardFiles, { files: [other("hal-setup-guide.md")] }));
    await click(q("[data-card-file-open]"));
    await flush();
    await click(q("[data-card-file-open]"));
    await flush();
    expect(opened).toEqual([`/api/card-files/${ID}/open`, `/api/card-files/${ID}/open`]);
    const tabs = allTabs();
    expect(tabs.map((t) => [t.type, t.title, t.projectId])).toEqual([["editor", "hal-setup-guide.md", "nxsys"]]);
    expect(tabs[0]!.metadata).toMatchObject({ filePath: "plans/hal-setup-guide.md", projectName: "nxsys" });
    expect(popOutTab).not.toHaveBeenCalled();
  });

  it("on PPM's copy by its absolute path, as a file outside any project", async () => {
    target = { filePath: "/home/u/.ppm/uploads/card-files/abc/audit.html", projectName: null };
    view = await mount(createElement(CardFiles, { files: [other("audit.html")] }));
    await click(q("[data-card-file-open]"));
    await flush();
    const [tab] = allTabs();
    expect([tab!.type, tab!.title, tab!.projectId]).toEqual(["editor", "audit.html", null]);
    expect(tab!.metadata).toMatchObject({ filePath: "/home/u/.ppm/uploads/card-files/abc/audit.html" });
  });

  it("in a floating window from the window button, which a phone does not show", async () => {
    view = await mount(createElement(CardFiles, { files: [other("budget.xlsx")] }));
    const win = q<HTMLButtonElement>("[data-card-file-window]")!;
    expect(win.className).toContain("max-md:hidden");
    expect(win.className).toContain("size-6");
    await click(win);
    await flush();
    expect(popOutTab).toHaveBeenCalledTimes(1);
    expect(popOutTab.mock.calls[0]![0]).toBe(allTabs().find((t) => t.type === "editor")!.id);
    expect(popOutTab.mock.calls[0]![2]).toMatchObject({ closeTabsOnClose: true });
  });

  it("brings up the window already showing the file rather than opening a second one", async () => {
    view = await mount(createElement(CardFiles, { files: [other("budget.xlsx")] }));
    await click(q("[data-card-file-window]"));
    await flush();
    await click(q("[data-card-file-window]"));
    await flush();
    await click(q("[data-card-file-open]"));
    await flush();
    expect(popOutTab).toHaveBeenCalledTimes(1);
    expect(Object.keys(useWindowStore.getState().windows)).toHaveLength(1);
    expect(allTabs().filter((t) => t.type === "editor")).toHaveLength(1);
  });

  it("switches to the file's project first, where its tab is shown", async () => {
    const switched: string[] = [];
    const realSwitch = usePanelStore.getState().switchProject;
    const realSetActive = useProjectStore.getState().setActiveProject;
    usePanelStore.setState({ switchProject: ((name: string) => { switched.push(name); usePanelStore.setState({ currentProject: name }); }) as typeof realSwitch });
    useProjectStore.setState({ projects: [{ name: "nxsys", path: "/w/nxsys" }] as never, setActiveProject: (() => {}) as typeof realSetActive });
    try {
      view = await mount(createElement(CardFiles, { files: [other("hal-setup-guide.md")] }));
      await click(q("[data-card-file-open]"));
      await flush();
      expect(switched).toEqual(["nxsys"]);
      expect(allTabs().map((t) => t.projectId)).toEqual(["nxsys"]);
    } finally {
      usePanelStore.setState({ switchProject: realSwitch });
      useProjectStore.setState({ projects: [], setActiveProject: realSetActive });
    }
  });

  it("says why when the file can no longer be opened, and opens nothing", async () => {
    const said: string[] = [];
    const realError = toast.error;
    toast.error = ((m: string) => { said.push(m); return 0; }) as typeof toast.error;
    globalThis.fetch = (async () => Response.json({ ok: false, error: "This file is no longer kept (files stay 30 days)" }, { status: 404 })) as unknown as typeof fetch;
    try {
      const { openCardFile } = await import("../../src/web/components/assistant/cards/open-card-file");
      expect(await openCardFile({ id: ID })).toBe("");
      expect(said).toEqual(["This file is no longer kept (files stay 30 days)"]);
      expect(allTabs()).toHaveLength(0);
    } finally {
      toast.error = realError;
    }
  });

  it("is what a /card-file/<id> address asks for", () => {
    const at = (path: string) => { window.history.replaceState(null, "", path); return parseUrlState(); };
    expect(at(`/card-file/${ID}`).cardFileId).toBe(ID);
    expect(at("/card-file/not-an-id").cardFileId ?? null).toBeNull();
    window.history.replaceState(null, "", "/");
  });
});

describe("where a card file's window opens", () => {
  it("left of a popped-out Assistant window, so the card stays readable, when there is room", async () => {
    const { beside } = await import("../../src/web/components/assistant/cards/open-card-file");
    const bounds = { w: 1440, h: 860 };
    expect(beside({ x: 942, y: 16, w: 470, h: 620 }, bounds)).toEqual({ x: 16, y: 16, w: 910, h: 720 });
    // Too little room beside it: the caller falls back to cascading.
    expect(beside({ x: 400, y: 16, w: 470, h: 620 }, bounds)).toBeNull();
  });
});
