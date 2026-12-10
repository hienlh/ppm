/**
 * Read on a card file opens the file itself when it still lives in a registered project, and PPM's
 * copy otherwise; a copy's HTML previews in the same sandbox as a project page.
 *
 * - `cardFileSource` names the project file only through the editor's own read rules: gone,
 *   outside every project, or in a folder PPM keeps private (its own directory) is `null`; nested
 *   projects pick the innermost. `/api/card-files/<id>/source` answers it; `/info` never carries
 *   the path.
 * - `POST /api/html-preview { cardFileId }` mints a session that serves that one page with the
 *   preview's CSP (`sandbox allow-scripts`) and bridge, and nothing beside it.
 */
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import { Hono } from "hono";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { cardFileRoutes } from "../../../src/server/routes/card-files.ts";
import { createHtmlPreviewRoutes } from "../../../src/server/routes/html-preview.ts";
import { cardFileSource } from "../../../src/services/assistant-cards/card-file-source.ts";
import { removeCardFile, storeCardFile, type StoredCardFile } from "../../../src/services/assistant-cards/card-files-store.ts";
import { configService } from "../../../src/services/config.service.ts";
import { getPpmDir } from "../../../src/services/ppm-dir.ts";

let root: string;
let previousProjects: ReturnType<typeof configService.get<"projects">>;
const stored: StoredCardFile[] = [];
const store = async (path: string, name: string, projectPath: string) => {
  const f = await storeCardFile(path, name, projectPath);
  stored.push(f);
  return f;
};

beforeAll(() => {
  previousProjects = [...configService.get("projects")];
});
beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "ppm-card-source-"));
  mkdirSync(join(root, "nxsys", "plans", "inner"), { recursive: true });
  writeFileSync(join(root, "nxsys", "plans", "hal-setup-guide.md"), "# HAL setup\n");
  writeFileSync(join(root, "nxsys", "plans", "inner", "note.md"), "# inner\n");
  writeFileSync(join(root, "loose.md"), "# outside every project\n");
  configService.set("projects", [
    { name: "nxsys", path: join(root, "nxsys") },
    { name: "plans-inner", path: join(root, "nxsys", "plans", "inner") },
  ] as never);
});
afterEach(async () => {
  for (const f of stored.splice(0)) await removeCardFile(f.id);
  rmSync(root, { recursive: true, force: true });
});
afterAll(() => {
  configService.set("projects", previousProjects as never);
});

describe("cardFileSource", () => {
  it("names the file in its project, relative and /-separated", async () => {
    const f = await store(join(root, "nxsys", "plans", "hal-setup-guide.md"), "hal-setup-guide.md", join(root, "nxsys"));
    expect(f.sourcePath).toBeTruthy();
    expect(await cardFileSource(f)).toEqual({ projectName: "nxsys", filePath: "plans/hal-setup-guide.md" });
  });

  it("picks the innermost project when projects nest", async () => {
    const f = await store(join(root, "nxsys", "plans", "inner", "note.md"), "note.md", join(root, "nxsys"));
    expect(await cardFileSource(f)).toEqual({ projectName: "plans-inner", filePath: "note.md" });
  });

  it("is null when the file is gone, outside every project, or the copy recorded no path", async () => {
    const gone = await store(join(root, "nxsys", "plans", "hal-setup-guide.md"), "hal-setup-guide.md", join(root, "nxsys"));
    rmSync(join(root, "nxsys", "plans", "hal-setup-guide.md"));
    expect(await cardFileSource(gone)).toBeNull();
    const loose = await store(join(root, "loose.md"), "loose.md", root);
    expect(await cardFileSource(loose)).toBeNull();
    expect(await cardFileSource({})).toBeNull();
  });

  it("refuses what the editor refuses: a file in PPM's own folder, even in a registered project", async () => {
    const ppm = getPpmDir();
    mkdirSync(join(ppm, "probe"), { recursive: true });
    writeFileSync(join(ppm, "probe", "secret.md"), "# private\n");
    configService.set("projects", [{ name: "ppm-home", path: ppm }] as never);
    try {
      expect(await cardFileSource({ sourcePath: join(ppm, "probe", "secret.md") })).toBeNull();
    } finally {
      rmSync(join(ppm, "probe"), { recursive: true, force: true });
    }
  });
});

describe("GET /api/card-files/<id>/source", () => {
  it("answers the project file, and /info never carries the path", async () => {
    const f = await store(join(root, "nxsys", "plans", "hal-setup-guide.md"), "hal-setup-guide.md", join(root, "nxsys"));
    const body = await (await cardFileRoutes.request(`/${f.id}/source`)).json() as { data: { source: unknown } };
    expect(body.data.source).toEqual({ projectName: "nxsys", filePath: "plans/hal-setup-guide.md" });
    const info = await (await cardFileRoutes.request(`/${f.id}/info`)).text();
    expect(info).not.toContain("sourcePath");
    expect(info).not.toContain(root.replace(/\\/g, "\\\\"));
    expect((await cardFileRoutes.request(`/${"f".repeat(32)}/source`)).status).toBe(404);
  });

  it("answers null for a copy whose file is gone", async () => {
    const f = await store(join(root, "loose.md"), "loose.md", root);
    rmSync(join(root, "loose.md"));
    const body = await (await cardFileRoutes.request(`/${f.id}/source`)).json() as { data: { source: unknown } };
    expect(body.data.source).toBeNull();
  });
});

describe("POST /api/html-preview { cardFileId }", () => {
  const app = new Hono();
  const routes = createHtmlPreviewRoutes();
  app.route("/api/html-preview/content", routes.content);
  app.route("/api/html-preview", routes.api);
  const create = (body: unknown) => app.request("http://localhost/api/html-preview", {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  });

  it("serves the card's page alone, sandboxed, with the preview bridge", async () => {
    writeFileSync(join(root, "audit.html"), '<html><head></head><body><h1>Gap audit</h1><link rel="stylesheet" href="style.css"></body></html>');
    writeFileSync(join(root, "style.css"), "h1{color:red}");
    const f = await store(join(root, "audit.html"), "audit.html", root);
    const res = await create({ cardFileId: f.id });
    expect(res.status).toBe(200);
    const url = (await res.json() as { data: { url: string } }).data.url;
    expect(url).toEndWith("/audit.html");
    const page = await app.request(`http://localhost${url}?n=${"a".repeat(32)}`);
    expect(page.status).toBe(200);
    expect(page.headers.get("content-type")).toContain("text/html");
    expect(page.headers.get("content-security-policy")).toContain("sandbox allow-scripts");
    const html = await page.text();
    expect(html).toContain("<h1>Gap audit</h1>");
    expect(html).toContain("<script");
    // Nothing beside the page: the copy has no folder to read from.
    expect((await app.request(`http://localhost${url.replace(/audit\.html$/, "style.css")}`)).status).toBe(404);
  });

  it("refuses a card file that is not HTML, and an unknown id", async () => {
    const f = await store(join(root, "loose.md"), "loose.md", root);
    expect((await create({ cardFileId: f.id })).status).toBe(400);
    expect((await create({ cardFileId: "f".repeat(32) })).status).toBe(404);
  });
});
