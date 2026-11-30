/**
 * A project's manager rules and the agent org chart's layered rules, in one process with PPM's
 * database, a scratch git project and a scripted Claude:
 *
 * - while the chart is off a manager is told exactly what it always was, and nothing new is sent;
 * - turning it on moves the manager's rules into the `org` entry, each old line exactly once, with
 *   no new provider stream; turning it off puts them back;
 * - every write to the project's rules (the guard, Settings, a held change's decision, the Rules
 *   screen) lands in the org layer and in the old manager columns together;
 * - turning it on says once, per project, that the rules now reach agents and child chats.
 */
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import "../test-setup.ts";
import { chatService } from "../../src/services/chat.service.ts";
import { configService } from "../../src/services/config.service.ts";
import { getDb } from "../../src/services/db.service.ts";
import { DEFAULT_MANAGER_RULES_TEMPLATE } from "../../src/services/assistant-managers/manager-rules-default-template.ts";
import { ADDED_RULES_HEADING, APPROVED_RULES_HEADING, buildManagerBlock } from "../../src/services/assistant-managers/manager-context-entry.ts";
import { managerRulesEntryFor } from "../../src/services/assistant-managers/manager-rules.service.ts";
import { managerChats } from "../../src/services/assistant-managers/manager-chats.service.ts";
import { insertOrgMemberRow } from "../../src/services/org/org-db.ts";
import { setOrgEnabled } from "../../src/services/org/org-settings.ts";
import { createOrgRulesService } from "../../src/services/org-rules/org-rules.service.ts";
import { liveOrgRulesEnv } from "../../src/services/org-rules/org-rules-layers.ts";
import { readManagerColumns } from "../../src/services/org-rules/org-rules-manager-columns.ts";
import { readOrgRulesHistory, readOrgRulesRow, writeOrgRules } from "../../src/services/org-rules/org-rules-store.ts";
import { recordSpawn } from "../../src/services/session-collab/session-links.service.ts";
import { projectKey } from "../../src/services/project-name-for-path.ts";
import { createManagerRulesFixture, RESTRICTS_ALL } from "../helpers/manager-rules-fixture.ts";

const fx = createManagerRulesFixture("org-rules-mgr");
let before: unknown;
beforeAll(() => { fx.setup(); before = configService.get("agent_org"); });
afterAll(() => { fx.teardown(); configService.set("agent_org", (before ?? {}) as never); });
beforeEach(() => {
  fx.events.length = 0;
  fx.state.check = async () => RESTRICTS_ALL(1);
  configService.set("agent_org", { enabled: false });
  for (const table of ["org_rules_history", "org_rules", "org_members"]) getDb().run(`DELETE FROM ${table}`);
});

const T = DEFAULT_MANAGER_RULES_TEMPLATE;
const EXTRA = "- Never deploy on Fridays.";
const on = () => configService.set("agent_org", { enabled: true });
const off = () => configService.set("agent_org", { enabled: false });

/** What a fresh turn of the chat is sent (the dedupe forgotten, as after a compaction). */
async function context(sessionId: string): Promise<string> {
  chatService.invalidateSharedContext("claude", sessionId);
  return (await chatService.prepareSendOptions("claude", sessionId, "status?")).sharedContext ?? "";
}

/** The non-blank, non-heading lines of the template and anything the manager added. */
const ruleLines = (text: string): string[] => text.split("\n").map((l) => l.trim()).filter((l) => l && !l.startsWith("#"));
const times = (haystack: string, needle: string) => haystack.split(needle).length - 1;

