/**
 * A project folder that is not a git repository gets a clear answer, never a 500.
 *
 * One project with a half-made `.git` (`hooks/` and `description`, nothing else) made
 * the UI ask `/git/status` every ten seconds; git answered "not a git repository" and
 * every route turned that into a 500 — over two thousand server errors a day from one
 * open tab, drowning the beta's real ones. Git really runs here: the point is what the
 * routes do with git's own answer.
 */
import { describe, it, expect, beforeAll, afterAll } from "bun:test";
import { Hono } from "hono";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gitRoutes } from "../../../src/server/routes/git.ts";
import { gitFailure } from "../../../src/server/routes/git-route-errors.ts";
import { NOT_A_GIT_REPO_CODE } from "../../../src/shared/git-not-a-repo.ts";
import { makeBrokenGitDir } from "../../helpers/fake-git-dir.ts";

type Env = { Variables: { projectPath: string; projectName: string } };

let scratch: string;
let halfInit: string;
let plain: string;
let repo: string;

function app(projectPath: string) {
  const a = new Hono<Env>();
  a.use("/*", async (c, next) => {
    c.set("projectPath", projectPath);
    c.set("projectName", "demo");
    await next();
  });
  a.route("/git", gitRoutes);
  return a;
}

async function get(projectPath: string, path: string): Promise<{ status: number; body: any }> {
  const res = await app(projectPath).request(`/git${path}`);
  return { status: res.status, body: await res.json() };
}

function git(cwd: string, ...args: string[]): void {
  const r = Bun.spawnSync(["git", "-c", "user.name=T", "-c", "user.email=t@example.com", ...args], { cwd });
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
}

beforeAll(() => {
  scratch = mkdtempSync(join(tmpdir(), "ppm-not-a-repo-"));
  // The scratch folder must not sit inside some repository, or git would find that one.
  const probe = Bun.spawnSync(["git", "rev-parse", "--show-toplevel"], { cwd: scratch });
  if (probe.exitCode === 0) throw new Error(`tmpdir is inside a repository: ${probe.stdout.toString()}`);

  halfInit = join(scratch, "half-init");
  mkdirSync(halfInit);
  makeBrokenGitDir(halfInit);
  writeFileSync(join(halfInit, "notes.xlsx"), "not really a spreadsheet\n");

  plain = join(scratch, "plain");
  mkdirSync(plain);
  writeFileSync(join(plain, "a.txt"), "a\n");

  repo = join(scratch, "repo");
  mkdirSync(repo);
  git(repo, "init", "-q", "-b", "main");
  writeFileSync(join(repo, "a.txt"), "one\ntwo\n");
  git(repo, "add", "a.txt");
  git(repo, "commit", "-q", "-m", "first");
  writeFileSync(join(repo, "b.txt"), "untracked\n");
});

afterAll(() => {
  rmSync(scratch, { recursive: true, force: true });
});

describe("a folder git does not recognise", () => {
  for (const [label, dir] of [["a half-made .git", () => halfInit], ["no .git at all", () => plain]] as const) {
    it(`answers /git/status with 409 NOT_A_GIT_REPO for ${label}`, async () => {
      const { status, body } = await get(dir(), "/status");
      expect(status).toBe(409);
      expect(body.ok).toBe(false);
      expect(body.code).toBe(NOT_A_GIT_REPO_CODE);
      expect(body.error).toBe("This folder is not a git repository.");
      // git's own words are kept beside the plain message.
      expect(body.detail).toContain("not a git repository (or any");
    });

    it(`answers /git/blame the same way for ${label}`, async () => {
      const { status, body } = await get(dir(), "/blame?path=notes.xlsx");
      expect(status).toBe(409);
      expect(body.code).toBe(NOT_A_GIT_REPO_CODE);
    });

    it(`answers /git/changes the same way for ${label}`, async () => {
      // Source Control's own five-second read goes through the same helper.
      const { status, body } = await get(dir(), "/changes");
      expect(status).toBe(409);
      expect(body.code).toBe(NOT_A_GIT_REPO_CODE);
    });
  }

  it("discovery no longer calls a half-made .git a repository", async () => {
    // This is what told the UI to poll in the first place.
    const { status, body } = await get(halfInit, "/repos");
    expect(status).toBe(200);
    expect(body.data.rootIsRepo).toBe(false);
    expect(body.data.repos).toEqual([]);
  });
});

