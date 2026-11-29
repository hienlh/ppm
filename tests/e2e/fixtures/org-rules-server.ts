/**
 * Real-route fixture for the Rules screen (tests/e2e/org-rules-e2e.mjs): an isolated install with
 * the agent org chart on, one project with a manager chat, a department, one agent under the
 * manager and two chats the agent started, rules in every layer (one line an AI added to the
 * project's) and a change an AI held on the manager's own layer. No AI provider, no tunnel, no
 * production home.
 *
 * Its own routes (`/__org-rules-test/*`) only read what the browser cannot see: the ids it seeded
 * and the stored layers, their history and the old manager columns, so a run can check that what
 * the screen did reached the database.
 */
import { createHash } from "node:crypto";
import { existsSync, realpathSync } from "node:fs";
import { resolve } from "node:path";

const canonical = (path: string) => realpathSync(path).replace(/\\/g, "/").toLowerCase();
const ppmHome = process.env.PPM_HOME, sandboxHome = process.env.HOME;
const profile = process.env.USERPROFILE, realHomePath = process.env.PPM_HTML_TEST_REAL_HOME;
if (!ppmHome || !sandboxHome || !profile || !realHomePath) throw new Error("Fixture requires isolated PPM_HOME, HOME, USERPROFILE and the parent's real home.");
const realHome = canonical(realHomePath), privateHome = canonical(sandboxHome), privatePpm = canonical(ppmHome);
if (privateHome === realHome || canonical(profile) !== privateHome || privatePpm === realHome ||
    privatePpm === `${realHome}/.ppm` || privatePpm.startsWith(`${realHome}/.ppm/`)) {
  throw new Error("Refusing the production home or PPM directory");
}
if (existsSync(resolve(ppmHome, "ppm.db"))) throw new Error("Fixture requires an empty PPM_HOME");
if (process.argv.includes("__serve__") || process.env.PPM_ALLOW_PROD_DB) throw new Error("Production flags are forbidden");
const port = Number(process.env.PPM_HTML_TEST_PORT);
if (!Number.isInteger(port) || port < 1024 || port > 65535 || [3211, 3212, 3213, 3214, 8080, 8081].includes(port)) throw new Error("Invalid fixture port");
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY", "CURSOR_API_KEY"]) delete process.env[key];
process.env.CLAUDE_CONFIG_DIR = resolve(sandboxHome, ".claude");
process.env.CODEX_HOME = resolve(sandboxHome, ".codex");
const projectPath = resolve(ppmHome, "..", "project");
if (!existsSync(projectPath)) throw new Error("The harness's scratch project is missing");

const { configService } = await import("../../../src/services/config.service");
configService.load();
configService.set("auth", { ...configService.get("auth"), enabled: false });
configService.set("host", "127.0.0.1");
configService.set("port", port);
configService.set("ai", { default_provider: "org-rules-test", share_provider_context: false, providers: {} });
await (await import("./answer-feature-intros")).answerFeatureIntrosAtStartup();
const { providerRegistry } = await import("../../../src/providers/registry");
providerRegistry.get = () => undefined;
providerRegistry.list = () => [];
providerRegistry.listAll = () => [];

const { app } = await import("../../../src/server/index");
const { globalWebSocket } = await import("../../../src/server/ws/global");
const { getDb, setSessionMetadata, setSessionProvider, setSessionTitle } = await import("../../../src/services/db.service");
const { putManagerChatRow } = await import("../../../src/services/assistant-managers/manager-chats-db");
const { managerChats } = await import("../../../src/services/assistant-managers/manager-chats.service");
const { insertOrgDepartmentRow, insertOrgMemberRow } = await import("../../../src/services/org/org-db");
const { writeOrgRules } = await import("../../../src/services/org-rules/org-rules-store");
const { recordSpawn } = await import("../../../src/services/session-collab/session-links.service");
const { projectKey } = await import("../../../src/services/project-name-for-path");

// The project, registered through the route a person's "add project" uses.
const added = await app.request("/api/projects", {
  method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ path: projectPath, name: "alpha" }),
});
if (!added.ok) throw new Error(`Could not register the project: ${await added.text()}`);
configService.set("agent_org", { enabled: true });

const key = projectKey(projectPath);
let clock = Date.now() - 3_600_000;
const chat = (title: string): string => {
  const id = `chat-${crypto.randomUUID()}`;
  setSessionMetadata(id, "alpha", projectPath);
  setSessionProvider(id, "claude");
  setSessionTitle(id, title);
  return id;
};
const user = (kind: "global" | "project" | "dept" | "reports" | "self", id: string, text: string, accepted = text) => writeOrgRules({
  scope: { kind, id }, change: "user_edit", actor: "user", now: (clock += 60_000),
  next: () => ({ approved: text, accepted, proposed: null, pendingHash: null, approvedAt: clock }),
});

const manager = chat("QL alpha");
putManagerChatRow({ projectKey: key, projectPath, sessionId: manager, providerId: "claude", assignedBy: "user", assignedAt: clock });
managerChats.invalidate();
const agent = chat("QL Review PR");
const dept = crypto.randomUUID();
insertOrgDepartmentRow({ id: dept, projectKey: key, name: "Review", headSessionId: agent, createdAt: clock, archivedAt: null });
insertOrgMemberRow({
  sessionId: agent, providerId: "claude", projectKey: key, title: "QL Review PR", icon: "git-pull-request", superiorSessionId: manager,
  departmentId: dept, createdByKind: "user", createdBySession: null, createdAt: clock, updatedAt: clock, archivedAt: null,
});
const children = ["Review PR #91", "Review PR #93"].map((title) => {
  const id = chat(title);
  recordSpawn(id, agent);
  return id;
});