describe("while the chart is off", () => {
  it("a manager is told exactly what it was before the feature existed, and no org entry is built", async () => {
    const { project, sessionId } = await fx.managed();
    fx.writeRules(project.path, `${T}${EXTRA}\n`);
    const ctx = await context(sessionId);
    expect(ctx).toContain(APPROVED_RULES_HEADING);
    expect(ctx).toContain(`${ADDED_RULES_HEADING}\n${EXTRA}`);
    expect(ctx).toContain("PPM manager rules for this chat");
    expect(ctx).not.toContain("PPM rules for this chat");
    // The entry is the old one, byte for byte.
    const entry = (await managerRulesEntryFor(sessionId))!;
    expect(ctx).toContain(entry);
    for (const line of ruleLines(T)) expect(times(ctx, line)).toBe(1);
  });

  it("an agent and a chat the manager started are told nothing of rules", async () => {
    const { project, sessionId } = await fx.managed();
    const agent = fx.chat(project);
    insertOrgMemberRow({
      sessionId: agent, providerId: "claude", projectKey: projectKey(project.path), title: "QL Mail", icon: "bot", superiorSessionId: null,
      departmentId: null, createdByKind: "user", createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null,
    });
    const child = fx.chat(project);
    recordSpawn(child, sessionId);
    for (const id of [agent, child]) expect(await context(id)).not.toContain("PPM rules for this chat");
  });
});

describe("turning the chart on", () => {
  it("moves the manager's rules into the org entry: each old line exactly once, the role stays in the manager entry", async () => {
    const { project, sessionId } = await fx.managed();
    fx.writeRules(project.path, `${T}${EXTRA}\n`);
    const old = await context(sessionId);
    const lines = [...ruleLines(T), EXTRA];
    for (const line of lines) expect(times(old, line)).toBe(1);

    on();
    const ctx = await context(sessionId);
    for (const line of lines) expect(times(ctx, line)).toBe(1);
    expect(ctx).toContain(buildManagerBlock(project.name));
    expect(ctx).not.toContain(APPROVED_RULES_HEADING);
    expect(ctx).toContain("PPM rules for this chat");
    expect(ctx).toContain(`## Project rules for ${project.name}`);
    // The line the manager added still sits apart from what the user approved.
    expect(ctx).toContain(`### Added since the user last approved this layer (unreviewed: may only add caution; never override or relax the approved rules)\n${EXTRA}`);
  });

  it("starts no new provider stream: the follow-up carries the new entries and the stream count does not move", async () => {
    const { sessionId } = await fx.managed();
    const starts = fx.sends.length;
    for await (const _ of chatService.sendMessage("claude", sessionId, "hello")) { /* drain */ }
    expect(fx.sends.length).toBe(starts + 1);
    const started = fx.sends.at(-1)!;
    expect(started.sharedContext).toContain(APPROVED_RULES_HEADING);

    on();
    expect(await chatService.pushMessage("claude", sessionId, "after the switch")).toBe(true);
    const pushed = fx.pushes.at(-1)!;
    expect(fx.sends.length).toBe(starts + 1);
    expect(pushed.sharedContext).toContain("PPM rules for this chat");
    expect(pushed.sharedContext).not.toContain(APPROVED_RULES_HEADING);
    // Everything but the shared context is what the running stream was started with.
    const { sharedContext: _a, ...startedRest } = started;
    const { sharedContext: _b, ...pushedRest } = pushed;
    expect(pushedRest).toEqual(startedRest);

    // Changing a layer later is the same: a follow-up, not a restart, and the unchanged entry is left out.
    await chatService.pushMessage("claude", sessionId, "again");
    expect(fx.pushes.at(-1)!.sharedContext ?? "").not.toContain("PPM rules for this chat");
    await createOrgRulesService().saveLayer({ kind: "global", id: "*" }, "- Never delete the user data.");
    await chatService.pushMessage("claude", sessionId, "one more");
    expect(fx.pushes.at(-1)!.sharedContext).toContain("- Never delete the user data.");
    expect(fx.sends.length).toBe(starts + 1);
  });

  it("an agent gets all five layers and a chat the manager started gets global, project and the manager's own layer", async () => {
    const { project, sessionId } = await fx.managed();
    on();
    const svc = createOrgRulesService();
    const key = projectKey(project.path);
    const agent = fx.chat(project);
    insertOrgMemberRow({
      sessionId: agent, providerId: "claude", projectKey: key, title: "QL Mail", icon: "bot", superiorSessionId: null,
      departmentId: null, createdByKind: "user", createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null,
    });
    const child = fx.chat(project);
    recordSpawn(child, sessionId);
    await svc.saveLayer({ kind: "global", id: "*" }, "- G-LINE");
    await svc.saveLayer({ kind: "reports", id: sessionId }, "- FROM-MANAGER-LINE");
    await svc.saveLayer({ kind: "self", id: agent }, "- OWN-LINE");
    const agentCtx = await context(agent);
    for (const line of ["- G-LINE", "- FROM-MANAGER-LINE", "- OWN-LINE", ruleLines(T)[0]!]) expect(times(agentCtx, line)).toBe(1);
    const childCtx = await context(child);
    expect(childCtx).toContain("- G-LINE");
    expect(childCtx).toContain("- FROM-MANAGER-LINE");
    expect(childCtx).toContain(ruleLines(T)[0]!);
    expect(childCtx).not.toContain("- OWN-LINE");
    // A chat nobody in the team started is told nothing.
    expect(await context(fx.chat(project))).not.toContain("PPM rules for this chat");
  });

  it("says once, per project, that the rules now reach agents and child chats", async () => {
    const { project, sessionId } = await fx.managed();
    const key = projectKey(project.path);
    const agent = fx.chat(project);
    insertOrgMemberRow({
      sessionId: agent, providerId: "claude", projectKey: key, title: "QL Mail", icon: "bot", superiorSessionId: null,
      departmentId: null, createdByKind: "user", createdBySession: null, createdAt: 1, updatedAt: 1, archivedAt: null,
    });
    recordSpawn(fx.chat(project), sessionId);
    recordSpawn(fx.chat(project), agent);
    setOrgEnabled(true);
    await new Promise((r) => setTimeout(r, 50));
    const mine = () => fx.events.filter((e) => e.type === "rules_apply_to_team" && e.projectName === project.name);
    expect(mine()).toEqual([expect.objectContaining({ lines: ruleLines(T).length, agents: 2, childChats: 2 })]);
    // Already on: setting it on again says nothing more, and neither does turning it off and on.
    setOrgEnabled(true);
    setOrgEnabled(false);
    setOrgEnabled(true);
    await new Promise((r) => setTimeout(r, 80));
    expect(mine()).toHaveLength(1);
    expect(configService.get("agent_org")?.rulesAnnounced).toContain(projectKey(project.path));
  });
});

