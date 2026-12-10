/**
 * Runs the real `scripts/release.sh` end to end in a scratch repository, with stand-ins for npm, gh,
 * the build steps (bun run …, bun build --compile), minisign and zip on PATH
 * (tests/fixtures/release-harness/fake-bin). Pushes and tags go to a scratch bare repository.
 *
 * Nothing here can reach the real registry, GitHub or origin: the stand-ins come first on PATH and
 * refuse to act without $HARNESS_STATE; the package is `private` under a name nobody owns; npm's
 * registry points at an unroutable address and gh's token is invalid, in case a stand-in were
 * ever skipped; and every test checks the stand-ins are the ones bash resolves.
 *
 * The scenarios are the ones npm's review ("Validating") produces, seen with 0.27.0:
 *   1. publish accepted, visible at once → tag + GitHub release
 *   2. visible only after a few checks → the script waits, then tags
 *   3. never visible within the wait → exit 75, no tag, archives kept for a resume
 *   4. a re-run meets 409 "previously staged": same commit → --resume-from=npm finishes it;
 *      another commit → it stops before tagging anything
 */
import { afterAll, describe, expect, it } from "bun:test";
import {
  chmodSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "../..");
const FAKE_BIN = join(ROOT, "tests/fixtures/release-harness/fake-bin");
const VERSION = "0.9.9";
const TAG = `v${VERSION}`;
const IS_WIN = process.platform === "win32";
const ARCHIVES = [
  "ppm-darwin-arm64.tar.gz", "ppm-darwin-x64.tar.gz", "ppm-linux-x64.tar.gz", "ppm-linux-arm64.tar.gz", "ppm-windows-x64.zip", "SHA256SUMS",
];

/** The real files release.sh runs or imports; copied as they are into the scratch repository. */
const REAL_FILES = [
  "scripts/release.sh",
  "scripts/release-channel.ts",
  "scripts/release-npm-publish.ts",
  "src/shared/semver.ts",
  "src/services/bun-runtime-advisory.ts",
];

/** Git Bash on Windows (a bare `bash` there can be WSL's); plain bash elsewhere. */
function findBash(): string {
  if (!IS_WIN) return "bash";
  const git = Bun.which("git");
  const candidates = [
    git ? resolve(dirname(git), "..", "bin", "bash.exe") : "",
    "C:/Program Files/Git/bin/bash.exe",
  ];
  const found = candidates.find((p) => p && existsSync(p));
  if (!found) throw new Error("Git Bash not found: the release harness needs it on Windows");
  return found;
}

const BASH = findBash();
const slash = (p: string) => p.replace(/\\/g, "/");
const sandboxes: string[] = [];

afterAll(() => {
  for (const dir of sandboxes) rmSync(dir, { recursive: true, force: true });
});

/**
 * The environment every git call and every release.sh run gets. No inherited GIT_* variable may
 * survive: git exports GIT_DIR to hooks, and a test run from a hook would otherwise commit into
 * the repository it was started from. The user's global and system git config are left out too
 * (hooks paths, url rewrites, signing).
 */
function cleanEnv(emptyGitConfig: string): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (v === undefined || /^path$/i.test(k) || /^GIT_/i.test(k) || /^PPM_RELEASE_/i.test(k) || /^GH_/i.test(k)) continue;
    env[k] = v;
  }
  env.PATH = process.env.PATH ?? process.env.Path ?? "";
  env.GIT_CONFIG_NOSYSTEM = "1";
  env.GIT_CONFIG_GLOBAL = emptyGitConfig;
  return env;
}

