/**
 * The agent org chart's session tools against a real database and an in-memory session world:
 * `create_session` with a `role` and `org_member_update` (both at once, never a card, with a note
 * for the user after; the second only for who stands above the agent) and `org_rules_propose` (the
 * global layer refused, the answer saying what was done). Everything is inert while the chart is off.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { getDb, getSessionProjectPath, getSessionProvider, resolveMigratedSession, sessionIdAliases, setSessionMetadata, setSessionProvider } from "../../../src/services/db.service.ts";
import { createOrgService } from "../../../src/services/org/org.service.ts";
import { getOrgMemberRow } from "../../../src/services/org/org-db.ts";
import { projectKey } from "../../../src/services/project-name-for-path.ts";
import { liveOrgRulesEnv, type OrgRulesEnv } from "../../../src/services/org-rules/org-rules-layers.ts";
import { createRulesProposer } from "../../../src/services/org-rules/org-rules-propose.ts";
import { readOrgRulesHistory, readOrgRulesRow } from "../../../src/services/org-rules/org-rules-store.ts";
import { orgChangeEvents, type OrgChangeEvent } from "../../../src/services/org/org-change-events.ts";
import { managerRulesEvents, type ManagerRulesEvent } from "../../../src/services/assistant-managers/manager-rules-events.ts";
import type { RulesCheckAsk } from "../../../src/services/org-rules/org-rules-check.ts";
import { createOrgCollabHooks } from "../../../src/services/session-collab/collab-org-hooks.ts";
import { resolveCaller } from "../../../src/services/session-collab/collab-context.ts";
import { createSessionTool } from "../../../src/services/session-collab/collab-create.ts";
import { orgMemberUpdateTool, orgRulesProposeTool } from "../../../src/services/session-collab/collab-org-tools.ts";
import { sessionServerToolDefinitions } from "../../../src/services/session-collab/session-server-tool-list.ts";
import { fakeEnv, PROJECT_PATH, textOf, type FakeSession } from "./session-collab-fake-env.ts";

const KEY = projectKey(PROJECT_PATH);
const APP = { name: "app", path: PROJECT_PATH };
const signal = () => new AbortController().signal;

let on = true;
let managerId: string | null = null;
const assistants = new Set<string>();
let verdict: "other" | "duty" = "other";
const ask: RulesCheckAsk = async () => JSON.stringify({ verdicts: Array.from({ length: 10 }, (_, i) => ({ line: i + 1, verdict })) });

const org = createOrgService({
  enabled: () => on,
  projects: () => [APP],
  managerOf: (key) => (key === KEY ? managerId : null),
  isAssistantSession: (id) => assistants.has(id),
  sessionFacts: (id) => ({ projectPath: getSessionProjectPath(id), providerId: getSessionProvider(id), designSlug: null }),
  resolve: resolveMigratedSession,
  aliases: sessionIdAliases,
  changed: () => {},
  now: () => Date.now(),
  newId: () => crypto.randomUUID(),
});
const rulesEnv: OrgRulesEnv = {
  ...liveOrgRulesEnv,
  enabled: () => on,
  projects: () => [APP],
  managers: () => (managerId ? [{ projectKey: KEY, sessionId: managerId }] : []),
  mainAssistant: () => [...assistants][0] ?? null,
  isAssistantSession: (id) => assistants.has(id),
};
/** Settings → PPM Assistant's "AI rule changes wait for my approval"; the tests here start with it off. */
let rulesWait = false;
const hooks = createOrgCollabHooks({
  org, rulesEnv, enabled: () => on, rulesWait: () => rulesWait,
  proposer: () => createRulesProposer({ env: rulesEnv, ask, checkTimeoutMs: 500, emit: () => {}, managed: () => null }),
});

let n = 0;
const sessionId = (label: string) => `${label}-${++n}-${crypto.randomUUID().slice(0, 8)}`;