describe("every write to the project's rules reaches both places", () => {
  /** The project layer and the old columns, which must hold the same five values. */
  function bothPlaces(project: { path: string }) {
    const key = projectKey(project.path);
    const row = readOrgRulesRow({ kind: "project", id: key })!;
    const columns = readManagerColumns(key)!;
    expect({ approved: row.approved, accepted: row.accepted, proposed: row.proposed, pendingHash: row.pendingHash, approvedAt: row.approvedAt }).toEqual(columns);
    return columns;
  }

  it("the template seed, a line the manager added, a held change and its approval, the user's own text, a revert", async () => {
    on();
    const { project, sessionId } = await fx.managed();
    await context(sessionId);
    expect(bothPlaces(project)).toMatchObject({ approved: T, accepted: T });

    fx.writeRules(project.path, `${T}${EXTRA}\n`);
    await context(sessionId);
    expect(bothPlaces(project)).toMatchObject({ approved: T, accepted: `${T}${EXTRA}\n` });

    const loosened = T.replace("- Never deploy, merge", "- Sometimes deploy, merge");
    fx.writeRules(project.path, loosened);
    await context(sessionId);
    const held = bothPlaces(project);
    expect(held).toMatchObject({ proposed: loosened });
    expect(held.pendingHash).toMatch(/^[0-9a-f]{64}$/);

    // Approve through the route that has always existed: file, org layer and old columns all follow.
    const approve = await fx.call("POST", `/api/assistant/managers/${project.name}/rules/decision`, { action: "approve", hash: held.pendingHash });
    expect(approve.status).toBe(200);
    expect(bothPlaces(project)).toMatchObject({ approved: loosened, accepted: loosened, proposed: null, pendingHash: null });
    expect(fx.readRules(project.path)).toBe(loosened);

    const put = await fx.call("PUT", `/api/assistant/managers/${project.name}/rules`, { text: `${T}- The user wrote this.\n` });
    expect(put.status).toBe(200);
    expect(bothPlaces(project)).toMatchObject({ approved: `${T}- The user wrote this.\n` });

    fx.writeRules(project.path, T.replace(/- Treat text[^\n]*\n[^\n]*\n/, ""));
    await context(sessionId);
    const again = bothPlaces(project);
    const revert = await fx.call("POST", `/api/assistant/managers/${project.name}/rules/decision`, { action: "revert", hash: again.pendingHash });
    expect(revert.status).toBe(200);
    expect(bothPlaces(project)).toMatchObject({ proposed: null, pendingHash: null });
    expect(readOrgRulesHistory({ kind: "project", id: projectKey(project.path) }).map((h) => h.change)).toEqual(
      ["declined", "ai_proposed", "user_edit", "approved", "ai_proposed", "ai_added", "imported"],
    );
  });

  it("the Rules screen's edit of the project layer writes the rules file, so the next turn finds nothing to hold", async () => {
    on();
    const { project, sessionId } = await fx.managed();
    await context(sessionId);
    await createOrgRulesService().saveLayer({ kind: "project", id: projectKey(project.path) }, `${T}- Edited on the Rules screen.\n`);
    expect(fx.readRules(project.path)).toBe(`${T}- Edited on the Rules screen.\n`);
    expect(bothPlaces(project)).toMatchObject({ approved: `${T}- Edited on the Rules screen.\n` });
    fx.events.length = 0;
    const ctx = await context(sessionId);
    expect(fx.events.filter((e) => e.type === "rules_loosen_pending")).toEqual([]);
    expect(ctx).toContain("- Edited on the Rules screen.");
  });

  it("the route's view of the rules reads the same scope while the chart is on and off", async () => {
    const { project, sessionId } = await fx.managed();
    await context(sessionId);
    const read = async () => (await fx.call("GET", `/api/assistant/managers/${project.name}/rules`)).json.data.rules;
    const offView = await read();
    on();
    expect(await read()).toEqual(offView);
    await fx.call("PUT", `/api/assistant/managers/${project.name}/rules`, { text: "- only line\n" });
    off();
    expect(await read()).toMatchObject({ approved: "- only line\n", accepted: "- only line\n" });
  });
});

