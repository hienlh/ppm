/**
 * `GET /api/org`'s read: which projects appear, whom each agent reports to once its own choice,
 * the manager and the Assistant are weighed, each chat's state and figures, and the chats the
 * team started. Also the SQL read of "what each chat is working on".
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { join } from "node:path";
import {
  getDb, getSessionProjectPath, getSessionProvider, getSessionDesignSlug, resolveMigratedSession, sessionIdAliases,
  setSessionMetadata, setSessionMigratedTo, setSessionProvider,
} from "../../../src/services/db.service.ts";
import { createOrgService } from "../../../src/services/org/org.service.ts";
import { buildOrgView, orgChatState, type OrgViewEnv } from "../../../src/services/org/org-view.ts";
import { workingTasksForSessions } from "../../../src/services/ppm-tasks/ppm-tasks-working-session.ts";
import { projectKey } from "../../../src/services/project-name-for-path.ts";

const home = process.env.PPM_HOME!;
const A = { name: "alpha", path: join(home, "view-alpha") };
const B = { name: "beta", path: join(home, "view-beta") };
const C = { name: "gamma", path: join(home, "view-gamma") };

let managers: Array<{ projectKey: string; sessionId: string; providerId: string }> = [];
let assistants = new Set<string>();
let main: string | null = null;
let live = new Map<string, { phase: string; waitingFor: string | null }>();
let children = new Map<string, string[]>();
let schedules = new Map<string, number>();
let clock = 1_000;

const org = () => createOrgService({
  enabled: () => true,
  projects: () => [A, B, C],
  managerOf: (key) => managers.find((m) => m.projectKey === key)?.sessionId ?? null,
  isAssistantSession: (id) => assistants.has(id),
  sessionFacts: (id) => ({ projectPath: getSessionProjectPath(id), providerId: getSessionProvider(id), designSlug: getSessionDesignSlug(id) }),
  resolve: resolveMigratedSession,
  aliases: (id) => sessionIdAliases(id),
  changed: () => {},
  now: () => ++clock,
  newId: () => crypto.randomUUID(),
});

const env = (): OrgViewEnv => ({
  enabled: () => true,
  projects: () => [A, B, C],
  managers: () => managers,
  mainAssistantSession: () => main,
  isAssistantSession: (id) => assistants.has(id),
  liveState: (id) => live.get(id) ?? null,
  resolve: resolveMigratedSession,
  aliases: (id) => sessionIdAliases(id),
  providerOf: getSessionProvider,
  titles: (ids) => Object.fromEntries(ids.map((id) => [id, `title of ${id.slice(0, 8)}`])),
  scheduleCounts: (ids) => new Map(ids.filter((id) => schedules.has(id)).map((id) => [id, schedules.get(id)!])),
  workingTasks: () => new Map(),
  childrenOf: (id) => children.get(id) ?? [],
});

function chat(project = A, provider = "claude"): string {
  const id = `chat-${crypto.randomUUID()}`;
  setSessionMetadata(id, project.name, project.path);
  setSessionProvider(id, provider);
  return id;
}

beforeEach(() => {
  getDb().run("DELETE FROM org_members");
  getDb().run("DELETE FROM org_departments");
  managers = [];
  assistants = new Set();
  main = null;
  live = new Map();
  children = new Map();
  schedules = new Map();
});

describe("which projects the chart shows", () => {
  it("those with a manager, an agent or a department, in PPM's order, and one project on request", () => {
    const o = org();
    o.addDepartment({ project: C.name, name: "Ops" });
    o.addMember({ project: A.name, sessionId: chat(A), title: "QL Mail" });
    const view = buildOrgView(env());
    expect(view.projects.map((p) => p.name)).toEqual([A.name, C.name]);
    expect(view.enabled).toBe(true);
    expect(buildOrgView(env(), { project: C.name }).projects.map((p) => p.name)).toEqual([C.name]);
  });
});

describe("whom an agent reports to", () => {
  it("its own superior while valid, else the project's manager, else the Assistant", () => {
    const o = org();
    main = `assistant-${crypto.randomUUID()}`;
    const lead = chat();
    o.addMember({ project: A.name, sessionId: lead, title: "QL Review" });
    const report = chat();
    o.addMember({ project: A.name, sessionId: report, title: "Reviewer", superiorSessionId: lead });
    const loose = chat();
    o.addMember({ project: A.name, sessionId: loose, title: "QL Release" });

    let members = buildOrgView(env()).projects[0]!.members;
    expect(members.find((m) => m.sessionId === report)?.reportsTo).toEqual({ kind: "member", sessionId: lead });
    expect(members.find((m) => m.sessionId === loose)?.reportsTo).toEqual({ kind: "assistant", sessionId: main });

    const manager = chat();
    managers = [{ projectKey: projectKey(A.path), sessionId: manager, providerId: "claude" }];
    members = buildOrgView(env()).projects[0]!.members;
    expect(members.find((m) => m.sessionId === loose)?.reportsTo).toEqual({ kind: "manager", sessionId: manager });

    // An archived superior hands its reports on at once; the view never names it.
    getDb().query("UPDATE org_members SET archived_at = 5 WHERE session_id = ?").run(lead);
    members = buildOrgView(env()).projects[0]!.members;
    expect(members.find((m) => m.sessionId === report)?.reportsTo).toEqual({ kind: "manager", sessionId: manager });
    expect(members.map((m) => m.sessionId)).toEqual([report, loose, lead]);
  });

  it("a manager that is also an agent reports to the Assistant, never to itself", () => {
    const o = org();
    main = `assistant-${crypto.randomUUID()}`;
    const manager = chat();
    managers = [{ projectKey: projectKey(A.path), sessionId: manager, providerId: "claude" }];
    o.addMember({ project: A.name, sessionId: manager, title: "QL alpha", icon: "users" });
    const view = buildOrgView(env()).projects[0]!;
    expect(view.manager?.sessionId).toBe(manager);
    expect(view.members[0]).toMatchObject({ sessionId: manager, icon: "users", reportsTo: { kind: "assistant", sessionId: main } });
  });

  it("a chat made manager after joining under an agent reports to the Assistant, and its children appear once", () => {
    const o = org();
    main = `assistant-${crypto.randomUUID()}`;
    const lead = chat();
    o.addMember({ project: A.name, sessionId: lead, title: "QL Review" });
    const later = chat();
    o.addMember({ project: A.name, sessionId: later, title: "QL alpha", superiorSessionId: lead });
    managers = [{ projectKey: projectKey(A.path), sessionId: later, providerId: "claude" }];
    const child = chat();
    children.set(later, [child]);
    const view = buildOrgView(env()).projects[0]!;
    expect(view.members.find((m) => m.sessionId === later)?.reportsTo).toEqual({ kind: "assistant", sessionId: main });
    expect(view.children.map((c) => c.sessionId)).toEqual([child]);
    expect(view.childCounts).toEqual({ [later]: 1 });
  });

  it("names a renamed chat by its new id", () => {
    const o = org();
    const old = chat();
    o.addMember({ project: A.name, sessionId: old, title: "QL Slack" });
    const renamed = `renamed-${crypto.randomUUID()}`;
    setSessionMigratedTo(old, renamed);
    expect(buildOrgView(env()).projects[0]!.members[0]!.sessionId).toBe(renamed);
  });
});

describe("what each node shows", () => {
  it("state, schedules and the chats the team started, newest first up to the cap, counted in all", () => {
    const o = org();
    const manager = chat();
    managers = [{ projectKey: projectKey(A.path), sessionId: manager, providerId: "claude" }];
    const agentId = chat();
    o.addMember({ project: A.name, sessionId: agentId, title: "QL Release" });
    live.set(manager, { phase: "streaming", waitingFor: null });
    live.set(agentId, { phase: "streaming", waitingFor: "approval" });
    schedules.set(agentId, 2);
    const many = Array.from({ length: 25 }, () => chat());
    // The agent is the manager's child too: shown as an agent, never again as a child chat.
    children.set(manager, [agentId, ...many]);
    children.set(agentId, [many[0]!]);

    const view = buildOrgView(env()).projects[0]!;
    expect(view.manager).toMatchObject({ sessionId: manager, state: "working", schedules: 0 });
    expect(view.members[0]).toMatchObject({ state: "needs", schedules: 2, chatTitle: `title of ${agentId.slice(0, 8)}` });
    expect(view.childCounts).toEqual({ [manager]: 25, [agentId]: 1 });
    expect(view.children.filter((c) => c.parentSessionId === manager).map((c) => c.sessionId)).toEqual(many.slice(0, 20));
    expect(view.children.find((c) => c.parentSessionId === agentId)).toMatchObject({ sessionId: many[0], state: "idle", providerId: "claude" });
  });

  it("a chat waiting on a card needs the user even mid-turn", () => {
    expect(orgChatState(null)).toBe("idle");
    expect(orgChatState({ phase: "idle", waitingFor: null })).toBe("idle");
    expect(orgChatState({ phase: "thinking", waitingFor: null })).toBe("working");
    expect(orgChatState({ phase: "thinking", waitingFor: "question" })).toBe("needs");
  });
});

describe("what each chat is working on", () => {
  const key = projectKey(B.path);
  function task(number: number, session: string | null, opts: { updatedAt?: number; status?: string; deleted?: boolean } = {}): string {
    const id = `task-${crypto.randomUUID()}`;
    getDb().query(
      `INSERT INTO tasks (id, project_key, number, title, status_id, urgency, importance, working_session_id, created_at, updated_at, deleted_at)
       VALUES (?, ?, ?, ?, ?, 'today', 'should', ?, 1, ?, ?)`,
    ).run(id, key, number, `Task ${number}`, opts.status ?? "st-open", session, opts.updatedAt ?? 1, opts.deleted ? 2 : null);
    return id;
  }

  beforeEach(() => {
    getDb().run("DELETE FROM tasks");
    getDb().run("DELETE FROM task_statuses WHERE id IN ('st-open', 'st-closed')");
    getDb().query("INSERT OR REPLACE INTO task_projects (project_key, project_path, enabled) VALUES (?, ?, 1)").run(key, B.path);
    getDb().query("INSERT INTO task_statuses (id, project_key, name, base_group, position) VALUES ('st-open', ?, 'Open', 'active', 1)").run(key);
    getDb().query("INSERT INTO task_statuses (id, project_key, name, base_group, position) VALUES ('st-closed', ?, 'Done', 'closed', 2)").run(key);
  });

  it("the most recently updated open task, matched under any id the chat had", () => {
    const old = chat(B);
    const renamed = `renamed-${crypto.randomUUID()}`;
    setSessionMigratedTo(old, renamed);
    const other = chat(B);
    task(1, old, { updatedAt: 10 });
    const newest = task(2, renamed, { updatedAt: 20 });
    task(3, renamed, { updatedAt: 30, status: "st-closed" });
    task(4, renamed, { updatedAt: 40, deleted: true });
    task(5, null);
    const found = workingTasksForSessions([old, other]);
    expect([...found.keys()]).toEqual([renamed]);
    expect(found.get(renamed)).toEqual({ id: newest, number: 2, title: "Task 2", projectKey: key });
  });

  it("nothing from a project whose task store is switched off", () => {
    const id = chat(B);
    task(1, id);
    getDb().query("UPDATE task_projects SET enabled = 0 WHERE project_key = ?").run(key);
    expect(workingTasksForSessions([id]).size).toBe(0);
  });
});

describe("buildOrgView while the feature is off", () => {
  it("answers the switch and the Assistant only, with no projects, even when agents exist", () => {
    const lead = chat();
    org().addMember({ project: "alpha", sessionId: lead, title: "Lead" });
    main = "asst-main";
    const off = buildOrgView({ ...env(), enabled: () => false });
    expect(off).toEqual({ enabled: false, assistant: { sessionId: "asst-main" }, projects: [] });
    expect(buildOrgView(env()).projects.length).toBeGreaterThan(0);
  });
});
