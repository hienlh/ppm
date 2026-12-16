import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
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
    // If anything ever asked the file door, it would find a real file, so an editor tab would open: the tests then fail loudly
    if (u.includes("/api/fs/stat")) return new Response(JSON.stringify({ ok: true, data: { kind: "file", name: "notes.txt", path: "D:/work/notes.txt", size: 1 } }), { headers: { "Content-Type": "application/json" } });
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

const HOSTILE = [
  "# Notes",
  "An absolute path in plain text: D:/work/notes.txt and /etc/passwd and C:\\Users\\me\\secret.txt.",
  "Inline code paths: `D:/work/code.ts` and `src/web/app.tsx:12`.",
  "An explicit file link: [open the file](src/web/app.tsx) and [absolute](D:/work/notes.txt) and [with line](src/web/app.tsx:12).",
  "Raw HTML: <script>fetch('/api/fs/read?path=/etc/passwd')</script> <iframe src=\"https://evil.example\"></iframe> <b>bold</b> <img src=x onerror=\"alert(1)\">",
  "<svg onload=\"alert(1)\"><circle r=\"4\"/></svg>",
  "Links: [js](javascript:alert(1)) [data](data:text/html,x) [web](https://example.com/page)",
  "A picture: ![pic](D:/work/pic.png) ![remote](https://example.com/x.png)",
].join("\n\n");

test("hostile Markdown in an attachment is inert: no file lookup, no editor tab, no HTML, no live javascript: link", async () => {
  const asked = serve(meta("notes.md"), HOSTILE);
  const editorTabs = () => Object.values(usePanelStore.getState().panels).flatMap(p => p.tabs).filter(t => t.type === "editor").length;
  const before = editorTabs();
  const view = await mount(<CardFileTab metadata={{ fileId: ID }} />);
  try {
    await new Promise(r => setTimeout(r, 150));
    const body = view.container.querySelector<HTMLElement>("[data-card-file-viewer-body]")!;
    expect(body).not.toBeNull();
    // the text is there as text
    expect(body.textContent).toContain("D:/work/notes.txt");
    expect(body.textContent).toContain("src/web/app.tsx:12");
    // nothing was parsed as HTML
    for (const tag of ["script", "iframe", "svg", "circle", "b", "img"]) expect(body.querySelector(tag)).toBeNull();
    // the only live link is the web one, in a new tab; javascript:, data:, file paths and the absolute path are plain text
    const links = [...body.querySelectorAll("a")];
    expect(links.map(a => a.getAttribute("href"))).toEqual(["https://example.com/page"]);
    expect(links[0]!.getAttribute("target")).toBe("_blank");
    expect(links[0]!.getAttribute("rel")).toContain("noopener");
    expect(body.innerHTML.toLowerCase()).not.toContain("javascript:");
    // a picture is only named, never loaded
    expect(body.querySelectorAll("[data-card-file-image]").length).toBe(2);
    // pressing on every link-like thing and on the code spans changes nothing
    for (const el of body.querySelectorAll<HTMLElement>("a, code, span")) await act(async () => { el.click(); });
    await new Promise(r => setTimeout(r, 100));
    expect(asked.some(a => a.includes("/api/fs/"))).toBe(false);
    // every request, exactly: a GET whose path is one of this card file's two routes, nothing else
    const allowed = new Set([`/api/card-files/${ID}`, `/api/card-files/${ID}/info`]);
    expect(asked.length).toBeGreaterThan(0);
    for (const entry of asked) {
      const [method, url] = [entry.slice(0, entry.indexOf(" ")), entry.slice(entry.indexOf(" ") + 1)];
      expect(method).toBe("GET");
      expect(allowed.has(new URL(url, "http://ppm.test").pathname)).toBe(true);
    }
    expect(editorTabs()).toBe(before);
    expect(body.querySelector("[data-card-file-markdown]")).not.toBeNull();
  } finally { await view.unmount(); }
});

test("an SVG attachment is shown as text, not drawn", async () => {
  const svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"><script>alert(2)</script><circle r=\"4\"/></svg>";
  const asked = serve(meta("logo.svg"), svg);
  const view = await mount(<CardFileTab metadata={{ fileId: ID }} />);
  try {
    await new Promise(r => setTimeout(r, 60));
    const body = view.container.querySelector<HTMLElement>("[data-card-file-viewer-body]")!;
    expect(body.querySelector("[data-card-file-text]")?.textContent).toBe(svg);
    for (const tag of ["svg", "script", "circle", "img"]) expect(body.querySelector(tag)).toBeNull();
    expect(asked.some(a => a.includes("/api/fs/"))).toBe(false);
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