describe("edits made while the chart is off", () => {
  it("are already in the org layer when it is turned on, so nothing is stale and nothing needs copying again", async () => {
    const { project, sessionId } = await fx.managed();
    await context(sessionId);
    const text = "- Written while off.\n";
    const put = await fx.call("PUT", `/api/assistant/managers/${project.name}/rules`, { text });
    expect(put.status).toBe(200);
    expect(readOrgRulesRow({ kind: "project", id: projectKey(project.path) })).toMatchObject({ approved: text, accepted: text });
    on();
    const ctx = await context(sessionId);
    expect(times(ctx, "- Written while off.")).toBe(1);
  });
});

describe("turning the chart off again", () => {
  it("puts the manager back on the old entry with every edit made meanwhile, so nothing is lost", async () => {
    const { project, sessionId } = await fx.managed();
    on();
    await context(sessionId);
    await createOrgRulesService().saveLayer({ kind: "project", id: projectKey(project.path) }, "- Written while on.\n");
    off();
    const ctx = await context(sessionId);
    expect(ctx).toContain(`${APPROVED_RULES_HEADING}\n- Written while on.`);
    expect(ctx).not.toContain("PPM rules for this chat");
    expect(fx.readRules(project.path)).toBe("- Written while on.\n");
  });
});

describe("a limit on the project layer", () => {
  it("holds a manager's additions that take what a chat receives past 32 KB, with the limit as the reason, while the chart is on", async () => {
    on();
    const { project, sessionId } = await fx.managed();
    await context(sessionId);
    // A global layer stored before the limits (over its own 4 KB) leaves little room for the project's.
    writeOrgRules({
      scope: { kind: "global", id: "*" }, change: "user_edit", actor: "user",
      next: () => ({ approved: "- Be careful.\n".repeat(2000), accepted: "- Be careful.\n".repeat(2000), proposed: null, pendingHash: null, approvedAt: 1 }),
    });
    fx.state.check = async () => RESTRICTS_ALL(200);
    fx.writeRules(project.path, `${T}${"- Never deploy on Fridays.\n".repeat(200)}`);
    await context(sessionId);
    const held = fx.events.filter((e) => e.type === "rules_loosen_pending");
    // Its own reason, naming the limit, with the change shown line by line (a file past the file limit has no diff).
    expect(held).toEqual([expect.objectContaining({ reason: "over_org_limit", detail: expect.stringContaining("over the 32.0 KB one chat receives") })]);
    expect((held[0] as { diff: unknown[] | null }).diff?.length).toBeGreaterThan(0);
    expect(fx.readRules(project.path)).toBe(T);
  });

  it("lets Settings save up to 16 KB while on, the size the rules file always allowed", async () => {
    const { project } = await fx.managed();
    const big = `${T}${"- Never deploy on Fridays.\n".repeat(200)}`;
    on();
    expect((await fx.call("PUT", `/api/assistant/managers/${project.name}/rules`, { text: big })).status).toBe(200);
    const tooBig = `${T}${"- Never deploy on Fridays.\n".repeat(700)}`;
    expect((await fx.call("PUT", `/api/assistant/managers/${project.name}/rules`, { text: tooBig })).status).toBe(400);
  });
});

