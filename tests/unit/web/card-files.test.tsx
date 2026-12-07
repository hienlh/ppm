/**
 * The files on a report card and the full-screen viewer a Telegram link opens (`/card-file/<id>`):
 * each row shows name, size, Open (Play for a video) and Download; a small picture shows a
 * thumbnail; Open shows the original, a video in the browser's own player streaming the bytes
 * route with Range (`controls`, `playsinline`, `preload="metadata"`); Download is a link answered
 * as an attachment; a pruned file says so. Buttons take the standard sizes with no invisible press
 * area.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement, Fragment } from "react";
import { installDom, uninstallDom, mount, click, type Mounted } from "../../helpers/react-dom.tsx";

installDom();
afterAll(uninstallDom);

const { CardFiles } = await import("../../../src/web/components/assistant/cards/card-files");
const { CardFileViewer } = await import("../../../src/web/components/assistant/cards/card-file-viewer");
const { useCardFileViewer } = await import("../../../src/web/stores/card-file-viewer-store");
const { parseUrlState } = await import("../../../src/web/hooks/use-url-sync");
const { act } = await import("react");
type CardFile = import("../../../src/shared/card-files").CardFile;

const ID = "a".repeat(32);
const file = (over: Partial<CardFile>): CardFile => ({
  id: ID, name: "clip.mp4", size: 79 * 1024 * 1024, kind: "video", mime: "video/mp4", sha256: "0".repeat(64), ...over,
});

let infoStatus = 200;
let infoFile: CardFile = file({});
let infoSmooth: "ready" | "pending" | "none" = "none";
let bytes: BodyInit = "bytes";
let view: Mounted | null = null;
const realFetch = globalThis.fetch;

beforeEach(() => {
  infoStatus = 200;
  infoFile = file({});
  infoSmooth = "none";
  bytes = "bytes";
  localStorage.removeItem("ppm-video-quality");
  localStorage.setItem("ppm-auth-token", "tok");
  useCardFileViewer.setState({ id: null });
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/info")) {
      return infoStatus === 200
        ? Response.json({ ok: true, data: { file: infoFile, smooth: infoSmooth } })
        : Response.json({ ok: false, error: "This file is no longer kept (files stay 30 days)" }, { status: infoStatus });
    }
    return new Response(bytes);
  }) as typeof fetch;
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  globalThis.fetch = realFetch;
});

const flush = () => act(async () => { for (let i = 0; i < 3; i++) await new Promise((r) => setTimeout(r, 0)); });
const q = <T extends Element>(sel: string) => view!.container.querySelector<T>(sel);

describe("CardFiles on a card", () => {
  it("lists each file with its size and offers Play, View or only Download", async () => {
    view = await mount(createElement(CardFiles, { files: [
      file({}),
      file({ id: "b".repeat(32), name: "spec.pdf", kind: "pdf", mime: "application/pdf", size: 2048 }),
      file({ id: "c".repeat(32), name: "build.zip", kind: "other", mime: "application/octet-stream", size: 90 }),
    ] }));
    const rows = [...view.container.querySelectorAll("[data-card-file]")];
    expect(rows.map((r) => r.getAttribute("data-card-file"))).toEqual(["video", "pdf", "other"]);
    expect(rows.map((r) => r.querySelector("[data-card-file-open]")?.textContent ?? null)).toEqual(["Play", "View", null]);
    expect(view.container.textContent).toContain("79.0 MB");
    const dl = q<HTMLAnchorElement>("[data-card-file-download]")!;
    expect(dl.getAttribute("href")).toBe(`/api/card-files/${ID}?download=1&token=tok`);
    expect(dl.getAttribute("download")).toBe("clip.mp4");
  });

  it("offers Read for Markdown and code, keeping Download beside it", async () => {
    view = await mount(createElement(CardFiles, { files: [
      file({ name: "login-as-tickets-draft-261207.md", kind: "other", mime: "application/octet-stream", size: 18 * 1024 }),
      file({ id: "d".repeat(32), name: "fix.ts", kind: "other", mime: "application/octet-stream", size: 900 }),
    ] }));
    const rows = [...view.container.querySelectorAll("[data-card-file]")];
    expect(rows.map((r) => r.querySelector("[data-card-file-open]")?.textContent ?? null)).toEqual(["Read", "Read"]);
    expect(rows.every((r) => r.querySelector("[data-card-file-download]"))).toBe(true);
    await click(rows[0]!.querySelector("[data-card-file-open]"));
    expect(useCardFileViewer.getState().id).toBe(ID);
  });

  it("says a text file too large to read here is Download only", async () => {
    view = await mount(createElement(CardFiles, { files: [file({ name: "dump.log", kind: "other", mime: "application/octet-stream", size: 40 * 1024 * 1024 })] }));
    expect(q("[data-card-file-open]")).toBeNull();
    expect(view.container.textContent).toContain("too large to read here");
  });

  it("shows a small picture's thumbnail straight from the bytes route", async () => {
    view = await mount(createElement(CardFiles, { files: [file({ name: "shot.png", kind: "image", mime: "image/png", size: 5000 })] }));
    expect(q("img")?.getAttribute("src")).toBe(`/api/card-files/${ID}?token=tok`);
  });

  it("opens the viewer on Play", async () => {
    view = await mount(createElement(CardFiles, { files: [file({})] }));
    await click(q("[data-card-file-open]"));
    expect(useCardFileViewer.getState().id).toBe(ID);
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

describe("the viewer (/card-file/<id>)", () => {
  it("is what a /card-file/<id> address asks for", () => {
    const at = (path: string) => { window.history.replaceState(null, "", path); return parseUrlState(); };
    expect(at(`/card-file/${ID}`).cardFileId).toBe(ID);
    expect(at("/card-file/not-an-id").cardFileId ?? null).toBeNull();
    window.history.replaceState(null, "", "/");
  });

  it("plays a video in the browser's own player, streaming with the token, and closes", async () => {
    view = await mount(createElement(Fragment, null, createElement(CardFileViewer)));
    await act(async () => { useCardFileViewer.getState().open(ID); });
    await flush();
    const video = q<HTMLVideoElement>("[data-testid=native-video] video")!;
    expect(video.getAttribute("src")).toBe(`/api/card-files/${ID}?token=tok`);
    expect(video.hasAttribute("controls")).toBe(true);
    expect(video.hasAttribute("playsinline")).toBe(true);
    expect(video.getAttribute("preload")).toBe("metadata");
    expect(view.container.textContent).toContain("79.0 MB · original");
    const close = q<HTMLButtonElement>("[data-card-file-close]")!;
    expect(close.className).toContain("size-6");
    expect(close.className).toContain("max-md:size-[22px]");
    await click(close);
    expect(useCardFileViewer.getState().id).toBeNull();
  });

  it("shows a picture that a tap enlarges to its own pixels", async () => {
    infoFile = file({ name: "shot.png", kind: "image", mime: "image/png", size: 5000 });
    view = await mount(createElement(CardFileViewer));
    await act(async () => { useCardFileViewer.getState().open(ID); });
    await flush();
    const zoom = q("[data-testid=zoomable-image]")!;
    expect(zoom.getAttribute("data-zoom")).toBe("fit");
    await click(zoom.querySelector("img"));
    expect(zoom.getAttribute("data-zoom")).toBe("actual");
  });

  it("offers Original / Smooth once the smooth copy is ready, switches copy and remembers the choice", async () => {
    infoSmooth = "ready";
    localStorage.setItem("ppm-video-quality", "original");
    view = await mount(createElement(CardFileViewer));
    await act(async () => { useCardFileViewer.getState().open(ID); });
    await flush();
    const src = () => q<HTMLVideoElement>("[data-testid=native-video] video")!.getAttribute("src");
    expect(src()).toBe(`/api/card-files/${ID}?token=tok`);
    const smooth = q<HTMLButtonElement>('[data-quality-toggle] [data-quality="smooth"]')!;
    expect(smooth.className).toContain("h-7");
    expect(smooth.className).toContain("max-md:h-[26px]");
    await click(smooth);
    expect(src()).toBe(`/api/card-files/${ID}?variant=smooth&token=tok`);
    expect(localStorage.getItem("ppm-video-quality")).toBe("smooth");
    expect(view.container.textContent).toContain("Smooth copy, about 4 Mbit/s");
    // Download still gives the original.
    expect(q("[data-card-file-download]")?.getAttribute("href")).toBe(`/api/card-files/${ID}?download=1&token=tok`);
  });

  it("plays the original while the smooth copy is being made, Smooth shown as preparing", async () => {
    infoSmooth = "pending";
    localStorage.setItem("ppm-video-quality", "smooth");
    view = await mount(createElement(CardFileViewer));
    await act(async () => { useCardFileViewer.getState().open(ID); });
    await flush();
    expect(q<HTMLVideoElement>("[data-testid=native-video] video")!.getAttribute("src")).toBe(`/api/card-files/${ID}?token=tok`);
    expect(q('[data-quality-toggle] [data-quality="smooth"]')?.getAttribute("aria-disabled")).toBe("true");
  });

  it("shows no choice for a video with no smooth copy", async () => {
    infoSmooth = "none";
    view = await mount(createElement(CardFileViewer));
    await act(async () => { useCardFileViewer.getState().open(ID); });
    await flush();
    expect(q("[data-quality-toggle]")).toBeNull();
  });

  // The text view is a lazy chunk: wait until it has drawn the text or its refusal (a cold first
  // import of the Markdown renderer takes seconds).
  const openText = async (f: CardFile, body: BodyInit) => {
    infoFile = f;
    bytes = body;
    view = await mount(createElement(CardFileViewer));
    await act(async () => { useCardFileViewer.getState().open(ID); });
    for (let i = 0; i < 300 && !q("[data-card-file-text], [role=alert]"); i++) {
      await act(async () => { await new Promise((r) => setTimeout(r, 20)); });
    }
    await flush();
  };
  const md = (name = "draft.md") => file({ name, kind: "other", mime: "application/octet-stream", size: 400 });

  it("renders a Markdown file, with no script run and no image loaded on its own", async () => {
    (window as unknown as Record<string, unknown>).__cardFileRan = undefined;
    await openText(md(), [
      "# Login as — tickets", "", "- [x] Bước một", "", "| a | b |", "|---|---|", "| 1 | 2 |", "",
      "<script>window.__cardFileRan = 1</script>", "<img src=x onerror=\"window.__cardFileRan = 2\">", "",
      "![leak](https://evil.example/p.png?k=secret)", "",
    ].join("\n"));
    expect(q("[data-card-file-viewer=markdown]")).not.toBeNull();
    const article = q("[data-card-file-text=markdown]")!;
    expect(article.querySelector("h1")?.textContent).toBe("Login as — tickets");
    expect(article.querySelector("table")).not.toBeNull();
    expect(article.querySelector("script")).toBeNull();
    expect([...article.querySelectorAll("img")].map((i) => i.getAttribute("src"))).toEqual([]);
    expect((window as unknown as Record<string, unknown>).__cardFileRan).toBeUndefined();
    // Download stays, as the second way.
    expect(q("[data-card-file-download]")?.getAttribute("href")).toBe(`/api/card-files/${ID}?download=1&token=tok`);
  });

  it("shows a code file as one code block, its own backticks inside it", async () => {
    await openText(file({ name: "fix.ts", kind: "other", mime: "application/octet-stream", size: 60 }), "const s = `a ``` b`;\nexport { s };\n");
    const block = q("[data-card-file-text=code]")!;
    expect(block).not.toBeNull();
    expect(block.textContent).toContain("const s = `a ``` b`;");
    expect(block.textContent).toContain("export { s };");
  });

  it("shows an HTML file as its source", async () => {
    await openText(file({ name: "page.html", kind: "other", mime: "application/octet-stream", size: 60 }), "<h1>Hi</h1><script>window.__cardFileRan = 3</script>");
    const block = q("[data-card-file-text=code]")!;
    expect(block.querySelector("h1")).toBeNull();
    expect(block.textContent).toContain("<h1>Hi</h1>");
    expect((window as unknown as Record<string, unknown>).__cardFileRan).toBeUndefined();
  });

  it("shows a Markdown file too large to format as plain text, unrendered", async () => {
    const big = `# Big\n\nInline \\(x\\) maths.\n\n${"- line with `code` and a path src/app.ts\n".repeat(8000)}`;
    await openText(file({ name: "big.md", kind: "other", mime: "application/octet-stream", size: big.length }), big);
    const plain = q("[data-card-file-text=plain]")!;
    expect(plain.textContent).toContain("too large to format");
    expect(plain.querySelector("pre")?.textContent?.startsWith("# Big")).toBe(true);
    expect(plain.querySelector("h1")).toBeNull();
  });

  it("says an empty file is empty", async () => {
    await openText(md("empty.md"), "");
    expect(q("[data-card-file-text=empty]")?.textContent).toContain("empty");
  });

  it("refuses bytes that are not text under a text name", async () => {
    await openText(md("trap.md"), new Uint8Array([0x50, 0x4b, 0x03, 0x04, 0x00, 0xff]));
    expect(q("[role=alert]")?.textContent).toContain("not text");
  });

  it("says a pruned file is no longer kept", async () => {
    infoStatus = 404;
    view = await mount(createElement(CardFileViewer));
    await act(async () => { useCardFileViewer.getState().open(ID); });
    await flush();
    expect(q("[role=alert]")?.textContent).toContain("no longer kept");
  });
});
