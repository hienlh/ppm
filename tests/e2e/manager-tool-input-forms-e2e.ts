/**
 * End to end over real HTTP: the session tools' MCP handler (`/api/sessions-mcp`, the same
 * `createSessionCollabMcpHandler` the server mounts, with the live report and withdraw paths and a
 * real token) served by Bun.serve on a scratch database, called with JSON-RPC as a CLI calls it.
 *
 * It checks the forms a manager chat actually sent, which failed before:
 * - `tools/list` declares `draft`, `draft_to` and `supersedes` as strings, so a Claude tool call
 *   quotes what the model writes there instead of splicing it into the call's JSON;
 * - a report with `draft` + `draft_to`, with one bare id in `supersedes`, and the old object/array
 *   forms are filed, and a draft with no recipient is refused naming `draft_to`;
 * - `ppm_task_create`/`ppm_task_update` take "the user" and an accentless member name, and a name
 *   that is nobody's is refused saying to write `me`.
 *
 * Run: bun tests/e2e/manager-tool-input-forms-e2e.ts   (PPM_HOME is a temp dir; nothing real is touched)
 */
import "../test-setup.ts";
import { Hono } from "hono";
import { getDb, setSessionMetadata } from "../../src/services/db.service.ts";
import { configService } from "../../src/services/config.service.ts";
import { createSessionCollabMcpHandler } from "../../src/services/session-collab/session-collab-endpoint.ts";
import { sessionCollabMcpTokens } from "../../src/services/session-collab/session-collab-tokens.ts";
import { enableOnManagerAssigned } from "../../src/services/ppm-tasks/ppm-tasks-projects.service.ts";
import { addMember } from "../../src/services/ppm-tasks/ppm-tasks-project-config.ts";
import { createTaskWriteLimiter, type PpmTaskToolsEnv } from "../../src/services/ppm-tasks/tools/ppm-task-tools.ts";
import type { CollabEnv } from "../../src/services/session-collab/collab-context.ts";
import { freshProject, PROJECT_PATH, USER } from "../unit/services/ppm-tasks/ppm-tasks-fixture.ts";

const MANAGER = "e2e-manager-1";
let failures = 0;
const check = (ok: boolean, what: string, detail = "") => {
  console.log(`${ok ? "PASS" : "FAIL"}  ${what}${ok || !detail ? "" : `\n      ${detail}`}`);
  if (!ok) failures++;
};

// A project with Tasks on, one member, and MANAGER as its manager chat.
const f = freshProject();
configService.set("projects", [{ name: "demo", path: PROJECT_PATH }] as never);
addMember(f.projectKey, { name: "Thăng" }, USER);
setSessionMetadata(MANAGER, "demo", PROJECT_PATH);
getDb().query(
  "INSERT INTO manager_chats (project_key, project_path, session_id, provider_id, assigned_by, assigned_at) VALUES (?, ?, ?, 'claude', 'user', 1)",
).run(f.projectKey, PROJECT_PATH, MANAGER);
enableOnManagerAssigned(f.projectKey, PROJECT_PATH);

const collabEnv = {
  canonical: (id: string) => id, isDesignSession: () => false, live: () => null,
  storedProjectPath: () => PROJECT_PATH, storedProvider: () => "claude", projectNameOf: () => "demo", title: (id: string) => `Title of ${id}`,
} as unknown as CollabEnv;
const tasks: PpmTaskToolsEnv = {
  now: () => Date.now(), limiter: createTaskWriteLimiter(), projects: () => [{ name: "demo", path: PROJECT_PATH }],
  isManagerChat: (id) => id === MANAGER, turnChannel: async () => null,
  wakeManager: () => ({ ok: true }) as never, tellManagerOfProposal: () => ({ ok: true }) as never, noteUnattended: () => {},
};
const handler = createSessionCollabMcpHandler({
  resolveToken: (t) => sessionCollabMcpTokens.resolve(t),
  env: () => collabEnv,
  enabled: () => true,
  tasks,
});
const app = new Hono();
app.all("/api/sessions-mcp", handler);
const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: (req, s) => app.fetch(req, s) });
const token = sessionCollabMcpTokens.mint({ sessionId: MANAGER });