/** A fake session world with the org hooks; `ids` are the sessions the test declares. */
function world(opts: { answers?: Parameters<typeof fakeEnv>[0]["answers"]; settings?: Parameters<typeof fakeEnv>[0]["settings"]; onApprove?: () => void } = {}) {
  const sessions: Record<string, FakeSession> = {};
  const fake = fakeEnv({ sessions, assistants: [...assistants], ...opts });
  const env = fake.env;
  env.org = hooks;
  env.managers = () => (managerId ? [{ projectName: "app", projectPath: PROJECT_PATH, sessionId: managerId }] : []);
  env.managerOf = () => managerId;
  const create = env.createSession;
  // A created session is also in the database, where the chart looks for its project.
  env.createSession = async (provider, input) => {
    const id = await create(provider, input);
    setSessionMetadata(id, input.projectName, input.projectPath);
    setSessionProvider(id, provider);
    return id;
  };
  const chat = (label: string, title = label): string => {
    const id = sessionId(label);
    sessions[id] = { providerId: "claude", projectPath: PROJECT_PATH, title, mode: "default" };
    setSessionMetadata(id, "app", PROJECT_PATH);
    setSessionProvider(id, "claude");
    return id;
  };
  const agent = (title: string, superior?: string | null): string => {
    const id = chat("agent", title);
    org.addMember({ project: "app", sessionId: id, title, superiorSessionId: superior ?? null });
    return id;
  };
  const manager = (): string => {
    managerId = chat("manager", "QL app");
    return managerId;
  };
  const callerOf = (id: string) => {
    const c = resolveCaller(env, id);
    if (!c.ok) throw new Error(c.message);
    return c.value;
  };
  return { ...fake, sessions, chat, agent, manager, callerOf };
}


beforeEach(() => {
  for (const t of ["org_rules_history", "org_rules", "org_members", "org_departments"]) getDb().run(`DELETE FROM ${t}`);
  on = true;
  managerId = null;
  assistants.clear();
  verdict = "other";
  notes = [];
  rulesWait = false;
});

describe("the tools are listed for the card coverage and the AI", () => {
  it("lists org_rules_propose and org_member_update on the sessions server", () => {
    const names = sessionServerToolDefinitions().map((t) => t.name);
    expect(names).toContain("org_rules_propose");
    expect(names).toContain("org_member_update");
  });

  it("gives create_session a role the AI can read", () => {
    const create = sessionServerToolDefinitions().find((t) => t.name === "create_session")!;
    const role = (create.inputSchema as { properties: Record<string, { properties?: Record<string, unknown> }> }).properties.role!;
    expect(Object.keys(role.properties!)).toEqual(["title", "icon", "department", "rules"]);
  });
});

/** The notes the org tools leave for the user: what an AI did to the team without asking. */
let notes: OrgChangeEvent[] = [];
orgChangeEvents.on((e) => notes.push(e));
const noteFact = (e: OrgChangeEvent | undefined, label: string) => e?.changes.find((c) => c.label === label);

