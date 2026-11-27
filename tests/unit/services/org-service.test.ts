/**
 * The agent org chart's writes: who may be an agent, whom an agent may report to (an agent of the
 * same project, its manager or an Assistant session, never round in a loop), departments, and what
 * archiving, removing and deleting a chat do to the people below it. Also the tables themselves.
 */
import { beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { Database } from "bun:sqlite";
import { join } from "node:path";
import {
  applyDbPragmas, CURRENT_SCHEMA_VERSION, getDb, getSessionProjectPath, getSessionProvider, getSessionDesignSlug,
  resolveMigratedSession, runMigrations, sessionIdAliases, setSessionDesignSlug, setSessionMetadata, setSessionMigratedTo,
  setSessionProvider,
} from "../../../src/services/db.service.ts";
import { createOrgService, OrgError } from "../../../src/services/org/org.service.ts";
import { getOrgMemberRow } from "../../../src/services/org/org-db.ts";
import { projectKey } from "../../../src/services/project-name-for-path.ts";
import { ORG_DEFAULT_ICON, ORG_MAX_MEMBERS_PER_PROJECT } from "../../../src/shared/org.ts";

const home = process.env.PPM_HOME!;
const A = { name: "alpha", path: join(home, "org-alpha") };
const B = { name: "beta", path: join(home, "org-beta") };

let enabled = true;
let changes: string[][] = [];
let managers = new Map<string, string>();
let assistants = new Set<string>();
let clock = 1_000;

const org = () => createOrgService({
  enabled: () => enabled,
  projects: () => [A, B],
  managerOf: (key) => managers.get(key) ?? null,
  isAssistantSession: (id) => assistants.has(id),
  sessionFacts: (id) => ({ projectPath: getSessionProjectPath(id), providerId: getSessionProvider(id), designSlug: getSessionDesignSlug(id) }),
  resolve: resolveMigratedSession,
  aliases: (id) => sessionIdAliases(id),
  changed: (names) => changes.push(names),
  now: () => ++clock,
  newId: () => crypto.randomUUID(),
});

function chat(project: { name: string; path: string } = A, provider: string | null = "claude"): string {
  const id = `chat-${crypto.randomUUID()}`;
  setSessionMetadata(id, project.name, project.path);
  if (provider) setSessionProvider(id, provider);
  return id;
}

/** A new agent of `project` with an optional superior. */
function agent(o: ReturnType<typeof org>, project = A, superiorSessionId?: string | null): string {
  const id = chat(project);
  o.addMember({ project: project.name, sessionId: id, title: "Agent", superiorSessionId });
  return id;
}

async function status(fn: () => unknown): Promise<number | null> {
  try {
    fn();
    return null;
  } catch (e) {
    return e instanceof OrgError ? e.status : -1;
  }
}

beforeEach(() => {
  getDb().run("DELETE FROM org_members");
  getDb().run("DELETE FROM org_departments");
  enabled = true;
  changes = [];
  managers = new Map();
  assistants = new Set();
});

describe("the switch", () => {
  it("refuses every write while the chart is off, and changes nothing", async () => {
    enabled = false;
    const o = org();
    expect(await status(() => o.addMember({ project: A.name, sessionId: chat(), title: "QL Mail" }))).toBe(409);
    expect(await status(() => o.addDepartment({ project: A.name, name: "Review" }))).toBe(409);
    expect(getDb().query("SELECT COUNT(*) AS n FROM org_members").get()).toEqual({ n: 0 });
    expect(changes).toEqual([]);
  });
});

describe("who may be an agent", () => {
  it("is a chat of the same project that is neither a design nor an Assistant session", async () => {
    const o = org();
    const assistant = chat();
    assistants.add(assistant);
    expect(() => o.addMember({ project: A.name, sessionId: assistant, title: "x" })).toThrow("PPM Assistant session");
    const design = chat();
    setSessionDesignSlug(design, "landing");
    expect(() => o.addMember({ project: A.name, sessionId: design, title: "x" })).toThrow("design chat");
    expect(() => o.addMember({ project: A.name, sessionId: chat(B), title: "x" })).toThrow("another project");
    expect(await status(() => o.addMember({ project: A.name, sessionId: "nobody-knows-this", title: "x" }))).toBe(404);
    expect(await status(() => o.addMember({ project: "nope", sessionId: chat(), title: "x" }))).toBe(404);
    expect(changes).toEqual([]);
  });

  it("stores a clean title, the default icon, the provider PPM recorded and who created it", () => {
    const o = org();
    const id = chat(A, "codex");
    const row = o.addMember({ project: A.name, sessionId: id, title: "  QL\nRelease  ", providerId: "claude" });
    expect(row).toMatchObject({ sessionId: id, providerId: "codex", projectKey: projectKey(A.path), title: "QL Release", icon: ORG_DEFAULT_ICON, createdByKind: "user", archivedAt: null });
    expect(changes).toEqual([[A.name]]);
  });

  it("takes the provider from the request only when PPM recorded none, and needs one", () => {
    const o = org();
    expect(() => o.addMember({ project: A.name, sessionId: chat(A, null), title: "x" })).toThrow("provider");
    const id = chat(A, null);
    expect(o.addMember({ project: A.name, sessionId: id, title: "x", providerId: "codex" }).providerId).toBe("codex");
  });

  it("refuses an empty or over-long title, an unknown icon, and a chat that is already an agent", async () => {
    const o = org();
    expect(() => o.addMember({ project: A.name, sessionId: chat(), title: "   " })).toThrow("title is required");
    expect(() => o.addMember({ project: A.name, sessionId: chat(), title: "x".repeat(61) })).toThrow("title is required");
    expect(() => o.addMember({ project: A.name, sessionId: chat(), title: "x", icon: "skull" })).toThrow("icon");
    const id = agent(o);
    expect(await status(() => o.addMember({ project: A.name, sessionId: id, title: "again" }))).toBe(409);
  });

  it("caps the active agents of a project; archived ones do not count", async () => {
    const o = org();
    const ids = Array.from({ length: ORG_MAX_MEMBERS_PER_PROJECT }, () => agent(o));
    expect(await status(() => agent(o))).toBe(409);
    agent(o, B);
    o.archiveMember(ids[0]!);
    expect(await status(() => agent(o))).toBeNull();
    expect(await status(() => o.restoreMember(ids[0]!))).toBe(409);
  });
});

describe("whom an agent may report to", () => {
  it("an agent of the same project, its manager or an Assistant session; never itself or another project", () => {
    const o = org();
    const lead = agent(o);
    expect(agent(o, A, lead)).toBeTruthy();
    const manager = chat();
    managers.set(projectKey(A.path), manager);
    expect(getOrgMemberRow([agent(o, A, manager)])?.superiorSessionId).toBe(manager);
    const assistant = `assistant-${crypto.randomUUID()}`;
    assistants.add(assistant);
    expect(getOrgMemberRow([agent(o, A, assistant)])?.superiorSessionId).toBe(assistant);

    const other = agent(o, B);
    expect(() => agent(o, A, other)).toThrow("same project");
    const otherManager = chat(B);
    managers.set(projectKey(B.path), otherManager);
    expect(() => agent(o, A, otherManager)).toThrow("same project");
    expect(() => agent(o, A, chat())).toThrow("same project");
    expect(() => o.updateMember(lead, { superiorSessionId: lead })).toThrow("itself");
  });

  it("refuses an archived superior", () => {
    const o = org();
    const lead = agent(o);
    o.archiveMember(lead);
    expect(() => agent(o, A, lead)).toThrow("same project");
  });

  it("refuses any chain that comes back round, however long", () => {
    const o = org();
    const a = agent(o);
    const b = agent(o, A, a);
    const c = agent(o, A, b);
    expect(() => o.updateMember(a, { superiorSessionId: b })).toThrow("own reports");
    expect(() => o.updateMember(a, { superiorSessionId: c })).toThrow("own reports");
    // Clearing a superior is always allowed, and then the old loop is a plain chain.
    o.updateMember(b, { superiorSessionId: null });
    expect(o.updateMember(a, { superiorSessionId: c }).superiorSessionId).toBe(c);
  });

  it("lets a project's manager report only to the Assistant", () => {
    const o = org();
    const manager = chat();
    managers.set(projectKey(A.path), manager);
    const lead = agent(o);
    expect(() => o.addMember({ project: A.name, sessionId: manager, title: "QL alpha", superiorSessionId: lead })).toThrow("only to the PPM Assistant");
    const assistant = `assistant-${crypto.randomUUID()}`;
    assistants.add(assistant);
    expect(o.addMember({ project: A.name, sessionId: manager, title: "QL alpha", superiorSessionId: assistant }).superiorSessionId).toBe(assistant);
  });

  it("never loops through a chat made manager after it joined under one of its reports", () => {
    const o = org();
    const y = agent(o);
    const x = agent(o, A, y);
    managers.set(projectKey(A.path), x);
    // X's own row still names Y, but the manager reports to the Assistant: Y may report to X.
    expect(o.updateMember(y, { superiorSessionId: x }).superiorSessionId).toBe(x);
    // And X, as manager, still may not name Y.
    expect(() => o.updateMember(x, { superiorSessionId: y })).toThrow("only to the PPM Assistant");
  });

  it("follows a chat a provider renamed, on both ends", () => {
    const o = org();
    const old = agent(o);
    const renamed = `renamed-${crypto.randomUUID()}`;
    setSessionMigratedTo(old, renamed);
    const report = agent(o, A, old);
    expect(getOrgMemberRow([report])?.superiorSessionId).toBe(renamed);
    expect(o.updateMember(renamed, { title: "QL Renamed" }).title).toBe("QL Renamed");
    expect(() => o.updateMember(renamed, { superiorSessionId: report })).toThrow("own reports");
  });
});

describe("departments", () => {
  it("are per project, one live name each, and a member may only join its own project's", async () => {
    const o = org();
    const review = o.addDepartment({ project: A.name, name: "Review" });
    expect(await status(() => o.addDepartment({ project: A.name, name: "review" }))).toBe(409);
    const otherReview = o.addDepartment({ project: B.name, name: "Review" });
    const id = chat();
    expect(await status(() => o.addMember({ project: A.name, sessionId: id, title: "x", departmentId: otherReview.id }))).toBe(404);
    expect(o.addMember({ project: A.name, sessionId: id, title: "x", departmentId: review.id }).departmentId).toBe(review.id);
    expect(() => o.updateDepartment(review.id, { name: "" })).toThrow("name is required");
    expect(o.updateDepartment(review.id, { name: "Code review" }).name).toBe("Code review");
  });

  it("are led by an agent of the project or its manager", () => {
    const o = org();
    const lead = agent(o);
    const manager = chat();
    managers.set(projectKey(A.path), manager);
    expect(o.addDepartment({ project: A.name, name: "Release", headSessionId: lead }).headSessionId).toBe(lead);
    expect(o.addDepartment({ project: A.name, name: "Ops", headSessionId: manager }).headSessionId).toBe(manager);
    expect(() => o.addDepartment({ project: A.name, name: "Mail", headSessionId: agent(o, B) })).toThrow("head");
  });

  it("deleting one keeps its agents, in no department", () => {
    const o = org();
    const dept = o.addDepartment({ project: A.name, name: "Review" });
    const id = chat();
    o.addMember({ project: A.name, sessionId: id, title: "x", departmentId: dept.id });
    o.removeDepartment(dept.id);
    expect(getOrgMemberRow([id])?.departmentId).toBeNull();
    expect(o.addDepartment({ project: A.name, name: "Review" }).name).toBe("Review");
  });
});

describe("archiving, removing and deleting", () => {
  it("archiving moves the agent's reports up to its own superior and clears the departments it led", () => {
    const o = org();
    const top = agent(o);
    const mid = agent(o, A, top);
    const low = agent(o, A, mid);
    const dept = o.addDepartment({ project: A.name, name: "Review", headSessionId: mid });
    const archived = o.archiveMember(mid);
    expect(archived.archivedAt).not.toBeNull();
    expect(getOrgMemberRow([low])?.superiorSessionId).toBe(top);
    expect(o.updateDepartment(dept.id, {}).headSessionId).toBeNull();
  });

  it("removing or archiving the manager's own title row leaves its team and departments alone", () => {
    const o = org();
    const manager = chat();
    managers.set(projectKey(A.path), manager);
    const assistant = `assistant-${crypto.randomUUID()}`;
    assistants.add(assistant);
    o.addMember({ project: A.name, sessionId: manager, title: "QL alpha", superiorSessionId: assistant });
    const low = agent(o, A, manager);
    const dept = o.addDepartment({ project: A.name, name: "Ops", headSessionId: manager });
    o.archiveMember(manager);
    o.removeMember(manager);
    expect(getOrgMemberRow([low])?.superiorSessionId).toBe(manager);
    expect(o.updateDepartment(dept.id, {}).headSessionId).toBe(manager);
  });

  it("moves reports up only to a live agent; an Assistant or manager superior becomes the default", () => {
    const o = org();
    const assistant = `assistant-${crypto.randomUUID()}`;
    assistants.add(assistant);
    const mid = agent(o, A, assistant);
    const low = agent(o, A, mid);
    o.removeMember(mid);
    expect(getOrgMemberRow([low])?.superiorSessionId).toBeNull();
  });

  it("a deleted chat that only headed a department is announced", () => {
    const o = org();
    const manager = chat();
    managers.set(projectKey(A.path), manager);
    o.addDepartment({ project: A.name, name: "Ops", headSessionId: manager });
    changes = [];
    o.forgetSession(manager);
    expect(changes).toEqual([[A.name]]);
  });

  it("knows which chats hold an agent row, archived ones too", () => {
    const o = org();
    const id = agent(o);
    expect(o.isMember(id)).toBe(true);
    o.archiveMember(id);
    expect(o.isMember(id)).toBe(true);
    expect(o.isMember(chat())).toBe(false);
  });

  it("restoring brings the agent back, dropping a superior that is no longer valid", () => {
    const o = org();
    const top = agent(o);
    const mid = agent(o, A, top);
    o.archiveMember(mid);
    o.archiveMember(top);
    expect(o.restoreMember(mid)).toMatchObject({ archivedAt: null, superiorSessionId: null });
  });

  it("removing takes the role away and keeps the chat", () => {
    const o = org();
    const top = agent(o);
    const low = agent(o, A, top);
    o.removeMember(top);
    expect(getOrgMemberRow([top])).toBeNull();
    expect(getSessionProjectPath(top)).toBe(A.path);
    expect(getOrgMemberRow([low])?.superiorSessionId).toBeNull();
  });

  it("a deleted chat leaves the chart even while it is off, under the id it was renamed to", () => {
    const o = org();
    const top = agent(o);
    const low = agent(o, A, top);
    const renamed = `renamed-${crypto.randomUUID()}`;
    setSessionMigratedTo(top, renamed);
    enabled = false;
    changes = [];
    o.forgetSession(renamed);
    expect(getOrgMemberRow([top, renamed])).toBeNull();
    expect(getOrgMemberRow([low])?.superiorSessionId).toBeNull();
    expect(changes).toEqual([[A.name]]);
  });

  it("a deleted manager chat leaves no agent pointing at it", () => {
    const o = org();
    const manager = chat();
    managers.set(projectKey(A.path), manager);
    const low = agent(o, A, manager);
    const dept = o.addDepartment({ project: A.name, name: "Ops", headSessionId: manager });
    o.forgetSession(manager);
    expect(getOrgMemberRow([low])?.superiorSessionId).toBeNull();
    expect(o.updateDepartment(dept.id, {}).headSessionId).toBeNull();
  });

  it("forgetting a chat the chart never named announces nothing", () => {
    org().forgetSession(chat());
    expect(changes).toEqual([]);
  });
});

describe("the org tables", () => {
  it("are created by the migrations, at the current version, and running them again changes nothing", () => {
    const db = new Database(":memory:");
    applyDbPragmas(db);
    runMigrations(db);
    expect(db.query("PRAGMA user_version").get()).toEqual({ user_version: CURRENT_SCHEMA_VERSION });
    db.query("INSERT INTO org_departments (id, project_key, name, created_at) VALUES ('d', 'k', 'Review', 1)").run();
    db.exec("PRAGMA user_version = 82");
    runMigrations(db);
    expect(db.query("SELECT name FROM org_departments").all()).toEqual([{ name: "Review" }]);
    // One live name per project, compared without case; an archived one frees it.
    expect(() => db.query("INSERT INTO org_departments (id, project_key, name, created_at) VALUES ('e', 'k', 'REVIEW', 1)").run()).toThrow();
    db.exec("UPDATE org_departments SET archived_at = 2 WHERE id = 'd'");
    db.query("INSERT INTO org_departments (id, project_key, name, created_at) VALUES ('e', 'k', 'REVIEW', 1)").run();
    expect(() => db.query("INSERT INTO org_rules (scope_kind, scope_id, updated_at) VALUES ('bogus', '*', 1)").run()).toThrow();
    db.query("INSERT INTO org_rules (scope_kind, scope_id, updated_at) VALUES ('global', '*', 1)").run();
    expect(() => db.query("INSERT INTO org_members (session_id, provider_id, project_key, title, icon, created_by_kind, created_at, updated_at) VALUES ('s', 'claude', 'k', 't', 'bot', 'robot', 1, 1)").run()).toThrow();
    expect(() => db.query("INSERT INTO org_rules_history (scope_kind, scope_id, text, change, actor, at) VALUES ('self', 's', 't', 'guess', 'user', 1)").run()).toThrow();
    db.close();
  });
});