/** Writes every layer as the install starts, and again on `POST /reset`, so a run can repeat what it decided. */
function seedLayers(): void {
  user("global", "*", [
    "- Write in the language the user writes in.",
    "- Send nothing out (email, Slack, a PR comment) without the user's OK on a card.",
    "- Never touch the real ~/.ppm; scratch scripts use a temporary PPM_HOME.",
    "- Run no heavy job when free commit is under 15 GB.",
    "- Report what needs the user with report_to_assistant, one card per matter.",
    "- Keep client personal data and tax figures out of reports.",
  ].join("\n"));
  user("project", key, [
    "- Merge into main only locally; push nothing unless told to.",
    "- Release from a clean worktree, patch bump by default.",
    "- No git stash while other agents are running.",
    "- Heavy tests run in Docker capped at 4 CPUs.",
    "- New code goes through code-reviewer before it is reported done.",
  ].join("\n"), [
    "- Merge into main only locally; push nothing unless told to.",
    "- Release from a clean worktree, patch bump by default.",
    "- No git stash while other agents are running.",
    "- Heavy tests run in Docker capped at 4 CPUs.",
    "- New code goes through code-reviewer before it is reported done.",
    "- Never deploy on Fridays.",
  ].join("\n"));
  user("dept", dept, [
    "- Write PR comments in Vietnamese for Thang, Vincent and Phuc, in English for anyone else.",
    "- Every PR gets a review draft sent to the user for approval before it is posted.",
    "- Judge the PR's tests too: do they run, and what do they prove.",
  ].join("\n"));
  const FROM_MANAGER = [
    "- Every 30 minutes look for new PRs on GitHub and in Slack #culi-devs.",
    "- PR from outside the team: read only, do not review.",
    "- Tell the manager when a PR has waited more than 2 days.",
  ].join("\n");
  user("reports", manager, FROM_MANAGER);
  user("self", agent, ["- Log every PR reviewed in plans/reports/review-log.md.", "- Summarise each review in 5 lines."].join("\n"));
  // A change the manager proposed and PPM held: it drops the line about outside PRs.
  const proposed = FROM_MANAGER.split("\n").filter((l) => !l.includes("outside the team")).join("\n");
  writeOrgRules({
    scope: { kind: "reports", id: manager }, change: "ai_proposed", actor: "manager", now: (clock += 60_000),
    next: (c) => ({ ...c, proposed, pendingHash: createHash("sha256").update(proposed).digest("hex") }),
  });
}
seedLayers();

const json = (body: unknown, status = 200) => Response.json(body, { status });
function testRoute(path: string, req: Request): Response {
  if (path === "/reset" && req.method === "POST") {
    seedLayers();
    return json({ ok: true });
  }
  if (path === "/ids") return json({ project: "alpha", projectKey: key, manager, agent, dept, children });
  if (path === "/state") {
    const db = getDb();
    return json({
      rules: db.query("SELECT scope_kind AS kind, scope_id AS id, approved, accepted, proposed, pending_hash AS pendingHash FROM org_rules").all(),
      history: db.query("SELECT scope_kind AS kind, scope_id AS id, change, actor, text FROM org_rules_history ORDER BY id").all(),
      managerColumns: db.query("SELECT rules_approved AS approved, rules_accepted AS accepted, rules_proposed AS proposed FROM manager_chats WHERE project_key = ?").get(key),
    });
  }
  return json({ error: `unknown test route ${path}` }, 404);
}

const server = Bun.serve<{ type: "health" | "global" }>({
  hostname: "127.0.0.1", port,
  fetch(req, instance) {
    const path = new URL(req.url).pathname;
    if (path === "/__html-test/shutdown" && req.method === "POST") {
      setTimeout(shutdown, 50);
      return new Response("Stopping fixture");
    }
    if (path.startsWith("/__org-rules-test/")) return testRoute(path.slice("/__org-rules-test".length), req);
    if (path === "/ws/health" || path === "/ws/global") {
      return instance.upgrade(req, { data: { type: path === "/ws/health" ? "health" : "global" } })
        ? undefined : new Response("Upgrade failed", { status: 400 });
    }
    if (path.startsWith("/ws/")) return new Response("Socket disabled in fixture", { status: 404 });
    if (/^\/api\/(?:tunnels?|preview|upgrade|accounts|proxy|mcp|remote-desktop)(?:\/|$)/.test(path) ||
        /^\/api\/settings\/(?:telegram|clawbot|ppmbot)/.test(path)) return new Response("Disabled in fixture", { status: 403 });
    return app.fetch(req, instance);
  },
  websocket: {
    open(ws) { if (ws.data.type === "global") globalWebSocket.open(ws); },
    message(ws, message) {
      if (ws.data.type === "health") ws.send("pong");
      else globalWebSocket.message(ws, message as string);
    },
    close(ws) { if (ws.data.type === "global") globalWebSocket.close(ws); },
  },
});
function shutdown() { server.stop(true); process.exit(0); }
process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);
console.log(`Org-rules fixture ready at http://127.0.0.1:${server.port}`);
