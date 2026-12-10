/**
 * What Read on a card's file opens (`POST /api/card-files/<id>/open`, `card-file-open.ts`): a path
 * for the ordinary editor tab. The file itself while it is still there and the editor's read rules
 * allow it — relative to its (innermost) project, or absolute outside every project — else PPM's
 * copy, placed once under its own name in the chat uploads folder, the part of the PPM folder the
 * editor reads, and kept. A file in PPM's own folder, or a path since replaced by a link, is never
 * handed out, and `/info` never carries a path.
 */
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { cardFileRoutes } from "../../../src/server/routes/card-files.ts";
import { cardFileOpenTarget, viewFileName } from "../../../src/services/assistant-cards/card-file-open.ts";
import { cardFileViewDir, removeCardFile, storeCardFile, type StoredCardFile } from "../../../src/services/assistant-cards/card-files-store.ts";
import { assertReadPermitted } from "../../../src/services/fs-ops/fs-ops-read-write.service.ts";
import { configService } from "../../../src/services/config.service.ts";
import { getPpmDir } from "../../../src/services/ppm-dir.ts";

let root: string;
let previousProjects: ReturnType<typeof configService.get<"projects">>;
const stored: StoredCardFile[] = [];
const store = async (path: string, name: string) => {
  const f = await storeCardFile(path, name, root);
  stored.push(f);
  return f;
};

beforeAll(() => { previousProjects = [...configService.get("projects")]; });
afterAll(() => { configService.set("projects", previousProjects as never); });
beforeEach(() => {
  root = realpathSync(mkdtempSync(join(tmpdir(), "ppm-card-open-")));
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

describe("cardFileOpenTarget", () => {
  it("opens the file in its project while it is there, the innermost project when they nest", async () => {
    const guide = await store(join(root, "nxsys", "plans", "hal-setup-guide.md"), "hal-setup-guide.md");
    expect(await cardFileOpenTarget(guide)).toEqual({ projectName: "nxsys", filePath: "plans/hal-setup-guide.md" });
    const inner = await store(join(root, "nxsys", "plans", "inner", "note.md"), "note.md");
    expect(await cardFileOpenTarget(inner)).toEqual({ projectName: "plans-inner", filePath: "note.md" });
  });

  it("opens a file outside every project by its absolute path", async () => {
    const loose = await store(join(root, "loose.md"), "loose.md");
    expect(await cardFileOpenTarget(loose)).toEqual({ projectName: null, filePath: join(root, "loose.md") });
  });

  it("opens PPM's copy from the uploads folder once the file is gone, where the editor may read it", async () => {
    writeFileSync(join(root, "audit.html"), "<h1>Gap audit</h1>");
    const audit = await store(join(root, "audit.html"), "audit.html");
    rmSync(join(root, "audit.html"));
    const first = await cardFileOpenTarget(audit);
    expect(first.projectName).toBeNull();
    expect(first.filePath).toBe(join(cardFileViewDir(audit.id), "audit.html"));
    expect(readFileSync(first.filePath, "utf8")).toBe("<h1>Gap audit</h1>");
    expect(() => assertReadPermitted(first.filePath, realpathSync(first.filePath))).not.toThrow();
    // Made once: the second Read opens the same file.
    expect(await cardFileOpenTarget(audit)).toEqual(first);
    // Removing the card's copy removes the one the editor opened.
    await removeCardFile(audit.id);
    expect(existsSync(cardFileViewDir(audit.id))).toBe(false);
  });

  it("never hands out a file in PPM's own folder, even inside a registered project", async () => {
    const probe = join(getPpmDir(), "probe-card-open");
    mkdirSync(probe, { recursive: true });
    writeFileSync(join(probe, "secret.md"), "# private\n");
    try {
      const f = await store(join(probe, "secret.md"), "secret.md");
      configService.set("projects", [{ name: "ppm-home", path: getPpmDir() }] as never);
      const opened = await cardFileOpenTarget(f);
      expect(opened.projectName).toBeNull();
      expect(opened.filePath).toBe(join(cardFileViewDir(f.id), "secret.md"));
    } finally {
      rmSync(probe, { recursive: true, force: true });
    }
  });

  it("keeps the copy once made, an edit made to it in the editor included", async () => {
    writeFileSync(join(root, "plan.md"), "# card version\n");
    const plan = await store(join(root, "plan.md"), "plan.md");
    rmSync(join(root, "plan.md"));
    const { filePath } = await cardFileOpenTarget(plan);
    writeFileSync(filePath, "# edited in the editor, longer than before\n");
    expect((await cardFileOpenTarget(plan)).filePath).toBe(filePath);
    expect(readFileSync(filePath, "utf8")).toBe("# edited in the editor, longer than before\n");
  });

  it("serves two Reads at once from one copy, leaving no half-written file", async () => {
    writeFileSync(join(root, "both.csv"), "a,b\n1,2\n");
    const both = await store(join(root, "both.csv"), "both.csv");
    rmSync(join(root, "both.csv"));
    const [a, b] = await Promise.all([cardFileOpenTarget(both), cardFileOpenTarget(both)]);
    expect(a).toEqual(b);
    expect(readFileSync(a.filePath, "utf8")).toBe("a,b\n1,2\n");
    expect(readdirSync(cardFileViewDir(both.id))).toEqual(["both.csv"]);
  });

  it("opens the copy once the file's path is a link rather than the file the card took", async () => {
    writeFileSync(join(root, "elsewhere.md"), "# not the card's file\n");
    const linked = await store(join(root, "loose.md"), "loose.md");
    rmSync(join(root, "loose.md"));
    try {
      symlinkSync(join(root, "elsewhere.md"), join(root, "loose.md"));
    } catch {
      return; // No symlinks without privilege on this Windows host; the Docker run covers it.
    }
    const opened = await cardFileOpenTarget(linked);
    expect(opened).toEqual({ projectName: null, filePath: join(cardFileViewDir(linked.id), "loose.md") });
    expect(readFileSync(opened.filePath, "utf8")).toBe("# outside every project\n");
  });

  it("names the copy as a file any OS accepts", () => {
    expect(viewFileName("report: Q4?.html")).toBe("report_ Q4_.html");
    expect(viewFileName("dir/sub\\name.md")).toBe("name.md");
    expect(viewFileName("..")).toBe("file");
    expect(viewFileName("trailing. ")).toBe("trailing");
    expect(viewFileName("CON")).toBe("_CON");
    expect(viewFileName("nul.txt")).toBe("_nul.txt");
    expect(viewFileName("com1.log")).toBe("_com1.log");
    expect(viewFileName("console.md")).toBe("console.md");
  });
});

describe("POST /api/card-files/<id>/open", () => {
  it("answers the path to open, 404 for an unknown id; /info carries no path", async () => {
    const guide = await store(join(root, "nxsys", "plans", "hal-setup-guide.md"), "hal-setup-guide.md");
    const res = await cardFileRoutes.request(`/${guide.id}/open`, { method: "POST" });
    expect(((await res.json()) as { data: unknown }).data).toEqual({ projectName: "nxsys", filePath: "plans/hal-setup-guide.md" });
    expect((await cardFileRoutes.request(`/${"f".repeat(32)}/open`, { method: "POST" })).status).toBe(404);
    const info = await (await cardFileRoutes.request(`/${guide.id}/info`)).text();
    expect(info).not.toContain("sourcePath");
    expect(info).not.toContain("projectPath");
  });
});
