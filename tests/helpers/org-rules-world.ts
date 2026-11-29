/**
 * A small agent org in PPM's in-memory test database, for the layered-rules tests: two projects, a
 * manager per project when asked, agents with superiors and departments, child chats, and a rules
 * environment pointed at them. Import `../test-setup.ts` first, as every test does.
 *
 * `reset()` turns the chart on, and bun runs every test file in one process, so the switch is put
 * back as it was found once the file's tests are done: a later file that expects a fresh install
 * (chart off, its feature question still pending, no `org_*` tools) would otherwise see it on.
 */
import { afterAll } from "bun:test";
import { join } from "node:path";
import { configService } from "../../src/services/config.service.ts";
import {
  getDb, setSessionMetadata, setSessionProvider,
} from "../../src/services/db.service.ts";
import { putManagerChatRow } from "../../src/services/assistant-managers/manager-chats-db.ts";
import { insertOrgDepartmentRow, insertOrgMemberRow } from "../../src/services/org/org-db.ts";
import { liveOrgRulesEnv, type OrgRulesEnv } from "../../src/services/org-rules/org-rules-layers.ts";
import { writeOrgRules } from "../../src/services/org-rules/org-rules-store.ts";
import { projectKey } from "../../src/services/project-name-for-path.ts";
import type { OrgRuleScope } from "../../src/shared/org-rules.ts";
import { recordSpawn } from "../../src/services/session-collab/session-links.service.ts";

export interface World {
  A: { name: string; path: string };
  B: { name: string; path: string };
  keyA: string;
  keyB: string;
  env: OrgRulesEnv;
  /** The main Assistant session, or null. */
  setAssistant(id: string | null): void;
  setEnabled(on: boolean): void;
  reset(): void;
  chat(project?: { name: string; path: string }): string;
  manager(project?: { name: string; path: string }): string;
  agent(project: { name: string; path: string }, o?: { title?: string; superior?: string | null; department?: string | null }): string;
  department(project: { name: string; path: string }, name: string): string;
  child(of: string): string;
  /** Stores a layer's text as the user's own. */
  rules(scope: OrgRuleScope, text: string, accepted?: string): void;
}

export function createWorld(name: string): World {
  const home = process.env.PPM_HOME!;
  const A = { name: `${name}-alpha`, path: join(home, `${name}-alpha`) };
  const B = { name: `${name}-beta`, path: join(home, `${name}-beta`) };
  let assistant: string | null = null;
  let clock = 1_000;
  const savedOrg = structuredClone(configService.get("agent_org"));
  afterAll(() => { configService.set("agent_org", (savedOrg ?? {}) as never); });

  const env: OrgRulesEnv = {
    ...liveOrgRulesEnv,
    enabled: () => configService.get("agent_org")?.enabled === true,
    projects: () => [A, B],
    mainAssistant: () => assistant,
    isAssistantSession: (id) => id === assistant,
  };

  const world: World = {
    A, B, keyA: projectKey(A.path), keyB: projectKey(B.path), env,
    setAssistant: (id) => { assistant = id; },
    setEnabled: (on) => { configService.set("agent_org", { enabled: on }); },
    reset() {
      for (const table of ["org_rules_history", "org_rules", "org_members", "org_departments", "manager_chats", "manager_project_settings"]) {
        getDb().run(`DELETE FROM ${table}`);
      }
      assistant = null;
      configService.set("agent_org", { enabled: true });
    },
    chat(project = A) {
      const id = `chat-${crypto.randomUUID()}`;
      setSessionMetadata(id, project.name, project.path);
      setSessionProvider(id, "claude");
      return id;
    },
    manager(project = A) {
      const id = world.chat(project);
      putManagerChatRow({ projectKey: projectKey(project.path), projectPath: project.path, sessionId: id, providerId: "claude", assignedBy: "user", assignedAt: ++clock });
      return id;
    },
    agent(project, o = {}) {
      const id = world.chat(project);
      insertOrgMemberRow({
        sessionId: id, providerId: "claude", projectKey: projectKey(project.path), title: o.title ?? "Agent", icon: "bot",
        superiorSessionId: o.superior ?? null, departmentId: o.department ?? null, createdByKind: "user", createdBySession: null,
        createdAt: ++clock, updatedAt: clock, archivedAt: null,
      });
      return id;
    },
    department(project, deptName) {
      const id = `dept-${crypto.randomUUID()}`;
      insertOrgDepartmentRow({ id, projectKey: projectKey(project.path), name: deptName, headSessionId: null, createdAt: ++clock, archivedAt: null });
      return id;
    },
    child(of) {
      const id = world.chat(A);
      recordSpawn(id, of);
      return id;
    },
    rules(scope, text, accepted = text) {
      writeOrgRules({
        scope, change: "user_edit", actor: "user", now: ++clock,
        next: () => ({ approved: text, accepted, proposed: null, pendingHash: null, approvedAt: clock }),
      });
    },
  };
  return world;
}