function git(env: Record<string, string>, cwd: string, ...args: string[]): string {
  const r = Bun.spawnSync(["git", ...args], { cwd, env, stdout: "pipe", stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")} failed: ${r.stderr.toString()}`);
  return r.stdout.toString().trim();
}

interface Sandbox {
  work: string;
  bare: string;
  state: string;
  logs: string;
  bin: string;
  env: Record<string, string>;
}

/** A scratch repository on `main`, pushed to a scratch bare `origin`, with the stand-ins installed. */
function makeSandbox(): Sandbox {
  const root = mkdtempSync(join(tmpdir(), "ppm-release-harness-"));
  sandboxes.push(root);
  const work = join(root, "work");
  const bare = join(root, "origin.git");
  const state = join(root, "state");
  const logs = join(root, "release-logs");
  const bin = join(root, "bin");
  for (const d of [work, state, logs, bin]) mkdirSync(d, { recursive: true });

  for (const rel of REAL_FILES) {
    mkdirSync(dirname(join(work, rel)), { recursive: true });
    copyFileSync(join(ROOT, rel), join(work, rel));
  }
  writeFileSync(join(work, "package.json"), JSON.stringify({
    name: "@ppm-release-harness/not-a-package",
    version: VERSION,
    private: true,
    dependencies: { "@anthropic-ai/claude-agent-sdk": "^0.3.322" },
  }, null, 2));
  writeFileSync(join(work, ".gitignore"), "dist/\n");
  mkdirSync(join(work, "assets/skills"), { recursive: true });
  writeFileSync(join(work, "assets/skills/README.md"), "harness\n");
  mkdirSync(join(work, "native/ppm-console-host/protocol"), { recursive: true });
  writeFileSync(join(work, "native/ppm-console-host/protocol/release-keys.txt"), "# harness key\nRWQharnessharnessharness\n");
  mkdirSync(join(work, "native/ppm-console-host/ui"), { recursive: true });
  writeFileSync(join(work, "native/ppm-console-host/ui/manifest.json"), "{}\n");
  writeFileSync(join(work, "native/ppm-console-host/ui/manifest.json.minisig"), "harness\n");

  const emptyGitConfig = join(root, "empty.gitconfig");
  writeFileSync(emptyGitConfig, "");
  const env = cleanEnv(slash(emptyGitConfig));

  git(env, root, "init", "-q", "--bare", "-b", "main", bare);
  git(env, work, "init", "-q", "-b", "main");
  // The scratch repository's own identity; with no global config there is no signing to switch off.
  git(env, work, "config", "user.name", "harness");
  git(env, work, "config", "user.email", "harness@example.invalid");
  git(env, work, "add", "-A");
  git(env, work, "commit", "-q", "-m", "harness: release under test");
  git(env, work, "remote", "add", "origin", bare);
  git(env, work, "push", "-q", "-u", "origin", "main");
  // Proof the commits went where they should: the scratch work tree's own repository.
  expect(slash(git(env, work, "rev-parse", "--show-toplevel")).toLowerCase()).toBe(slash(work).toLowerCase());

  for (const name of readdirSync(FAKE_BIN)) {
    copyFileSync(join(FAKE_BIN, name), join(bin, name));
    chmodSync(join(bin, name), 0o755);
  }
  // Bun.spawn resolves `npm` through PATHEXT on Windows, so the wait's registry checks need a .cmd
  // that runs the same stand-in.
  if (IS_WIN) writeFileSync(join(bin, "npm.cmd"), `@"${BASH}" "${slash(join(bin, "npm"))}" %*\r\n`);

  writeFileSync(join(state, "latest"), "0.9.8\n");

  env.PATH = `${bin}${IS_WIN ? ";" : ":"}${env.PATH}`;
  Object.assign(env, {
    HARNESS_STATE: slash(state),
    HARNESS_REAL_BUN: slash(process.execPath),
    PPM_RELEASE_LOG_DIR: slash(logs),
    PPM_RELEASE_NPM_WAIT_INTERVAL_S: "1",
    PPM_RELEASE_NPM_WAIT_MIN: "1",
    // Belt and braces: if a real npm or gh ever ran, it could reach nothing.
    npm_config_registry: "http://127.0.0.1:9/",
    NPM_CONFIG_REGISTRY: "http://127.0.0.1:9/",
    GH_TOKEN: "harness-invalid-token",
    GH_REPO: "harness/not-a-repo",
  });
  return { work, bare, state, logs, bin, env };
}

interface RunResult { code: number; out: string }

async function release(sb: Sandbox, args: string[] = [], extraEnv: Record<string, string> = {}): Promise<RunResult> {
  // Killed before the test's own timeout, so no release.sh outlives its test (or its sandbox).
  const proc = Bun.spawn([BASH, "scripts/release.sh", ...args], {
    cwd: sb.work, env: { ...sb.env, ...extraEnv }, stdout: "pipe", stderr: "pipe", stdin: "ignore",
    timeout: 100_000, killSignal: "SIGKILL",
  });
  const [out, err, code] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
  return { code, out: `${out}\n${err}` };
}

const read = (p: string) => (existsSync(p) ? readFileSync(p, "utf8") : "");
const lines = (p: string) => read(p).split("\n").filter(Boolean);
const publishes = (sb: Sandbox) => lines(join(sb.state, "publishes")).length;
const compiles = (sb: Sandbox) => lines(join(sb.state, "compiles")).length;
const npmViews = (sb: Sandbox) => lines(join(sb.state, "calls")).filter((l) => l.startsWith(`npm view @ppm-release-harness/not-a-package@${VERSION}`)).length;
const remoteTag = (sb: Sandbox) => {
  const r = Bun.spawnSync(["git", "rev-parse", "--verify", "--quiet", `refs/tags/${TAG}^{commit}`], { cwd: sb.bare, env: sb.env, stdout: "pipe" });
  return r.exitCode === 0 ? r.stdout.toString().trim() : null;
};
const ghRelease = (sb: Sandbox) => join(sb.state, "gh", TAG);
const ghAssets = (sb: Sandbox) => (existsSync(join(ghRelease(sb), "assets")) ? readdirSync(join(ghRelease(sb), "assets")).sort() : []);
const head = (sb: Sandbox) => git(sb.env, sb.work, "rev-parse", "HEAD");
/** The flags the GitHub release was created with, as words: `--latest` must not match `--latest=false`. */
const createdFlags = (sb: Sandbox) => read(join(ghRelease(sb), "created-with")).trim().split(/\s+/);

function stubsResolve(sb: Sandbox) {
  const r = Bun.spawnSync([BASH, "-c", "command -v npm gh bun minisign zip"], { env: sb.env, stdout: "pipe" });
  const found = r.stdout.toString().trim().split(/\r?\n/);
  // Every tool bash will call is the stand-in in this sandbox's bin/, never the real one.
  expect(found.map((p) => p.replace(/^.*ppm-release-harness-[^/]+/, ""))).toEqual(
    ["npm", "gh", "bun", "minisign", "zip"].map((t) => `/bin/${t}`),
  );
}

const T = 120_000;

describe("release.sh against stand-in npm and gh", () => {
  it("1. npm shows the version at once: binaries, then tag and GitHub release", async () => {
    const sb = makeSandbox();
    stubsResolve(sb);
    writeFileSync(join(sb.state, "review-after-publish"), "0");

    const r = await release(sb);
    expect(r.code, r.out).toBe(0);
    expect(publishes(sb)).toBe(1);
    expect(compiles(sb)).toBe(5);
    expect(remoteTag(sb)).toBe(head(sb));
    expect(ghAssets(sb)).toEqual([...ARCHIVES].sort());
    expect(createdFlags(sb)).toContain("--latest");
    expect(createdFlags(sb)).not.toContain("--prerelease");
    // The npm log of the publish is kept and named, and the uploaded commit recorded.
    const logLine = r.out.split("\n").find((l) => l.includes("npm log:"))!;
    expect(logLine).toBeDefined();
    const logPath = logLine.replace(/^.*npm log:\s*/, "").trim();
    expect(read(logPath)).toContain("http fetch PUT 200");
    expect(read(join(sb.logs, VERSION, "npm-submitted.env")).trim()).toBe(`NPM_SUBMITTED_COMMIT=${head(sb)}`);
    expect(r.out).toContain(`=== Done: ${TAG} (stable) ===`);
  }, T);

  it("2. npm 'Validating' for a few checks: the script waits, then tags", async () => {
    const sb = makeSandbox();
    stubsResolve(sb);
    writeFileSync(join(sb.state, "review-after-publish"), "3");

    const r = await release(sb);
    expect(r.code, r.out).toBe(0);
    expect(r.out).toContain("not visible yet (npm may still be validating it)");
    // One look before publishing, then 3 answers of E404 and the one that sees it.
    expect(npmViews(sb)).toBe(1 + 4);
    expect(publishes(sb)).toBe(1);
    expect(remoteTag(sb)).toBe(head(sb));
    expect(ghAssets(sb)).toEqual([...ARCHIVES].sort());
  }, T);

  it("3. still validating when the wait runs out: exit 75, no tag, no GitHub release, archives kept", async () => {
    const sb = makeSandbox();
    stubsResolve(sb);
    writeFileSync(join(sb.state, "review-after-publish"), "never");

    const r = await release(sb, [], { PPM_RELEASE_NPM_WAIT_MIN: "0" });
    expect(r.code, r.out).toBe(75);
    expect(r.out).toContain("npm đang duyệt (Validating)");
    expect(r.out).toContain("--resume-from=npm");
    expect(r.out).not.toContain("✗");
    expect(remoteTag(sb)).toBeNull();
    expect(git(sb.env, sb.work, "tag", "--list", TAG)).toBe("");
    expect(existsSync(ghRelease(sb))).toBe(false);
    expect(read(join(sb.work, "dist/ppm-release-archives.env"))).toContain(`ARCHIVES_COMMIT=${head(sb)}`);
    expect(compiles(sb)).toBe(5);
  }, T);

  describe("4. a re-run that meets 409 'previously staged'", () => {
    // The steps below continue one release in one sandbox, in order; each needs the one before.
    let sandbox: Sandbox | undefined;
    let commitA = "";
    let sumsAtA = "";
    const current = () => {
      if (!sandbox || !commitA) throw new Error("the first step of scenario 4 did not run or failed");
      return sandbox;
    };

    it("starts from a release left validating at commit A", async () => {
      const sb = makeSandbox();
      stubsResolve(sb);
      writeFileSync(join(sb.state, "review-after-publish"), "never");
      const r = await release(sb, [], { PPM_RELEASE_NPM_WAIT_MIN: "0" });
      expect(r.code, r.out).toBe(75);
      expect(read(join(sb.state, "published")).trim()).toBe(head(sb));
      sumsAtA = read(join(sb.work, "dist", "SHA256SUMS"));
      expect(sumsAtA).toContain("ppm-windows-x64.zip");
      sandbox = sb;
      commitA = head(sb);
    }, T);

    it("at another commit, a full re-run stops at the 409 before compiling or tagging", async () => {
      const sb = current();
      writeFileSync(join(sb.work, "assets/skills/README.md"), "harness, a later commit\n");
      git(sb.env, sb.work, "commit", "-q", "-am", "harness: a later commit");
      git(sb.env, sb.work, "push", "-q", "origin", "main");
      const commitB = head(sb);

      const r = await release(sb);
      expect(r.code, r.out).toBe(1);
      expect(r.out).toContain("đã nộp, đang duyệt");
      expect(r.out).toContain(`as uploaded from ${commitA.slice(0, 9)}, but HEAD is ${commitB.slice(0, 9)}`);
      expect(r.out).toContain(`git checkout ${commitA}`);
      expect(publishes(sb)).toBe(2); // the retry was the one that met the 409; none after it
      expect(compiles(sb)).toBe(5);  // nothing compiled at B
      expect(remoteTag(sb)).toBeNull();
      expect(existsSync(ghRelease(sb))).toBe(false);
    }, T);

    it("at another commit, --resume-from=npm refuses the archives built at A", async () => {
      const sb = current();
      const r = await release(sb, ["--resume-from=npm"]);
      expect(r.code, r.out).toBe(1);
      expect(r.out).toContain(`were built from ${commitA.slice(0, 9)}`);
      expect(publishes(sb)).toBe(2); // stopped at preflight
      expect(remoteTag(sb)).toBeNull();
    }, T);

    it("at commit A with no record of the upload, it stops and asks for confirmation", async () => {
      const sb = current();
      git(sb.env, sb.work, "checkout", "-q", commitA);
      const record = join(sb.logs, VERSION, "npm-submitted.env");
      renameSync(record, `${record}.away`);
      try {
        const r = await release(sb, ["--resume-from=npm"]);
        expect(r.code, r.out).toBe(1);
        expect(r.out).toContain("no record");
        expect(r.out).toContain("PPM_RELEASE_NPM_COMMIT");
        expect(remoteTag(sb)).toBeNull();
      } finally {
        renameSync(`${record}.away`, record);
      }
    }, T);

    it("at commit A, --resume-from=npm goes on past the 409, waits out the review and finishes", async () => {
      const sb = current();
      writeFileSync(join(sb.state, "review"), "2"); // two more 'Validating' answers, then visible
      const compilesBefore = compiles(sb);
      const r = await release(sb, ["--resume-from=npm"]);
      expect(r.code, r.out).toBe(0);
      expect(r.out).toContain("đã nộp, đang duyệt");
      expect(r.out).toContain(`It was uploaded from this commit (${commitA.slice(0, 9)})`);
      expect(r.out).toContain("not visible yet");
      expect(compiles(sb)).toBe(compilesBefore); // no binary compiled again
      expect(remoteTag(sb)).toBe(commitA);
      expect(ghAssets(sb)).toEqual([...ARCHIVES].sort());
      // The uploaded archives are the ones the first run built at A, not anything since.
      expect(read(join(ghRelease(sb), "assets", "SHA256SUMS"))).toBe(sumsAtA);
      expect(createdFlags(sb)).toContain("--latest");
    }, T);
  });

  it("5. npm cannot be reached while waiting: exit 69, no tag, and the publish is not called failed", async () => {
    const sb = makeSandbox();
    stubsResolve(sb);
    writeFileSync(join(sb.state, "review-after-publish"), "0");
    // Reachable for the publish, unreachable for every lookup: the shape of a network drop.
    writeFileSync(join(sb.state, "unreachable"), "");

    const r = await release(sb, [], { PPM_RELEASE_NPM_WAIT_MIN: "0" });
    expect(r.code, r.out).toBe(69);
    expect(r.out).toContain("could not reach npm");
    expect(r.out).toContain("ECONNREFUSED");
    expect(r.out).toContain("--resume-from=npm");
    expect(r.out).not.toContain("npm publish failed");
    expect(publishes(sb)).toBe(1);
    expect(remoteTag(sb)).toBeNull();
    expect(existsSync(ghRelease(sb))).toBe(false);
  }, T);

  it("the bun stand-in refuses anything but the release's own helpers", () => {
    const sb = makeSandbox();
    const r = Bun.spawnSync([BASH, "-c", "bun publish; echo \"exit=$?\""], { cwd: sb.work, env: sb.env, stdout: "pipe", stderr: "pipe" });
    expect(r.stdout.toString()).toContain("exit=97");
    expect(r.stderr.toString()).toContain("refusing an unexpected call");
  });
});
