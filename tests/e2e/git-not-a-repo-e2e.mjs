// A project that is not a git repository, end to end, on the production Vite bundle against the
// real app and real git (tests/e2e/fixtures/git-not-a-repo-server.ts):
//   1. a folder with a half-made `.git` (`hooks/` + `description`, what an interrupted `git init`
//      leaves) is never asked for its status: discovery no longer calls it a repository;
//   2. a folder discovery does take for a repository but git refuses (a `.git` whose HEAD is junk)
//      is asked once, answered 409 NOT_A_GIT_REPO, and never asked again;
//   3. both show Source Control's "no git repository" state and Source Control does not poll them;
//   4. a real repository is polled and listed exactly as before;
//   and no git request anywhere is answered with a 500.
//
//   PPM_PLAYWRIGHT_MODULE=/path/to/playwright-core/index.mjs node tests/e2e/git-not-a-repo-e2e.mjs
//
// PPM_GIT_WEB_DIR=<dir> serves that build instead of building one; PPM_GIT_ARTIFACTS=<dir> keeps the
// screenshots and the request log. Run it in the capped image (tests/e2e/docker/Dockerfile).
import { spawn } from "node:child_process";
import { mkdtemp, mkdir, writeFile } from "node:fs/promises";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { createServer } from "node:net";
import assert from "node:assert/strict";

const sandbox = await mkdtemp(join(tmpdir(), "ppm-git-e2e-"));
const artifacts = process.env.PPM_GIT_ARTIFACTS ? resolve(process.env.PPM_GIT_ARTIFACTS) : join(sandbox, "artifacts");
const ppm = join(sandbox, "ppm"), home = join(sandbox, "home");
const projects = { halfInit: join(sandbox, "half-init"), fooled: join(sandbox, "fooled"), repo: join(sandbox, "repo") };
const DOT_GIT = "." + "git";
await Promise.all([artifacts, ppm, home, ...Object.values(projects)].map((p) => mkdir(p, { recursive: true })));

// 1. What the user's folder had: hooks and a description, no HEAD, objects or refs.
await mkdir(join(projects.halfInit, DOT_GIT, "hooks"), { recursive: true });
await writeFile(join(projects.halfInit, DOT_GIT, "description"), "Unnamed repository\n");
await writeFile(join(projects.halfInit, "report.xlsx"), "not really a spreadsheet\n");
// 2. Everything discovery looks for, and a HEAD git cannot read.
await mkdir(join(projects.fooled, DOT_GIT, "objects"), { recursive: true });
await mkdir(join(projects.fooled, DOT_GIT, "refs"), { recursive: true });
await writeFile(join(projects.fooled, DOT_GIT, "HEAD"), "garbage\n");
await writeFile(join(projects.fooled, "notes.txt"), "notes\n");