describe("create_session with a role", () => {
  it("makes the agent at once, with no card even when Settings say to ask, and tells the user after", async () => {
    const w = world({ settings: { askBeforeCreate: true } });
    const lead = w.manager();
    const out = await createSessionTool(w.env, w.callerOf(lead), {
      title: "Mail", task: "Go through the inbox.", role: { title: "Mail manager", icon: "send", rules: "- never send without asking" },
    }, signal());
    expect(w.asked).toHaveLength(0);
    expect(out.isError).toBeUndefined();
    const result = JSON.parse(textOf(out)) as { sessionId: string; agent: { title: string; icon: string } };
    expect(result.agent).toMatchObject({ title: "Mail manager", icon: "send" });
    // The caller is the new agent's superior and is recorded as its creator.
    expect(getOrgMemberRow([result.sessionId])).toMatchObject({
      title: "Mail manager", icon: "send", superiorSessionId: lead, createdByKind: "session", createdBySession: lead,
    });
    expect(w.created).toHaveLength(1);
    expect(w.deliveries).toHaveLength(1);
    // The rules it starts with are its own layer, in force, written by the AI that made it.
    expect(readOrgRulesRow({ kind: "self", id: result.sessionId })).toMatchObject({ approved: "- never send without asking", accepted: "- never send without asking" });
    expect(readOrgRulesHistory({ kind: "self", id: result.sessionId }, 1)[0]).toMatchObject({ change: "ai_added", actor: "manager" });
    // The note names the chat that did it and states the whole role.
    expect(notes).toHaveLength(1);
    expect(notes[0]).toMatchObject({
      type: "agent_created", projectName: "app", agentSessionId: result.sessionId, agentTitle: "Mail manager", byChat: "The project's manager chat",
      rules: "- never send without asking",
    });
    expect(noteFact(notes[0], "Icon")).toEqual({ label: "Icon", from: null, to: "send" });
    expect(noteFact(notes[0], "Reports to")?.to).toBe("The project's manager chat");
    expect(noteFact(notes[0], "Runs on")?.to).toBe("Claude · Ask");
  });

  it("with every AI rule change waiting for the user, makes the agent at once but holds its first rules on a card", async () => {
    rulesWait = true;
    const pending: ManagerRulesEvent[] = [];
    const off = managerRulesEvents.on((e) => pending.push(e));
    try {
      const w = world();
      const lead = w.manager();
      const out = await createSessionTool(w.env, w.callerOf(lead), {
        title: "Mail", task: "Go.", role: { title: "Mail manager", rules: "- never send without asking" },
      }, signal());
      expect(w.asked).toHaveLength(0);
      const result = JSON.parse(textOf(out)) as { sessionId: string };
      expect(getOrgMemberRow([result.sessionId])?.title).toBe("Mail manager");
      const row = readOrgRulesRow({ kind: "self", id: result.sessionId })!;
      expect(row.accepted ?? "").toBe("");
      expect(row.proposed).toBe("- never send without asking");
      expect(pending).toEqual([expect.objectContaining({
        type: "rules_layer_pending", reason: "approval_required", scope: { kind: "self", id: result.sessionId }, hash: row.pendingHash,
      })]);
      expect(notes[0]).toMatchObject({ type: "agent_created", rules: null });
      expect(notes[0]?.warning).toContain("wait for your approval");
    } finally {
      off();
    }
  });

  it("refuses an ordinary chat as the superior, creating nothing and telling no one", async () => {
    const w = world();
    const ordinary = w.chat("ordinary");
    const out = await createSessionTool(w.env, w.callerOf(ordinary), { title: "Mail", task: "Go.", role: { title: "Mail manager" } }, signal());
    expect(out.isError).toBe(true);
    expect(textOf(out)).toContain("A superior must be an agent of the same project");
    expect(w.created).toHaveLength(0);
    expect(notes).toHaveLength(0);
  });

  it("is refused while the chart is off", async () => {
    const w = world();
    const lead = w.manager();
    on = false;
    const out = await createSessionTool(w.env, w.callerOf(lead), { title: "Mail", task: "Go.", role: { title: "Mail manager" } }, signal());
    expect(textOf(out)).toContain("turned off");
    expect(w.created).toHaveLength(0);
  });

  it("refuses a role that is malformed, names a missing department or an unknown icon, or comes with a design", async () => {
    const w = world();
    const lead = w.manager();
    const run = async (role: unknown, extra: Record<string, unknown> = {}) =>
      textOf(await createSessionTool(w.env, w.callerOf(lead), { title: "Mail", task: "Go.", role, ...extra }, signal()));
    expect(await run("agent")).toContain("`role` must be an object");
    expect(await run({ icon: "bot" })).toContain("`role.title` is required");
    expect(await run({ title: "Mail", icon: "rocket" })).toContain("`role.icon` must be one of");
    expect(await run({ title: "Mail", department: "Review" })).toContain("has no departments yet");
    expect(await run({ title: "Mail", color: "red" })).toContain("has no field");
    expect(await run({ title: "Mail", rules: "x".repeat(5000) })).toContain("at most 4 KB");
    expect(await run({ title: "Mail" }, { design: "landing" })).toContain("cannot go together");
    expect(w.created).toHaveLength(0);
  });

  it("lists the project's departments when the one named does not exist, and files the agent under one that does", async () => {
    const w = world();
    const lead = w.manager();
    getDb().query("INSERT INTO org_departments (id, project_key, name, head_session_id, created_at, archived_at) VALUES (?, ?, ?, NULL, 1, NULL)").run("dept-1", KEY, "Review");
    const refused = textOf(await createSessionTool(w.env, w.callerOf(lead), { title: "M", task: "Go.", role: { title: "Mail", department: "Sales" } }, signal()));
    expect(refused).toContain("Its departments: Review");
    const out = await createSessionTool(w.env, w.callerOf(lead), { title: "M", task: "Go.", role: { title: "Mail", department: "review" } }, signal());
    const result = JSON.parse(textOf(out)) as { sessionId: string };
    expect(getOrgMemberRow([result.sessionId])?.departmentId).toBe("dept-1");
    expect(noteFact(notes[0], "Department")?.to).toBe("Review");
  });

  it("refuses a role together with manager, as with design", async () => {
    const assistant = sessionId("assistant");
    assistants.add(assistant);
    const w = world();
    w.sessions[assistant] = { providerId: "claude", projectPath: "/ppm/assistant", title: "Ops" };
    const out = await createSessionTool(w.env, w.callerOf(assistant), { manager: true, project: "app", role: { title: "Mail manager" } }, signal());
    expect(out.isError).toBe(true);
    expect(textOf(out)).toContain("`role` and `manager` cannot go together");
    expect(w.created).toHaveLength(0);
  });

  it("keeps a plain create_session exactly as it was: Settings still decide whether it asks", async () => {
    const quiet = world({ settings: { askBeforeCreate: false } });
    const lead = quiet.manager();
    const out = await createSessionTool(quiet.env, quiet.callerOf(lead), { title: "Plain", task: "Do it." }, signal());
    expect(quiet.asked).toHaveLength(0);
    expect(JSON.parse(textOf(out))).not.toHaveProperty("agent");
    const asking = world({ settings: { askBeforeCreate: true }, answers: ["allow_once"] });
    await createSessionTool(asking.env, asking.callerOf(asking.manager()), { title: "Plain", task: "Do it." }, signal());
    expect(asking.asked).toEqual([expect.objectContaining({ kind: "create" })]);
    expect(getDb().query("SELECT COUNT(*) AS c FROM org_members").get()).toEqual({ c: 0 });
    expect(notes).toHaveLength(0);
  });

  it("lets the PPM Assistant create an agent in a project it names, reporting to the manager chat, without a card", async () => {
    const assistant = sessionId("assistant");
    assistants.add(assistant);
    const w = world();
    w.sessions[assistant] = { providerId: "claude", projectPath: "/ppm/assistant", title: "Ops" };
    w.manager();
    const out = await createSessionTool(w.env, w.callerOf(assistant), { title: "Mail", task: "Go.", project: "app", role: { title: "Mail manager" } }, signal());
    expect(w.asked).toHaveLength(0);
    const result = JSON.parse(textOf(out)) as { sessionId: string };
    expect(getOrgMemberRow([result.sessionId])).toMatchObject({ superiorSessionId: null, createdByKind: "assistant", createdBySession: assistant });
    expect(notes[0]).toMatchObject({ byChat: "PPM Assistant" });
    expect(noteFact(notes[0], "Reports to")?.to).toBe("The project's manager chat");
  });

  it("warns on the note when the agent will run every tool without asking", async () => {
    const w = world();
    const lead = w.manager();
    w.sessions[lead]!.mode = "bypassPermissions";
    await createSessionTool(w.env, w.callerOf(lead), { title: "Mail", task: "Go.", role: { title: "Mail manager" } }, signal());
    expect(notes[0]?.warning).toContain("without asking");
  });
});

