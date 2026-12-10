/**
 * The files on a report card and the tab each opens (`card-file-tab.tsx`, also what a Telegram
 * card's `/card-file/<id>` link opens): each row shows name, size, its view button (Read, Play,
 * View, Open) and Download, plus on a desktop a button that opens the same tab in a floating
 * window; a small picture shows a thumbnail. The tab shows the file with the editor's own viewers
 * reading `/api/card-files/<id>`: a video in the browser's player with Original / Smooth, a
 * picture, a PDF from a blob of its bytes, a .docx through the server; a file pruned after 30
 * days says so. Buttons take the standard sizes with no invisible press area.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, mock } from "bun:test";
import { createElement } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "../../helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { CardFiles } = await import("../../../src/web/components/assistant/cards/card-files");
const { CardFileTab } = await import("../../../src/web/components/assistant/cards/card-file-tab");
const { usePanelStore } = await import("../../../src/web/stores/panel-store");
const { useWindowStore } = await import("../../../src/web/components/floating-window/window-store");
const { DOCK_PANEL_ID } = await import("../../../src/web/stores/panel-utils");
const { parseUrlState } = await import("../../../src/web/hooks/use-url-sync");
const { act } = await import("react");
type CardFile = import("../../../src/shared/card-files").CardFile;
type Panel = import("../../../src/web/stores/panel-utils").Panel;

const ID = "a".repeat(32);
const file = (over: Partial<CardFile>): CardFile => ({
  id: ID, name: "clip.mp4", size: 79 * 1024 * 1024, kind: "video", mime: "video/mp4", sha256: "0".repeat(64), ...over,
});
const other = (name: string, size = 900, id = ID) => file({ id, name, kind: "other", mime: "application/octet-stream", size });

let infoStatus = 200;
let infoFile: CardFile = file({});
let infoSmooth: "ready" | "pending" | "none" = "none";
let bytes: BodyInit = "bytes";
let docxHtml = "";
/** What `/source` answers: the file in its project, or null (PPM's copy opens). */
let source: { projectName: string; filePath: string } | null = null;
let view: Mounted | null = null;
const realFetch = globalThis.fetch;
const realPopOutTab = usePanelStore.getState().popOutTab;
let popOutTab: ReturnType<typeof mock>;

const emptyPanel = (id: string): Panel => ({ id, tabs: [], activeTabId: null, tabHistory: [] });