async function command(cmd, args, opts = {}) {
  const child = spawn(cmd, args, { cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"], ...opts });
  let log = ""; child.stdout.on("data", (s) => log += s); child.stderr.on("data", (s) => log += s);
  const code = await new Promise((done, reject) => { child.on("exit", done); child.on("error", reject); });
  if (code) throw new Error(`${cmd} ${args.join(" ")} exited ${code}: ${log}`);
  return log;
}

// 4. A real repository with one commit and one untracked file.
const git = (...args) => command("git", ["-c", "user.name=T", "-c", "user.email=t@example.com", ...args], { cwd: projects.repo });
await git("init", "-q", "-b", "main");
await writeFile(join(projects.repo, "README.md"), "# repo\n");
await git("add", "README.md");
await git("commit", "-q", "-m", "first");
await writeFile(join(projects.repo, "todo-untracked.txt"), "later\n");

let webDir = process.env.PPM_GIT_WEB_DIR;
if (!webDir) {
  webDir = join(sandbox, "web");
  await writeFile(join(artifacts, "build.log"), await command("bun", ["node_modules/vite/bin/vite.js", "build", "--outDir", webDir]));
}

const listener = createServer(); await new Promise((r) => listener.listen(0, "127.0.0.1", r));
const port = listener.address().port; await new Promise((r) => listener.close(r));
const web = `http://127.0.0.1:${port}`;
const env = { ...process.env, PPM_HOME: ppm, HOME: home, USERPROFILE: home, PPM_HTML_TEST_REAL_HOME: homedir(), PPM_HTML_TEST_PORT: String(port), PPM_GIT_WEB_DIR: webDir };
delete env.PPM_ALLOW_PROD_DB;
const backend = spawn("bun", ["tests/e2e/fixtures/git-not-a-repo-server.ts"], { env, cwd: process.cwd(), stdio: ["ignore", "pipe", "pipe"] });
let serverLog = ""; backend.stdout.on("data", (s) => serverLog += s); backend.stderr.on("data", (s) => serverLog += s);

async function until(label, fn, timeout = 30000) {
  const start = Date.now();
  let last;
  while (Date.now() - start < timeout) {
    try { last = await fn(); if (last) return last; } catch (e) { last = e; }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`Timeout: ${label} (last: ${last instanceof Error ? last.message : JSON.stringify(last)})`);
}
async function api(path, init = {}) {
  const response = await fetch(web + path, { ...init, headers: { "Content-Type": "application/json" } });
  const body = await response.json(); assert(response.ok, `${path}: ${JSON.stringify(body)}`); return body;
}
const requests = async () => (await api("/__git-test/requests")).requests;
const of = (all, project, route) => all.filter((r) => r.project === project && r.route === route);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const results = [];
const record = (name) => { results.push(name); console.log(`PASS ${name}`); };
let browser;
let exitCode = 0;

try {
  await until("fixture healthy", async () => (await fetch(`${web}/api/health`)).ok, 60000);
  const NAMES = { halfInit: "half-init", fooled: "fooled", repo: "repo" };
  for (const [key, name] of Object.entries(NAMES)) {
    await api("/api/projects", { method: "POST", body: JSON.stringify({ name, path: projects[key] }) });
  }

  const modulePath = process.env.PPM_PLAYWRIGHT_MODULE;
  const pw = modulePath ? await import(pathToFileURL(modulePath).href) : await import("playwright");
  browser = await pw.chromium.launch({ headless: true, executablePath: process.env.PPM_PLAYWRIGHT_EXECUTABLE || undefined });
  const onboarding = () => {
    if (window.top !== window) return;
    localStorage.setItem("ppm-onboarding-v1", JSON.stringify({ version: 1, status: "dismissed", familiarity: null, goal: null, currentStep: null, completed: [], skipped: [], projectName: null, sessionId: null }));
  };
  const pages = {};
  const pageErrors = [];
  for (const [key, name] of Object.entries(NAMES)) {
    const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, serviceWorkers: "block" });
    await ctx.addInitScript(onboarding);
    const page = await ctx.newPage();
    page.on("pageerror", (e) => pageErrors.push(`${name}: ${e}`));
    await page.goto(`${web}/project/${name}`);
    pages[key] = page;
  }

  // ── 1, 2, 4. The background status poller (10 s) over two and a half intervals ────────────────
  const POLL_WINDOW_MS = 26_000;
  const started = Date.now();
  await until("the repository's first status read", async () => of(await requests(), NAMES.repo, "status").length >= 1, 30000);
  await sleep(Math.max(0, POLL_WINDOW_MS - (Date.now() - started)));
  let all = await requests();

  assert.equal(of(all, NAMES.halfInit, "status").length, 0, `half-init status reads: ${JSON.stringify(of(all, NAMES.halfInit, "status"))}`);
  const halfRepos = of(all, NAMES.halfInit, "repos");
  assert.ok(halfRepos.length >= 1 && halfRepos.every((r) => r.status === 200), `half-init discovery: ${JSON.stringify(halfRepos)}`);
  record("a half-made .git is not taken for a repository, so its status is never asked");

  const fooledStatus = of(all, NAMES.fooled, "status");
  assert.equal(fooledStatus.length, 1, `fooled status reads over ${POLL_WINDOW_MS} ms: ${JSON.stringify(fooledStatus)}`);
  assert.equal(fooledStatus[0].status, 409);
  record("a folder git refuses is asked once, answered 409, and not asked again");

  const repoStatus = of(all, NAMES.repo, "status");
  assert.ok(repoStatus.length >= 2, `repo status reads over ${POLL_WINDOW_MS} ms: ${repoStatus.length}`);
  assert.ok(repoStatus.every((r) => r.status === 200), JSON.stringify(repoStatus));
  record("a real repository is still polled, every read a 200");

  // ── 3, 4. Source Control ──────────────────────────────────────────────────────────────────────
  // The rail's section button carries its label in a hover span, not in an aria-label.
  for (const page of Object.values(pages)) {
    await page.locator("button").filter({ has: page.locator("span", { hasText: /^Git$/ }) }).first().click();
  }
  for (const key of ["halfInit", "fooled"]) {
    await pages[key].getByText("No git repository in this project", { exact: false }).first().waitFor({ timeout: 15000 });
    await pages[key].screenshot({ path: join(artifacts, `${NAMES[key]}-source-control.png`) });
  }
  record("Source Control shows the no-repository state for both");
  await pages.repo.getByText("todo-untracked.txt", { exact: false }).first().waitFor({ timeout: 15000 });
  await pages.repo.screenshot({ path: join(artifacts, "repo-source-control.png") });
  record("Source Control lists a real repository's changes");

  const sourceControlOpened = Date.now();
  await sleep(12_000); // more than two of Source Control's 5 s reads
  all = await requests();
  const since = (rows) => rows.filter((r) => r.at >= sourceControlOpened);
  assert.equal(of(all, NAMES.halfInit, "changes").length, 0, JSON.stringify(of(all, NAMES.halfInit, "changes")));
  assert.equal(of(all, NAMES.fooled, "changes").length, 0, JSON.stringify(of(all, NAMES.fooled, "changes")));
  assert.equal(of(all, NAMES.fooled, "status").length, 1, JSON.stringify(of(all, NAMES.fooled, "status")));
  record("Source Control does not poll either folder");
  const repoChanges = since(of(all, NAMES.repo, "changes"));
  assert.ok(repoChanges.length >= 2 && repoChanges.every((r) => r.status === 200), JSON.stringify(repoChanges));
  record("Source Control still polls a real repository, every read a 200");

  const failures = all.filter((r) => r.status >= 500);
  assert.deepEqual(failures, [], `git requests answered with a server error: ${JSON.stringify(failures)}`);
  record("no git request was answered with a 500");
  assert.deepEqual(pageErrors, [], `page errors: ${pageErrors.join("\n")}`);

  await writeFile(join(artifacts, "git-requests.json"), JSON.stringify(all, null, 2));
  console.log(`\n${results.length} checks passed`);
} catch (e) {
  exitCode = 1;
  console.error(`FAIL ${e instanceof Error ? e.stack : e}`);
  console.error(`--- fixture log (tail) ---\n${serverLog.slice(-4000)}`);
  try { await writeFile(join(artifacts, "git-requests.json"), JSON.stringify(await requests(), null, 2)); } catch { /* fixture gone */ }
} finally {
  await browser?.close().catch(() => {});
  backend.kill();
  console.log(`artifacts: ${artifacts}`);
  process.exit(exitCode);
}
