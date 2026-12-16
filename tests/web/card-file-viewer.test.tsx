import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { CardFileTab } = await import("../../src/web/components/card-file/card-file-tab");
const { offersOpen, cardFileView } = await import("../../src/web/lib/card-file-view");
const { openCardFile } = await import("../../src/web/components/assistant/cards/open-card-file");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
afterAll(uninstallDom);

const ID = "a".repeat(32);
const meta = (name: string, kind = "other", size = 64) => ({ id: ID, name, size, kind, mime: "text/plain", sha256: "0".repeat(64) });

/** Serves the info route and the bytes route the way the server does, and remembers every URL asked for. */
function serve(file: ReturnType<typeof meta>, text = "# Heading\n\nbody text") {
  const asked: string[] = [];
  installGlobal("fetch", async (url: string | URL | Request, init?: RequestInit) => {
    const u = String(url);
    asked.push(`${init?.method ?? "GET"} ${u}`);
    if (u.includes(`/api/card-files/${ID}/info`)) return new Response(JSON.stringify({ ok: true, data: { file } }), { headers: { "Content-Type": "application/json" } });
    if (u.includes(`/api/card-files/${ID}`)) return new Response(text, { headers: { "Content-Type": "application/octet-stream" } });
    return new Response("{}", { status: 404 });
  });
  return asked;
}

test("a text file opens in the viewer from the card-id route alone, read only, with Download beside it", async () => {
  const asked = serve(meta("notes.txt"), "plain text from the route");
  const view = await mount(<CardFileTab metadata={{ fileId: ID }} />);
  try {
    await new Promise(r => setTimeout(r, 40));
    expect(view.container.querySelector("[data-card-file-text]")?.textContent).toBe("plain text from the route");
    expect(view.container.textContent).toContain("read only");
    const download = view.container.querySelector<HTMLAnchorElement>("[data-card-file-viewer-download]")!;
    expect(download.getAttribute("href")).toContain(`/api/card-files/${ID}`);
    expect(download.getAttribute("href")).toContain("download");
    // Nothing but the card's own routes: never the file doors, never a write.
    expect(asked.every(a => a.startsWith("GET ") && a.includes("/api/card-files/"))).toBe(true);
    expect(asked.some(a => a.includes("/api/fs/") || a.includes("/open"))).toBe(false);
  } finally { await view.unmount(); }
});

test("Markdown is rendered from the route's bytes", async () => {
  serve(meta("answers.md"));
  const view = await mount(<CardFileTab metadata={{ fileId: ID }} />);
  try {
    await new Promise(r => setTimeout(r, 60));
    expect(view.container.querySelector("[data-card-file-viewer-body] h1")?.textContent).toBe("Heading");
  } finally { await view.unmount(); }
});

test("a picture is drawn from the route and a binary is Download only", async () => {
  serve(meta("shot.png", "image"));
  const picture = await mount(<CardFileTab metadata={{ fileId: ID }} />);
  try {
    await new Promise(r => setTimeout(r, 40));
    expect(picture.container.querySelector("img")?.getAttribute("src")).toContain(`/api/card-files/${ID}`);
  } finally { await picture.unmount(); }
  serve(meta("report.bin"));
  const binary = await mount(<CardFileTab metadata={{ fileId: ID }} />);
  try {
    await new Promise(r => setTimeout(r, 40));
    expect(binary.container.textContent).toContain("cannot be shown here");
    expect(binary.container.querySelector("[data-card-file-viewer-download]")).not.toBeNull();
  } finally { await binary.unmount(); }
});

test("an unregistered id shows a calm error and a missing id never asks the server", async () => {
  const asked: string[] = [];
  installGlobal("fetch", async (url: string | URL | Request) => { asked.push(String(url)); return new Response(JSON.stringify({ ok: false, error: "File not found" }), { status: 404, headers: { "Content-Type": "application/json" } }); });
  const gone = await mount(<CardFileTab metadata={{ fileId: "b".repeat(32) }} />);
  try {
    await new Promise(r => setTimeout(r, 40));
    expect(gone.container.querySelector("[role=alert]")).not.toBeNull();
  } finally { await gone.unmount(); }
  asked.length = 0;
  const none = await mount(<CardFileTab metadata={{}} />);
  try {
    expect(none.container.querySelector("[role=alert]")?.textContent).toContain("could not be found");
    expect(asked.length).toBe(0);
  } finally { await none.unmount(); }
});

test("the card offers Open for what the viewer draws and a PDF, and nothing else", () => {
  const offers = (name: string, kind: "image" | "video" | "pdf" | "other" = "other", size = 10) => offersOpen(cardFileView({ name, kind, size }).mode);
  expect([offers("a.md"), offers("a.txt"), offers("a.json"), offers("a.png", "image"), offers("a.mp4", "video"), offers("a.pdf", "pdf")]).toEqual([true, true, true, true, true, true]);
  expect([offers("a.xlsx"), offers("a.docx"), offers("a.zip"), offers("big.txt", "other", 3 * 1024 * 1024)]).toEqual([false, false, false, false]);
});

test("opening the same file twice opens one viewer tab", async () => {
  const first = await openCardFile({ id: ID, name: "notes.txt" });
  const second = await openCardFile({ id: ID, name: "notes.txt" });
  expect(first).not.toBe("");
  expect(second).toBe(first);
  const tab = Object.values(usePanelStore.getState().panels).flatMap(p => p.tabs).find(t => t.id === first);
  expect(tab).toMatchObject({ type: "card-file", metadata: { fileId: ID } });
});
