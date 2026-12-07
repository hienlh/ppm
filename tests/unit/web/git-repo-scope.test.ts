/**
 * The UI's side of "this workspace folder is not the repository".
 */
import { describe, it, expect } from "bun:test";
import {
  resolveRepo,
  repoContainingFile,
  fileGitScope,
  needsPick,
  hasNoRepo,
  withRepoParam,
  repoRelativePath,
  projectRelativePath,
  commandRunsGit,
  repoScopeKey,
  isNotAGitRepoError,
  type GitRepoDiscovery,
} from "../../../src/web/lib/git-repo-scope.ts";
import { ApiError } from "../../../src/web/lib/api-client.ts";

const ROOT: GitRepoDiscovery = {
  root: "/ws/one",
  rootIsRepo: true,
  repos: [{ path: "/ws/one", name: "one", relative: "." }],
};

const TWO: GitRepoDiscovery = {
  root: "/ws",
  rootIsRepo: false,
  repos: [
    { path: "/ws/backend", name: "backend", relative: "backend" },
    { path: "/ws/frontend", name: "frontend", relative: "frontend" },
  ],
};

const ONE_SUB: GitRepoDiscovery = {
  root: "/ws",
  rootIsRepo: false,
  repos: [{ path: "/ws/frontend", name: "frontend", relative: "frontend" }],
};

const NONE: GitRepoDiscovery = { root: "/ws", rootIsRepo: false, repos: [] };

describe("resolveRepo", () => {
  it("uses the project root when the root is a repository", () => {
    expect(resolveRepo(ROOT, undefined)?.relative).toBe(".");
    // A stale choice from another project cannot override it.
    expect(resolveRepo(ROOT, "/ws/one/sub")?.relative).toBe(".");
  });

  it("chooses a single candidate without asking", () => {
    // A picker offering one option is a click that cannot go any other way.
    expect(resolveRepo(ONE_SUB, undefined)?.name).toBe("frontend");
    expect(needsPick(ONE_SUB, undefined)).toBe(false);
  });

  it("waits for a choice when there are several", () => {
    expect(resolveRepo(TWO, undefined)).toBeNull();
    expect(needsPick(TWO, undefined)).toBe(true);
    expect(resolveRepo(TWO, "/ws/frontend")?.name).toBe("frontend");
    expect(needsPick(TWO, "/ws/frontend")).toBe(false);
  });

  it("ignores a remembered repository that is no longer there", () => {
    // The choice is device-local and outlives the directory; falling back to a
    // picker is right, silently using the first one is not.
    expect(resolveRepo(TWO, "/ws/deleted")).toBeNull();
    expect(needsPick(TWO, "/ws/deleted")).toBe(true);
  });

  it("says when there is no repository anywhere under the project", () => {
    expect(hasNoRepo(NONE)).toBe(true);
    expect(needsPick(NONE, undefined)).toBe(false);
    expect(resolveRepo(NONE, undefined)).toBeNull();
    expect(hasNoRepo(ROOT)).toBe(false);
    expect(hasNoRepo(undefined)).toBe(false);
  });

  it("resolves to null before the answer arrives", () => {
    expect(resolveRepo(undefined, "/ws/frontend")).toBeNull();
    expect(needsPick(undefined, undefined)).toBe(false);
  });
});

describe("repoContainingFile", () => {
  it("finds the checkout a file lives in, with nothing chosen", () => {
    // The container case: several repositories, no pick made. Blame used to run
    // git in the container itself here and get "not a git repository".
    expect(needsPick(TWO, undefined)).toBe(true);
    expect(repoContainingFile(TWO, "backend/src/a.ts")?.relative).toBe("backend");
    expect(repoContainingFile(TWO, "./frontend/src/b.tsx")?.relative).toBe("frontend");
  });

  it("ignores the repository picked for the panels", () => {
    // A file has one repository whatever Source Control is looking at.
    expect(resolveRepo(TWO, "/ws/frontend")?.relative).toBe("frontend");
    expect(repoContainingFile(TWO, "backend/src/a.ts")?.relative).toBe("backend");
  });

  it("does not match a sibling that merely shares a prefix", () => {
    expect(repoContainingFile(TWO, "backend-old/a.ts")).toBeNull();
  });

  it("is null for a file under no repository, and before discovery answers", () => {
    expect(repoContainingFile(TWO, "docs/readme.md")).toBeNull();
    expect(repoContainingFile(NONE, "a.ts")).toBeNull();
    expect(repoContainingFile(undefined, "backend/a.ts")).toBeNull();
  });

  it("is the root when the project is the repository", () => {
    expect(repoContainingFile(ROOT, "src/a.ts")?.relative).toBe(".");
  });

  it("prefers the innermost repository", () => {
    const nested: GitRepoDiscovery = {
      root: "/ws",
      rootIsRepo: false,
      repos: [
        { path: "/ws/apps", name: "apps", relative: "apps" },
        { path: "/ws/apps/web", name: "web", relative: "apps/web" },
      ],
    };
    expect(repoContainingFile(nested, "apps/web/src/a.ts")?.relative).toBe("apps/web");
    expect(repoContainingFile(nested, "apps/api/a.ts")?.relative).toBe("apps");
  });
});