let id = 0;
async function rpc(method: string, params: unknown): Promise<{ result?: { tools?: Array<{ name: string; inputSchema: { properties: Record<string, { type: unknown }> } }>; content?: Array<{ text: string }>; isError?: boolean } }> {
  const res = await fetch(`http://127.0.0.1:${server.port}/api/sessions-mcp`, {
    method: "POST",
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: ++id, method, params }),
  });
  return await res.json() as never;
}
const call = async (name: string, args: Record<string, unknown>) => {
  const r = (await rpc("tools/call", { name, arguments: args })).result!;
  return { error: r.isError === true, text: r.content?.[0]?.text ?? "" };
};
const cardCount = () => (getDb().query("SELECT COUNT(*) AS n FROM assistant_cards").get() as { n: number }).n;
const cardStatus = (cardId: string) => (getDb().query("SELECT status FROM assistant_cards WHERE id = ?").get(cardId) as { status: string } | null)?.status;

try {
  // 1. The schema the CLI reads.
  const listed = (await rpc("tools/list", {})).result!.tools!;
  const report = listed.find((t) => t.name === "report_to_assistant")!.inputSchema.properties;
  check(report.draft?.type === "string" && report.draft_to?.type === "string" && report.supersedes?.type === "string",
    "report_to_assistant declares draft, draft_to and supersedes as strings", JSON.stringify({ d: report.draft?.type, t: report.draft_to?.type, s: report.supersedes?.type }));

  // 2. Wrong input: a draft with no recipient is refused naming the field, and nothing is filed.
  const noTo = await call("report_to_assistant", { kind: "needs_decision", title: "Reply to Jim?", draft: "Thanks, the fix is in." });
  check(noTo.error && noTo.text.includes("`draft_to`") && cardCount() === 0, "a draft without draft_to is refused naming draft_to", noTo.text);
  const loneTo = await call("report_to_assistant", { kind: "needs_decision", title: "Reply to Jim?", draft_to: "Jim" });
  check(loneTo.error && loneTo.text.includes("`draft_to` goes with `draft`"), "draft_to alone is refused naming draft", loneTo.text);

  // 3. Right input in the new forms.
  const first = await call("report_to_assistant", { kind: "needs_decision", title: "Reply to Jim?", draft: "Thanks, the \"fix\" is in.\nRegards", draft_to: "Jim" });
  const firstId = first.error ? "" : (JSON.parse(first.text) as { cardId: string }).cardId;
  check(!first.error && !!firstId, "draft + draft_to files a card", first.text);
  const stored = getDb().query("SELECT payload_json AS payload FROM assistant_cards WHERE id = ?").get(firstId) as { payload: string } | null;
  const draft = stored ? (JSON.parse(stored.payload) as { draft?: { to: string; text: string } }).draft : undefined;
  check(draft?.to === "Jim" && draft?.text === "Thanks, the \"fix\" is in.\nRegards", "the draft is stored exactly as written", JSON.stringify(draft));

  const second = await call("report_to_assistant", { kind: "urgent", title: "Reply to Jim now?", draft: "Shipping today.", draft_to: "Jim", supersedes: firstId });
  check(!second.error && cardStatus(firstId) === "dismissed", "one bare id in supersedes withdraws that card", second.text);
  const secondId = second.error ? "" : (JSON.parse(second.text) as { cardId: string }).cardId;

  // 4. The old forms (a chat's cached schema, Codex) still work.
  const old = await call("report_to_assistant", { kind: "needs_decision", title: "Old shape?", draft: { to: "#dev", text: "Hello" }, supersedes: [secondId] });
  check(!old.error && cardStatus(secondId) === "dismissed", "draft object + supersedes array still file and withdraw", old.text);

  // 5. Tasks: the user and accentless names.
  const forUser = await call("ppm_task_create", { title: "Check the logins", waiting_on: "the user", assignee: "Victor" });
  check(forUser.error && forUser.text.includes("name them `me`") && forUser.text.includes("Members: Thăng"),
    "an unknown name (the owner's) is refused saying to write `me`", forUser.text);
  const created = await call("ppm_task_create", { title: "Check the logins", waiting_on: "the user", assignee: "me" });
  check(!created.error && created.text.includes("demo/1"), "\"the user\" is read as me", created.text);
  const thang = await call("ppm_task_update", { task: "#1", revision: 1, reason: "Thăng checks it", assignee: "Thang" });
  const row = getDb().query("SELECT assignee_member_id AS a, waiting_on_member_id AS w FROM tasks").get() as { a: string; w: string };
  const thangId = (getDb().query("SELECT id FROM task_members WHERE name = 'Thăng'").get() as { id: string } | null)?.id;
  check(!thang.error && row.a === thangId && row.w === "me", "\"Thang\" finds the member Thăng; waiting_on stays me", `${thang.text} ${JSON.stringify(row)}`);
} finally {
  server.stop(true);
}
console.log(failures ? `\n${failures} check(s) failed` : "\nall checks passed");
process.exit(failures ? 1 : 0);