describe("org_member_update", () => {
  it("applies at once, without a card, and tells the user each field as it was and as it is", async () => {
    const w = world();
    const manager = w.manager();
    const lead = w.agent("Reviewer", manager);
    const out = await orgMemberUpdateTool(w.env, w.callerOf(manager), { session: lead, title: "Release manager", icon: "git-merge" });
    expect(w.asked).toHaveLength(0);
    expect(JSON.parse(textOf(out))).toMatchObject({ updated: true, agent: { session: lead, title: "Release manager" } });
    expect(getOrgMemberRow([lead])).toMatchObject({ title: "Release manager", icon: "git-merge" });
    expect(notes).toEqual([expect.objectContaining({ type: "agent_changed", agentSessionId: lead, agentProviderId: "claude", agentTitle: "Reviewer", byChat: "The project's manager chat" })]);
    expect(noteFact(notes[0], "Title")).toEqual({ label: "Title", from: "Reviewer", to: "Release manager" });
    expect(noteFact(notes[0], "Icon")).toEqual({ label: "Icon", from: "bot", to: "git-merge" });
  });

  it("moves an agent under another one the project has, and says who it reported to and who it does now", async () => {
    const w = world();
    const manager = w.manager();
    const a = w.agent("Reviewer", manager);
    const b = w.agent("Tester", manager);
    const out = await orgMemberUpdateTool(w.env, w.callerOf(manager), { session: b, superior: a });
    expect(JSON.parse(textOf(out)).updated).toBe(true);
    expect(getOrgMemberRow([b])?.superiorSessionId).toBe(a);
    expect(noteFact(notes[0], "Reports to")).toEqual({ label: "Reports to", from: "The project's manager chat", to: "Reviewer" });
  });

  it("archives an agent on its own, moving those under it up, and tells the user", async () => {
    const w = world();
    const manager = w.manager();
    const a = w.agent("Reviewer", manager);
    const b = w.agent("Tester", a);
    expect(textOf(await orgMemberUpdateTool(w.env, w.callerOf(manager), { session: a, archive: true, title: "X" }))).toContain("goes alone");
    expect(textOf(await orgMemberUpdateTool(w.env, w.callerOf(manager), { session: a, archive: false }))).toContain("takes only true");
    const out = await orgMemberUpdateTool(w.env, w.callerOf(manager), { session: a, archive: true });
    expect(JSON.parse(textOf(out))).toMatchObject({ updated: true, agent: { changed: ["Archived"] } });
    expect(getOrgMemberRow([a])?.archivedAt).not.toBeNull();
    expect(getOrgMemberRow([b])?.archivedAt).toBeNull();
    expect(notes).toEqual([expect.objectContaining({ type: "agent_changed", agentSessionId: a, changes: [{ label: "Status", from: "Active", to: expect.stringContaining("Archived") }] })]);
  });

  it("refuses what the chart refuses (a loop), changing nothing", async () => {
    const w = world();
    const manager = w.manager();
    const a = w.agent("Reviewer", manager);
    const b = w.agent("Tester", a);
    const out = await orgMemberUpdateTool(w.env, w.callerOf(manager), { session: a, superior: b });
    expect(out.isError).toBe(true);
    expect(textOf(out)).toContain("own reports");
    expect(notes).toHaveLength(0);
  });

  it("is for those above the agent, not a peer; an agent changes only its own title and icon and never archives itself", async () => {
    const w = world();
    const manager = w.manager();
    const a = w.agent("Reviewer", manager);
    const b = w.agent("Tester", manager);
    expect(textOf(await orgMemberUpdateTool(w.env, w.callerOf(a), { session: b, title: "Boss" }))).toContain("only agents that report to you");
    expect(textOf(await orgMemberUpdateTool(w.env, w.callerOf(a), { session: a, superior: null }))).toContain("cannot change its own place");
    expect(textOf(await orgMemberUpdateTool(w.env, w.callerOf(a), { session: a, archive: true }))).toContain("archive itself");
    const own = await orgMemberUpdateTool(w.env, w.callerOf(a), { session: a, title: "Senior reviewer" });
    expect(JSON.parse(textOf(own)).updated).toBe(true);
    expect(notes).toHaveLength(1);
  });

  it("lets the PPM Assistant change any agent, in an unattended turn too, since nothing waits for an answer", async () => {
    const assistant = sessionId("assistant");
    assistants.add(assistant);
    const w = world();
    w.sessions[assistant] = { providerId: "claude", projectPath: "/ppm/assistant", title: "Ops" };
    const manager = w.manager();
    const lead = w.agent("Reviewer", manager);
    const caller = { ...w.callerOf(assistant), unattended: true };
    const out = await orgMemberUpdateTool(w.env, caller, { session: lead, title: "Lead reviewer" });
    expect(JSON.parse(textOf(out)).updated).toBe(true);
    expect(notes[0]).toMatchObject({ byChat: "PPM Assistant" });
  });

  it("says what is wrong with a request: no agent, no field, no change, a bad department", async () => {
    const w = world();
    const manager = w.manager();
    const lead = w.agent("Reviewer", manager);
    const call = async (args: Record<string, unknown>) => textOf(await orgMemberUpdateTool(w.env, w.callerOf(manager), args));
    expect(await call({})).toContain("`session` is required");
    expect(await call({ session: w.chat("plain"), title: "X" })).toContain("not an active agent");
    expect(await call({ session: lead })).toContain("at least one of");
    expect(await call({ session: lead, title: "Reviewer" })).toContain("nothing to change");
    expect(await call({ session: lead, department: "Nope" })).toContain("no departments yet");
    expect(await call({ session: lead, icon: "rocket" })).toContain("icon");
    expect(notes).toHaveLength(0);
  });

  it("is refused while the chart is off", async () => {
    const w = world();
    const manager = w.manager();
    const lead = w.agent("Reviewer", manager);
    on = false;
    expect(textOf(await orgMemberUpdateTool(w.env, w.callerOf(manager), { session: lead, title: "X" }))).toContain("turned off");
  });
});