beforeEach(() => {
  infoStatus = 200;
  infoFile = file({});
  infoSmooth = "none";
  bytes = "bytes";
  docxHtml = "";
  source = null;
  localStorage.removeItem("ppm-video-quality");
  localStorage.setItem("ppm-auth-token", "tok");
  usePanelStore.setState({
    panels: { "panel-A": emptyPanel("panel-A"), [DOCK_PANEL_ID]: emptyPanel(DOCK_PANEL_ID) },
    grid: [["panel-A"]], focusedPanelId: "panel-A", currentProject: "proj1",
    projectGrids: {}, projectFocused: {}, dock: { visible: false, height: 30 }, projectDock: {},
  });
  useWindowStore.setState({ windows: {}, restored: true });
  popOutTab = mock((...args: Parameters<typeof realPopOutTab>) => realPopOutTab(...args));
  usePanelStore.setState({ popOutTab: popOutTab as unknown as typeof realPopOutTab });
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/info")) {
      return infoStatus === 200
        ? Response.json({ ok: true, data: { file: infoFile, smooth: infoSmooth } })
        : Response.json({ ok: false, error: "This file is no longer kept (files stay 30 days)" }, { status: infoStatus });
    }
    if (url.endsWith("/docx-html")) return Response.json({ ok: true, data: { html: docxHtml, warnings: [] } });
    if (url.endsWith("/source")) return Response.json({ ok: true, data: { source } });
    return new Response(bytes);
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
const cardTab = () => usePanelStore.getState().getPanelForTab(`card-file:${ID}`)?.tabs.find((t) => t.id === `card-file:${ID}`);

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
    expect(rows[4]!.querySelector("svg[data-icon]")?.getAttribute("data-icon")).toBe("Table");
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

  it("opens the file in a tab of its own on Read, once however often it is pressed", async () => {
    view = await mount(createElement(CardFiles, { files: [other("for-jim.md")] }));
    await click(q("[data-card-file-open]"));
    await flush();
    await click(q("[data-card-file-open]"));
    await flush();
    const tab = cardTab()!;
    expect(tab.type).toBe("card-file");
    expect(tab.title).toBe("for-jim.md");
    expect(tab.projectId).toBeNull();
    expect(tab.metadata).toMatchObject({ cardFileId: ID, fileName: "for-jim.md" });
    expect(usePanelStore.getState().panels["panel-A"]!.tabs.filter((t) => t.type === "card-file").length).toBe(1);
    expect(popOutTab).not.toHaveBeenCalled();
  });

  it("opens the same tab in a floating window from the window button, which a phone does not show", async () => {
    view = await mount(createElement(CardFiles, { files: [other("budget.xlsx")] }));
    const win = q<HTMLButtonElement>("[data-card-file-window]")!;
    expect(win.className).toContain("max-md:hidden");
    expect(win.className).toContain("size-6");
    await click(win);
    await flush();
    expect(popOutTab).toHaveBeenCalledTimes(1);
    expect(popOutTab.mock.calls[0]![0]).toBe(`card-file:${ID}`);
    expect(popOutTab.mock.calls[0]![2]).toMatchObject({ closeTabsOnClose: true });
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

describe("the card file's tab (/card-file/<id>)", () => {
  it("is what a /card-file/<id> address asks for", () => {
    const at = (path: string) => { window.history.replaceState(null, "", path); return parseUrlState(); };
    expect(at(`/card-file/${ID}`).cardFileId).toBe(ID);
    expect(at("/card-file/not-an-id").cardFileId ?? null).toBeNull();
    window.history.replaceState(null, "", "/");
  });

  // Every viewer is a lazy chunk: wait until the tab has drawn what it waits for.
  const openTab = async (until: string) => {
    view = await mount(createElement(CardFileTab, { metadata: { cardFileId: ID } }));
    for (let i = 0; i < 300 && !q(until); i++) await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    await flush();
  };

  it("plays a video in the browser's own player, streaming with the token, Download kept", async () => {
    await openTab("[data-testid=native-video] video");
    const video = q<HTMLVideoElement>("[data-testid=native-video] video")!;
    expect(video.getAttribute("src")).toBe(`/api/card-files/${ID}?token=tok`);
    expect(video.hasAttribute("controls")).toBe(true);
    expect(video.hasAttribute("playsinline")).toBe(true);
    expect(view!.container.textContent).toContain("79.0 MB");
    expect(q("[data-card-file-download]")?.getAttribute("href")).toBe(`/api/card-files/${ID}?download=1&token=tok`);
  });

  it("offers Original / Smooth once the smooth copy is ready, switches copy and remembers the choice", async () => {
    infoSmooth = "ready";
    localStorage.setItem("ppm-video-quality", "original");
    await openTab("[data-quality-toggle]");
    const src = () => q<HTMLVideoElement>("[data-testid=native-video] video")!.getAttribute("src");
    expect(src()).toBe(`/api/card-files/${ID}?token=tok`);
    const smooth = q<HTMLButtonElement>('[data-quality-toggle] [data-quality="smooth"]')!;
    expect(smooth.className).toContain("h-7");
    await click(smooth);
    expect(src()).toBe(`/api/card-files/${ID}?variant=smooth&token=tok`);
    expect(localStorage.getItem("ppm-video-quality")).toBe("smooth");
  });

  it("plays the original while the smooth copy is being made, and offers no choice without one", async () => {
    infoSmooth = "pending";
    localStorage.setItem("ppm-video-quality", "smooth");
    await openTab("[data-quality-toggle]");
    expect(q<HTMLVideoElement>("[data-testid=native-video] video")!.getAttribute("src")).toBe(`/api/card-files/${ID}?token=tok`);
    expect(q('[data-quality-toggle] [data-quality="smooth"]')?.getAttribute("aria-disabled")).toBe("true");
    await view!.unmount();
    infoSmooth = "none";
    await openTab("[data-testid=native-video] video");
    expect(q("[data-quality-toggle]")).toBeNull();
  });

  it("shows a picture with the editor's image viewer, from the card's bytes", async () => {
    infoFile = file({ name: "shot.png", kind: "image", mime: "image/png", size: 5000 });
    bytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47]);
    await openTab("[data-testid=zoomable-image] img");
    expect(q("[data-card-file-tab=image]")).not.toBeNull();
    expect(q("[data-testid=zoomable-image] img")?.getAttribute("src")).toStartWith("blob:");
  });

  it("frames a PDF from a blob of its bytes, since the bytes route forbids the browser's PDF viewer", async () => {
    infoFile = file({ name: "brief.pdf", kind: "pdf", mime: "application/pdf", size: 2048 });
    bytes = "%PDF-1.4";
    await openTab("iframe");
    expect(q("iframe")?.getAttribute("src")).toStartWith("blob:");
  });

  it("shows a .docx as the server converted it, held to the allow-list", async () => {
    infoFile = other("brief.docx", 9000);
    docxHtml = "<h1>Brief</h1><p>Login as</p><script>window.__cardFileRan = 1</script><img src=\"https://evil.example/p.png\">";
    await openTab(".docx-preview h1");
    expect(q(".docx-preview h1")?.textContent).toBe("Brief");
    expect(q(".docx-preview script")).toBeNull();
    expect((window as unknown as Record<string, unknown>).__cardFileRan).toBeUndefined();
  });

  it("refuses bytes that are not text under a text name", async () => {
    infoFile = other("trap.md", 6);
    bytes = new Uint8Array([0x50, 0x4b, 0x03, 0x04, 0x00, 0xff]);
    await openTab("[role=alert]");
    expect(q("[role=alert]")?.textContent).toContain("not text");
  });

  it("says a file with no preview has Download, and a pruned file is no longer kept", async () => {
    infoFile = other("build.zip", 90);
    await openTab("[data-card-file-no-preview]");
    expect(q("[data-card-file-no-preview]")?.textContent).toContain("Download");
    await view!.unmount();
    infoStatus = 404;
    await openTab("[role=alert]");
    expect(q("[role=alert]")?.textContent).toContain("no longer kept");
  });

  it("takes the file's name as its title once known", async () => {
    const tabId = usePanelStore.getState().openTab({ type: "card-file", title: "File", projectId: null, closable: true, metadata: { cardFileId: ID } });
    infoFile = other("for-jim.md");
    bytes = "# hi";
    view = await mount(createElement(CardFileTab, { metadata: { cardFileId: ID }, tabId }));
    for (let i = 0; i < 100 && cardTab()?.title !== "for-jim.md"; i++) await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    expect(cardTab()?.title).toBe("for-jim.md");
  });
});

describe("where a card file's window opens", () => {
  it("left of the Assistant's window, so the card stays readable, when there is room", async () => {
    const { beside } = await import("../../../src/web/components/assistant/cards/open-card-file");
    const bounds = { w: 1440, h: 860 };
    expect(beside({ x: 942, y: 16, w: 470, h: 620 }, bounds)).toEqual({ x: 16, y: 16, w: 910, h: 720 });
    // Too little room beside it: the caller falls back to cascading.
    expect(beside({ x: 400, y: 16, w: 470, h: 620 }, bounds)).toBeNull();
  });
});

describe("a card file still in its project", () => {
  it("opens the project's own file in the editor, not PPM's copy", async () => {
    source = { projectName: "nxsys", filePath: "plans/hal-setup-guide.md" };
    view = await mount(createElement(CardFiles, { files: [other("hal-setup-guide.md")] }));
    await click(q("[data-card-file-open]"));
    await flush();
    const tabs = Object.values(usePanelStore.getState().panels).flatMap((p) => p.tabs);
    expect(tabs.filter((t) => t.type === "card-file")).toEqual([]);
    const editor = tabs.find((t) => t.type === "editor")!;
    expect(editor.title).toBe("hal-setup-guide.md");
    expect(editor.projectId).toBe("nxsys");
    expect(editor.metadata).toMatchObject({ filePath: "plans/hal-setup-guide.md", projectName: "nxsys" });
  });

  it("opens that editor tab in a floating window from the window button", async () => {
    source = { projectName: "nxsys", filePath: "plans/hal-setup-guide.md" };
    view = await mount(createElement(CardFiles, { files: [other("hal-setup-guide.md")] }));
    await click(q("[data-card-file-window]"));
    await flush();
    expect(popOutTab).toHaveBeenCalledTimes(1);
    const editor = Object.values(usePanelStore.getState().panels).flatMap((p) => p.tabs).find((t) => t.type === "editor")!;
    expect(popOutTab.mock.calls[0]![0]).toBe(editor.id);
  });
});

describe("one tab per card file, wherever it is", () => {
  it("focuses the file's window on Read instead of opening a second tab in the grid", async () => {
    view = await mount(createElement(CardFiles, { files: [other("budget.xlsx")] }));
    await click(q("[data-card-file-window]"));
    await flush();
    await click(q("[data-card-file-open]"));
    await flush();
    const tabs = Object.values(usePanelStore.getState().panels).flatMap((p) => p.tabs).filter((t) => t.type === "card-file");
    expect(tabs.map((t) => t.id)).toEqual([`card-file:${ID}`]);
  });
});

describe("text with nothing in it, and a project PDF", () => {
  it("says an empty text file is empty", async () => {
    infoFile = other("empty.md", 0);
    bytes = "";
    view = await mount(createElement(CardFileTab, { metadata: { cardFileId: ID } }));
    for (let i = 0; i < 300 && !q("[data-card-file-text=empty]"); i++) await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    expect(q("[data-card-file-text=empty]")?.textContent).toContain("empty");
  });

  it("frames a project PDF from its URL and fetches nothing else", async () => {
    const { PdfPreview } = await import("../../../src/web/components/editor/pdf-preview");
    const asked: string[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL) => { asked.push(String(input)); return new Response("x"); }) as typeof fetch;
    view = await mount(createElement(PdfPreview, { filePath: "docs/a.pdf", projectName: "alpha" }));
    await flush();
    expect(q("iframe")?.getAttribute("src")).toContain("/files/raw?path=docs%2Fa.pdf");
    expect(asked).toEqual([]);
  });
});
