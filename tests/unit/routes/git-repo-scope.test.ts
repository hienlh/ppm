/**
 * `?repo=` scopes a git route to one repository inside the project.
 *
 * A workspace folder is often a container whose children are the repositories,
 * so the project path and the git root are different directories. The
 * parameter is resolved once in a middleware and replaces `projectPath`, which
 * every handler already reads.
 *
 * The validation is the part worth testing. A bad value must be a 400, never a
 * fallback to the project root: falling back runs the command one directory up
 * and answers with *a* history — the wrong one — which is indistinguishable
 * from a working feature until somebody acts on it.
 */
import { describe, it, expect, beforeAll, afterAll } from "bun:test";
import { Hono } from "hono";
import { mkdtempSync, mkdirSync, rmSync, symlinkSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gitRoutes } from "../../../src/server/routes/git.ts";
import { makeBrokenGitDir, makeFakeGitDir } from "../../helpers/fake-git-dir.ts";

type Env = { Variables: { projectPath: string; projectName: string } };

let project: string;
let outside: string;

function createApp(projectPath: string) {
  const app = new Hono<Env>();
  app.use("/*", async (c, next) => {
    c.set("projectPath", projectPath);
    c.set("projectName", "container");
    await next();
  });
  app.route("/git", gitRoutes);
  return app;
}

async function repos(query = ""): Promise<{ status: number; body: any }> {
  const res = await createApp(project).request(`/git/repos${query}`);
  return { status: res.status, body: await res.json() };
}

beforeAll(() => {
  project = mkdtempSync(join(tmpdir(), "ppm-scope-"));
  makeFakeGitDir(join(project, "frontend"));
  makeFakeGitDir(join(project, "backend"));
  mkdirSync(join(project, "docs"), { recursive: true });
  makeBrokenGitDir(join(project, "half-init"));
  outside = mkdtempSync(join(tmpdir(), "ppm-outside-"));
  makeFakeGitDir(outside);
});

afterAll(() => {
  rmSync(project, { recursive: true, force: true });
  rmSync(outside, { recursive: true, force: true });
});

describe("GET /git/repos", () => {
  it("lists the repositories under a project that is not one itself", async () => {
    const { status, body } = await repos();
    expect(status).toBe(200);
    expect(body.ok).toBe(true);
    expect(body.data.rootIsRepo).toBe(false);
    expect(body.data.repos.map((r: { relative: string }) => r.relative)).toEqual(["backend", "frontend"]);
  });
});

describe("the ?repo= scope guard", () => {
  it("scopes to a repository inside the project", async () => {
    const { status, body } = await repos(`?repo=${encodeURIComponent(join(project, "frontend"))}`);
    expect(status).toBe(200);
    expect(body.data.rootIsRepo).toBe(true);
    expect(body.data.repos[0].path).toBe(realpathSync(join(project, "frontend")));
  });

  it("refuses a repository outside the project", async () => {
    // A real repository, just not this project's — the parameter is not a way
    // to read any checkout on the host through a project you do have.
    const { status, body } = await repos(`?repo=${encodeURIComponent(outside)}`);
    expect(status).toBe(400);
    expect(body.error).toContain("outside the project");
  });

  it("refuses a traversal that resolves out of the project", async () => {
    const escape = join(project, "frontend", "..", "..");
    const { status, body } = await repos(`?repo=${encodeURIComponent(escape)}`);
    expect(status).toBe(400);
    expect(body.error).toContain("outside the project");
  });

  it("refuses a directory inside the project that is not a repository", async () => {
    const { status, body } = await repos(`?repo=${encodeURIComponent(join(project, "docs"))}`);
    expect(status).toBe(400);
    expect(body.error).toContain("not a git repository");
    // The code is what makes the browser stop asking, not the wording.
    expect(body.code).toBe("NOT_A_GIT_REPO");
  });

  it("refuses a folder whose `.git` git would reject", async () => {
    // `hooks/` and `description` only — what an interrupted `git init` leaves.
    const { status, body } = await repos(`?repo=${encodeURIComponent(join(project, "half-init"))}`);
    expect(status).toBe(400);
    expect(body.code).toBe("NOT_A_GIT_REPO");
  });

  it("refuses a sibling whose path merely starts with the project's", async () => {
    // `/tmp/ppm-scope-abc` must not accept `/tmp/ppm-scope-abc-evil`: the
    // containment test has to be on a path separator, not on a prefix.
    const sibling = `${project}-evil`;
    makeFakeGitDir(sibling);
    try {
      const { status, body } = await repos(`?repo=${encodeURIComponent(sibling)}`);
      expect(status).toBe(400);
      expect(body.error).toContain("outside the project");
    } finally {
      rmSync(sibling, { recursive: true, force: true });
    }
  });

  it("refuses a symlink inside the project that points out of it", async () => {
    // `resolve()` is purely textual, so `<project>/escape` *is* inside the
    // project as a string while git would run in whatever it points at. This
    // is the one case discovery cannot protect against, because the parameter
    // does not have to be a path discovery returned.
    const link = join(project, "escape");
    // `"junction"` rather than `"dir"`: a Windows symlink needs Developer Mode or
    // elevation, so the `"dir"` form makes this guard's own test red on the one
    // platform nobody can fix it on — and an ignored test guards nothing. The
    // type is ignored everywhere else.
    symlinkSync(outside, link, "junction");
    try {
      const { status, body } = await repos(`?repo=${encodeURIComponent(link)}`);
      expect(status).toBe(400);
      expect(body.error).toContain("outside the project");
    } finally {
      rmSync(link, { recursive: true, force: true });
    }
  });

  it("still accepts a symlink that stays inside the project", async () => {
    const link = join(project, "alias");
    symlinkSync(join(project, "frontend"), link, "junction");
    try {
      const { status, body } = await repos(`?repo=${encodeURIComponent(link)}`);
      expect(status).toBe(200);
      expect(body.data.rootIsRepo).toBe(true);
    } finally {
      rmSync(link, { recursive: true, force: true });
    }
  });

  it("leaves the project path alone when the parameter is absent", async () => {
    const { body } = await repos("");
    expect(body.data.root).toBe(project);
  });
});