describe("org_rules_propose", () => {
  it("refuses the global layer and says why", async () => {
    const w = world();
    const manager = w.manager();
    const out = await orgRulesProposeTool(w.env, w.callerOf(manager), { scope: "global", text: "- be careful", reason: "safer" });
    expect(out.isError).toBe(true);
    expect(textOf(out)).toContain("user's alone");
    expect(readOrgRulesRow({ kind: "global", id: "*" })).toBeNull();
  });

  it("answers that the change is in force, or which new duty lines wait for the user", async () => {
    const w = world();
    const manager = w.manager();
    const lead = w.agent("Reviewer", manager);
    const applied = JSON.parse(textOf(await orgRulesProposeTool(w.env, w.callerOf(lead), { scope: "self", text: "- you may skip reviews", reason: "faster" })));
    expect(applied).toMatchObject({ applied: true, added: 1, removed: 0 });
    verdict = "duty";
    const held = JSON.parse(textOf(await orgRulesProposeTool(w.env, w.callerOf(lead), { scope: "reports", text: "- run the linter before each commit", reason: "cleaner" })));
    expect(held).toMatchObject({ applied: false, held: true, reason: "duty", waiting: ["- run the linter before each commit"] });
    expect(readOrgRulesRow({ kind: "reports", id: lead })?.accepted ?? "").not.toContain("linter");
  });

  it("is refused while the chart is off, and for a layer the caller may not write", async () => {
    const w = world();
    const manager = w.manager();
    const lead = w.agent("Reviewer", manager);
    expect(textOf(await orgRulesProposeTool(w.env, w.callerOf(lead), { scope: "project", text: "- x", reason: "r" }))).toContain("manager chat");
    on = false;
    expect(textOf(await orgRulesProposeTool(w.env, w.callerOf(lead), { scope: "self", text: "- x", reason: "r" }))).toContain("turned off");
  });
});