describe("a real repository is unchanged", () => {
  it("answers /git/status with the status", async () => {
    const { status, body } = await get(repo, "/status");
    expect(status).toBe(200);
    expect(body.ok).toBe(true);
    expect(body.data.current).toBe("main");
    expect(body.data.untracked).toContain("b.txt");
  });

  it("answers /git/blame with the blame", async () => {
    const { status, body } = await get(repo, "/blame?path=a.txt");
    expect(status).toBe(200);
    expect(body.ok).toBe(true);
  });

  it("is still discovered as the project root", async () => {
    const { body } = await get(repo, "/repos");
    expect(body.data.rootIsRepo).toBe(true);
  });
});

describe("gitFailure", () => {
  const route = (error: unknown) => {
    const a = new Hono();
    a.get("/", (c) => gitFailure(c, error));
    return a;
  };

  it("keeps any other git failure a 500 carrying git's message", async () => {
    const res = await route(new Error("fatal: unable to access remote")).request("/");
    expect(res.status).toBe(500);
    const body = await res.json();
    expect(body.error).toBe("fatal: unable to access remote");
    expect(body.code).toBeUndefined();
  });

  it("recognises the search stopping at a filesystem boundary", async () => {
    const res = await route(new Error("fatal: not a git repository (or any parent up to mount point /mnt)\nStopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).")).request("/");
    expect(res.status).toBe(409);
  });

  it("keeps a submodule's missing git directory a 500: the repository itself is fine", async () => {
    const res = await route(new Error("fatal: not a git repository: s/../.git/modules/s")).request("/");
    expect(res.status).toBe(500);
    expect((await res.json()).error).toBe("fatal: not a git repository: s/../.git/modules/s");
  });
});

describe("a valid repository whose submodule lost its git directory", () => {
  // `git status` fails there with "not a git repository: s/../.git/modules/s", yet the
  // repository works: calling the project "not a repository" would stop every poll on it.
  let superproject: string;
  beforeAll(() => {
    const lib = join(scratch, "lib");
    mkdirSync(lib);
    git(lib, "init", "-q", "-b", "main");
    writeFileSync(join(lib, "x.txt"), "x\n");
    git(lib, "add", "x.txt");
    git(lib, "commit", "-q", "-m", "lib");
    superproject = join(scratch, "super");
    mkdirSync(superproject);
    git(superproject, "init", "-q", "-b", "main");
    writeFileSync(join(superproject, "a.txt"), "a\n");
    git(superproject, "add", "a.txt");
    git(superproject, "-c", "protocol.file.allow=always", "submodule", "add", "-q", lib, "s");
    git(superproject, "commit", "-q", "-m", "with submodule");
    rmSync(join(superproject, ".git", "modules", "s"), { recursive: true, force: true });
  });

  it("is still discovered as a repository", async () => {
    const { body } = await get(superproject, "/repos");
    expect(body.data.rootIsRepo).toBe(true);
  });

  it("answers /git/status with git's own error, not NOT_A_GIT_REPO", async () => {
    const { status, body } = await get(superproject, "/status");
    expect(status).toBe(500);
    expect(body.code).toBeUndefined();
    expect(body.error).toContain("modules");
  });

  it("still answers /git/blame", async () => {
    const { status, body } = await get(superproject, "/blame?path=a.txt");
    expect(status).toBe(200);
    expect(body.ok).toBe(true);
  });
});