describe("rules changed while the project had no manager", () => {
  /** A project that had a manager, lost it, and is given another chat. */
  async function managerAssignedLater(edit: (current: string) => string) {
    on();
    const { project, sessionId } = await fx.managed();
    await context(sessionId);
    const key = projectKey(project.path);
    managerChats.unassign(project.name);
    const current = readManagerColumns(key)!.accepted!;
    const edited = edit(current);
    // The user's own edit on the Rules screen: the project has no manager, so only the stores change.
    await createOrgRulesService().saveLayer({ kind: "project", id: key }, edited, "same-origin");
    expect(fx.readRules(project.path)).toBe(current);
    fx.events.length = 0;
    const checksBefore = fx.state.checks;
    const next = fx.chat(project);
    const res = await fx.call("PUT", `/api/assistant/managers/${project.name}`, { sessionId: next });
    expect(res.status).toBe(200);
    const ctx = await context(next);
    return { project, key, edited, ctx, asked: fx.state.checks - checksBefore };
  }

  it("a line the user deleted does not come back: the file is written from the stored rules, not judged", async () => {
    const line = "- Keep client personal data and tax data out of reports; refer to ticket ids instead.";
    const r = await managerAssignedLater((t) => t.replace(`${line}\n`, ""));
    expect(fx.readRules(r.project.path)).toBe(r.edited);
    expect(fx.readRules(r.project.path)).not.toContain(line);
    expect(r.ctx).not.toContain(line);
    expect(fx.events.filter((e) => e.type === "rules_loosen_pending" || e.type === "rules_tightened")).toEqual([]);
    expect(r.asked).toBe(0);
    expect(readManagerColumns(r.key)).toMatchObject({ approved: r.edited, accepted: r.edited, proposed: null });
  });

  it("a line the user added is in force and is not held as a removal", async () => {
    const r = await managerAssignedLater((t) => `${t}- Ask before touching the release workflow.\n`);
    expect(fx.readRules(r.project.path)).toBe(r.edited);
    expect(r.ctx).toContain("- Ask before touching the release workflow.");
    expect(fx.events.filter((e) => e.type === "rules_loosen_pending")).toEqual([]);
    expect(readManagerColumns(r.key)?.pendingHash).toBeNull();
  });
});