describe("fileGitScope", () => {
  it("scopes to the file's own repository", () => {
    expect(fileGitScope(TWO, "backend/src/a.ts")).toEqual({ repo: TWO.repos[0]!, path: "src/a.ts" });
  });

  it("goes out unscoped when discovery found no repository at all", () => {
    // A project folder inside a repository: git run there finds the enclosing one.
    expect(fileGitScope(NONE, "./src/a.ts")).toEqual({ repo: null, path: "src/a.ts" });
  });

  it("keeps a root repository's file path as it is", () => {
    expect(fileGitScope(ROOT, "src/a.ts")).toEqual({ repo: ROOT.repos[0]!, path: "src/a.ts" });
  });

  it("is null outside every repository found, and undefined before discovery", () => {
    expect(fileGitScope(TWO, "docs/readme.md")).toBeNull();
    expect(fileGitScope(undefined, "backend/a.ts")).toBeUndefined();
  });
});

describe("withRepoParam", () => {
  it("leaves a single-repo project's URL exactly as it was", () => {
    // Nothing about the common case may regress on this path.
    const url = "/api/project/one/git/status";
    expect(withRepoParam(url, ROOT.repos[0]!)).toBe(url);
    expect(withRepoParam(url, null)).toBe(url);
  });

  it("adds the parameter with the right separator", () => {
    const repo = TWO.repos[1]!;
    expect(withRepoParam("/git/status", repo)).toBe("/git/status?repo=%2Fws%2Ffrontend");
    expect(withRepoParam("/git/graph?max=50", repo)).toBe("/git/graph?max=50&repo=%2Fws%2Ffrontend");
  });
});

describe("repoRelativePath", () => {
  it("strips the repository's prefix", () => {
    const repo = TWO.repos[1]!;
    expect(repoRelativePath("frontend/src/a.ts", repo)).toBe("src/a.ts");
    expect(repoRelativePath("./frontend/src/a.ts", repo)).toBe("src/a.ts");
  });

  it("passes a path through when the repository is the project root", () => {
    expect(repoRelativePath("src/a.ts", ROOT.repos[0]!)).toBe("src/a.ts");
    expect(repoRelativePath("src/a.ts", null)).toBe("src/a.ts");
  });

  it("refuses a file outside the chosen repository", () => {
    // `git blame -- ../docs/x.md` does not fail usefully: it reports the file
    // as untracked and the annotation shows nothing rather than saying why.
    const repo = TWO.repos[1]!;
    expect(repoRelativePath("docs/x.md", repo)).toBeNull();
    expect(repoRelativePath("backend/src/a.ts", repo)).toBeNull();
    // A sibling whose name merely starts the same must not slip through.
    expect(repoRelativePath("frontend-old/src/a.ts", repo)).toBeNull();
  });

  it("maps the repository's own directory to the empty path", () => {
    expect(repoRelativePath("frontend", TWO.repos[1]!)).toBe("");
  });
});

describe("projectRelativePath", () => {
  it("puts a path git reported back into the project's terms", () => {
    // `git status` inside the repository names files relative to *it*, and a
    // tab's filePath is relative to the project — so opening a changed file
    // without this lands one directory too high on an empty buffer.
    const repo = TWO.repos[1]!;
    expect(projectRelativePath("src/a.ts", repo)).toBe("frontend/src/a.ts");
    expect(projectRelativePath("./src/a.ts", repo)).toBe("frontend/src/a.ts");
    expect(projectRelativePath("", repo)).toBe("frontend");
  });

  it("round-trips with repoRelativePath", () => {
    const repo = TWO.repos[1]!;
    for (const file of ["src/a.ts", "README.md", "a/b/c.txt"]) {
      expect(repoRelativePath(projectRelativePath(file, repo), repo)).toBe(file);
    }
  });

  it("is the identity when the repository is the project root", () => {
    expect(projectRelativePath("src/a.ts", ROOT.repos[0]!)).toBe("src/a.ts");
    expect(projectRelativePath("src/a.ts", null)).toBe("src/a.ts");
  });
});

describe("commandRunsGit", () => {
  it("re-points the git views and nothing else", () => {
    // Every dispatch site hands over one path. A git view has to be given the
    // repository; any other extension was told about a workspace folder and
    // still wants that, so the rewrite is opt-in by namespace.
    expect(commandRunsGit("git-graph.view")).toBe(true);
    expect(commandRunsGit("git-graph.fileHistory")).toBe(true);
    expect(commandRunsGit("hello-world.open")).toBe(false);
    expect(commandRunsGit("")).toBe(false);
  });
});

describe("remembering 'not a git repository'", () => {
  it("keys unscoped and root-scoped calls together, since they build one URL", () => {
    expect(repoScopeKey(null)).toBe(".");
    expect(repoScopeKey(ROOT.repos[0]!)).toBe(".");
    expect(repoScopeKey(TWO.repos[0]!)).toBe("/ws/backend");
  });

  it("recognises the server's answer by its code, not its wording", () => {
    const refused = new ApiError("This folder is not a git repository.", 409, { ok: false, code: "NOT_A_GIT_REPO" });
    expect(isNotAGitRepoError(refused)).toBe(true);
    // Any other failure — a 500, a network error, a different 409 — is asked again.
    expect(isNotAGitRepoError(new ApiError("fatal: not a git repository", 500, { ok: false }))).toBe(false);
    expect(isNotAGitRepoError(new Error("Failed to fetch"))).toBe(false);
    expect(isNotAGitRepoError(null)).toBe(false);
  });
});
