/**
 * `/team` on Telegram, end to end against a fake Bot API: the chart (built by the real org service
 * and view) as one message that edits itself — listing, paging, the project filter, a member's
 * card with Open in PPM, what a "title" project keeps off the phone, Refresh, the command being
 * absent while the feature is off, and a deck's buttons after PPM restarts. No AI turn is involved.
 */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import "../test-setup.ts";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { configService } from "../../src/services/config.service.ts";
import {
  getDb, getSessionProjectPath, getSessionProvider, getSessionDesignSlug, resolveMigratedSession, sessionIdAliases,
  setSessionMetadata, setSessionProvider, upsertApprovedPairing,
} from "../../src/services/db.service.ts";
import { setOrgEnabled } from "../../src/services/org/org-settings.ts";
import { createOrgService } from "../../src/services/org/org.service.ts";
import { buildOrgView, type OrgViewEnv } from "../../src/services/org/org-view.ts";
import { assistantTelegramBridge } from "../../src/services/assistant-telegram/assistant-telegram.service.ts";
import { BRIDGE_STATE_ROW } from "../../src/services/assistant-telegram/assistant-telegram-state.ts";
import { TELEGRAM_API_BASE_ENV } from "../../src/services/telegram/telegram-api-base.ts";
import { startFakeTelegram, type FakeSentMessage } from "../helpers/fake-telegram-bot-api.ts";
import type { PpmConfig } from "../../src/types/config.ts";

const fake = startFakeTelegram();
process.env[TELEGRAM_API_BASE_ENV] = fake.url;

const home = process.env.PPM_HOME!;
const PHONE = 8_700_001;
const LINK = "https://ppm.example.com";
const ALPHA = { name: "alpha", path: join(home, "tg-team-alpha") };
const BETA = { name: "beta", path: join(home, "tg-team-beta") };

// ── What the chart is built from: the real org service and view over scripted live facts ──
let enabled = true;
const live = new Map<string, { phase: string; waitingFor: string | null }>();
const working = new Map<string, { id: string; number: number; title: string; projectKey: string }>();
let clock = 1_000;
const managers: Array<{ projectKey: string; sessionId: string; providerId: string }> = [];

const env = (): OrgViewEnv => ({
  enabled: () => enabled,
  projects: () => [ALPHA, BETA],
  managers: () => managers,
  mainAssistantSession: () => null,
  isAssistantSession: () => false,
  liveState: (id) => live.get(id) ?? null,
  resolve: resolveMigratedSession,
  aliases: (id) => sessionIdAliases(id),
  providerOf: getSessionProvider,
  titles: (ids) => Object.fromEntries(ids.map((id) => [id, `chat ${id.replace(/^tg-team-/, "")}`])),
  scheduleCounts: (ids) => new Map(ids.map((id) => [id, 2])),
  workingTasks: (ids) => new Map(ids.filter((id) => working.has(id)).map((id) => [id, working.get(id)!] as never)),
  childrenOf: () => [],
});
const org = () => createOrgService({
  enabled: () => true,
  projects: () => [ALPHA, BETA],
  managerOf: (key) => managers.find((m) => m.projectKey === key)?.sessionId ?? null,
  isAssistantSession: () => false,
  sessionFacts: (id) => ({ projectPath: getSessionProjectPath(id), providerId: getSessionProvider(id), designSlug: getSessionDesignSlug(id) }),
  resolve: resolveMigratedSession,
  aliases: (id) => sessionIdAliases(id),
  changed: () => {},
  now: () => ++clock,
  newId: () => crypto.randomUUID(),
});
function chat(id: string, project: typeof ALPHA): string {
  setSessionMetadata(id, project.name, project.path);
  setSessionProvider(id, "claude");
  return id;
}

const settle = () => assistantTelegramBridge.settle();
/** The newest deck, whatever it shows now (the list, or a member's card that was drawn over it). */
const teamMessage = (): FakeSentMessage => fake.sent(PHONE).findLast((m) => [m.text, ...m.history].some((t) => t.startsWith("👥")))!;
const buttonsOf = (m: FakeSentMessage) => (m.reply_markup?.inline_keyboard ?? []).map((row) => row.map((b) => b.text));
const button = (m: FakeSentMessage, text: string) => {
  const found = (m.reply_markup?.inline_keyboard ?? []).flat().find((b) => b.text === text);
  if (!found) throw new Error(`no button "${text}" in ${JSON.stringify(buttonsOf(m))}`);
  return found;
};
async function press(m: FakeSentMessage, text: string): Promise<string | undefined> {
  const before = fake.answers.length;
  fake.pressButton(PHONE, PHONE, m.message_id, button(m, text).callback_data!);
  await fake.waitFor(() => fake.answers.length > before);
  await settle();
  return fake.answers.at(-1)?.text;
}
async function send(text: string): Promise<void> {
  const before = fake.sent(PHONE).length;
  fake.pushText(PHONE, PHONE, text);
  await fake.waitFor(() => fake.sent(PHONE).length > before);
  await settle();
}
/** Waits until the deck's message says `part` (an edit goes out through the queue after the toast). */
const waitText = async (part: string) => { await fake.waitFor(() => teamMessage().text.includes(part)); return teamMessage(); };

let projectsBefore: PpmConfig["projects"] = [];
const clawbotBefore = configService.get("clawbot");
const orgBefore = configService.get("agent_org");
const startOptions = () => ({
  token: fake.token, client: { editIntervalMs: 0, sleep: async () => {} },
  debounceMs: 30, pollTimeoutS: 1, scaleDelay: (ms: number) => ms / 1000,
  chatLink: async (project: string, p: string | null, id: string) => `${LINK}/project/${project}?openChat=${p}/${id}`,
  team: {
    enabled: () => enabled,
    loadView: async () => buildOrgView(env()),
    detail: (path: string) => (path === BETA.path ? ("title" as const) : ("full" as const)),
  },
});

beforeAll(async () => {
  getDb().query("DELETE FROM config WHERE key = ?").run(BRIDGE_STATE_ROW);
  getDb().query("DELETE FROM clawbot_paired_chats").run();
  getDb().run("DELETE FROM org_members");
  getDb().run("DELETE FROM org_departments");
  upsertApprovedPairing(String(PHONE), String(PHONE), "Phone");
  for (const p of [ALPHA, BETA]) mkdirSync(p.path, { recursive: true });
  projectsBefore = [...configService.get("projects")];
  configService.set("projects", [...projectsBefore, ALPHA, BETA]);
  configService.set("clawbot", { enabled: true, show_tool_calls: false, debounce_ms: 30 } as never);

  const { projectKey } = await import("../../src/services/project-name-for-path.ts");
  managers.push({ projectKey: projectKey(ALPHA.path), sessionId: chat("tg-team-mgr-alpha", ALPHA), providerId: "claude" });
  managers.push({ projectKey: projectKey(BETA.path), sessionId: chat("tg-team-mgr-beta", BETA), providerId: "claude" });
  const o = org();
  o.addDepartment({ project: ALPHA.name, name: "Support" });
  for (let i = 1; i <= 8; i++) o.addMember({ project: ALPHA.name, sessionId: chat(`tg-team-a${i}`, ALPHA), title: `Alpha agent ${i}` });
  for (let i = 1; i <= 3; i++) o.addMember({ project: BETA.name, sessionId: chat(`tg-team-b${i}`, BETA), title: `Beta agent ${i}` });
  live.set("tg-team-a1", { phase: "streaming", waitingFor: null });
  live.set("tg-team-a2", { phase: "streaming", waitingFor: "approval" });
  working.set("tg-team-a1", { id: "t-1", number: 12, title: "Fix the payroll bug", projectKey: projectKey(ALPHA.path) });
  working.set("tg-team-b1", { id: "t-2", number: 3, title: "Secret client migration", projectKey: projectKey(BETA.path) });

  await assistantTelegramBridge.start(startOptions());
});

afterAll(async () => {
  await assistantTelegramBridge.stop();
  getDb().run("DELETE FROM org_members");
  getDb().run("DELETE FROM org_departments");
  getDb().query("DELETE FROM clawbot_paired_chats WHERE telegram_chat_id = ?").run(String(PHONE));
  configService.set("clawbot", clawbotBefore!);
  configService.set("agent_org", orgBefore ?? ({} as never));
  configService.set("projects", projectsBefore);
  fake.stop();
  delete process.env[TELEGRAM_API_BASE_ENV];
});

describe("while the agent org chart is off", () => {
  it("answers that /team is not available and keeps it out of /help", async () => {
    enabled = false;
    await send("/team");
    expect(fake.lastText(PHONE)).toContain("not available");
    expect(fake.sent(PHONE).some((m) => m.text.startsWith("👥"))).toBe(false);
    await send("/help");
    expect(fake.lastText(PHONE)).not.toContain("/team");
  });
});

describe("/team", () => {
  it("is in /help once the feature is on", async () => {
    enabled = true;
    setOrgEnabled(true);
    await send("/help");
    expect(fake.lastText(PHONE)).toContain("/team");
  });

  it("puts /team in the bot's menu when the switch turns on, and takes it out when it turns off, without a restart", async () => {
    const inMenu = () => fake.commands.some((c) => c.command === "team");
    await fake.waitFor(inMenu);
    setOrgEnabled(false);
    await fake.waitFor(() => !inMenu());
    setOrgEnabled(true);
    await fake.waitFor(inMenu);
  });

  it("lists the same members the chart has, in chart order, by project, with no AI turn", async () => {
    await send("/team");
    const m = teamMessage();
    const view = buildOrgView(env());
    const lines = m.text.split("\n");
    expect(lines[0]).toBe("👥 Team · 1 / 2");
    // First page: alpha's manager and its first nine agents' worth of rows.
    expect(lines).toContain("alpha");
    expect(lines.some((l) => l.includes("Manager") && l.includes("chat mgr-alpha"))).toBe(true);
    expect(lines.some((l) => l.includes("Alpha agent 1") && l.includes("working"))).toBe(true);
    expect(lines.some((l) => l.includes("Alpha agent 2") && l.includes("needs you"))).toBe(true);
    const total = view.projects.reduce((n, p) => n + 1 + p.members.length, 0);
    expect(total).toBe(2 + 8 + 3);
    expect(buttonsOf(m).at(-3)).toEqual(["‹", "1 / 2", "›"]);
    expect(buttonsOf(m).at(-2)).toEqual(["● All", "alpha", "beta"]);
    expect(buttonsOf(m).at(-1)).toEqual(["↻ Refresh"]);
  });

  it("pages by editing the one message", async () => {
    const before = fake.sent(PHONE).length;
    const first = teamMessage();
    await press(first, "›");
    const second = await waitText("2 / 2");
    expect(second.message_id).toBe(first.message_id);
    expect(fake.sent(PHONE)).toHaveLength(before);
    expect(second.text).toContain("Beta agent 3");
    expect(second.history.length).toBeGreaterThan(0);
    await press(second, "‹");
    await waitText("1 / 2");
  });

  it("filters to one project", async () => {
    await press(teamMessage(), "beta");
    const m = await waitText("· beta");
    expect(m.text).not.toContain("alpha");
    expect(m.text).toContain("Beta agent 1");
    expect(buttonsOf(m).at(-2)).toEqual(["All", "alpha", "● beta"]);
    await press(m, "All");
    await waitText("1 / 2");
  });

  it("opens a member's card with its superior, department, task, schedules, rule lines and an Open in PPM link", async () => {
    await press(teamMessage(), "🟢 Alpha agent 1");
    const m = await waitText("Working on");
    expect(m.text).toContain("Alpha agent 1");
    expect(m.text).toContain("Reports to: Manager");
    expect(m.text).toContain("Working on: alpha/12 Fix the payroll bug");
    expect(m.text).toContain("Schedules: 2");
    expect(m.text).toContain("Rules: 0 lines");
    const open = button(m, "Open in PPM");
    expect(open.url).toBe(`${LINK}/project/alpha?openChat=claude/tg-team-a1`);
    await press(m, "‹ Back");
    await waitText("1 / 2");
  });

  it("keeps a \"title\" project's chat titles, tasks and schedules off the phone", async () => {
    await press(teamMessage(), "beta");
    let m = await waitText("· beta");
    expect(m.text).not.toContain("chat tg-team");
    expect(m.text).not.toContain("chat mgr-beta");
    expect(m.text).toContain("Beta agent 1");
    await press(m, "⚪ Beta agent 1");
    m = await waitText("Reports to");
    expect(m.text).not.toContain("Secret client migration");
    expect(m.text).not.toContain("Working on");
    expect(m.text).not.toContain("Schedules");
    // Nothing the server sent for that project, in any version of the message, carried it.
    expect([m.text, ...m.history].join("\n")).not.toContain("Secret client migration");
    await press(m, "‹ Back");
    await press(await waitText("· beta"), "All");
    await waitText("1 / 2");
  });

  it("reads the chart again on Refresh", async () => {
    live.set("tg-team-a3", { phase: "streaming", waitingFor: null });
    await press(teamMessage(), "↻ Refresh");
    await fake.waitFor(() => teamMessage().text.includes("Alpha agent 3") && /Alpha agent 3.*working/.test(teamMessage().text));
    live.delete("tg-team-a3");
  });

  it("filters with /team <project> and names the projects when the name is unknown", async () => {
    await send("/team beta");
    expect(teamMessage().text.split("\n")[0]).toContain("beta");
    await send("/team nonesuch");
    expect(fake.lastText(PHONE)).toContain("No project called");
    expect(fake.lastText(PHONE)).toContain("alpha");
  });

  it("refuses a press once the feature has been turned off, and a new deck drops the old one's buttons", async () => {
    await send("/team");
    const older = teamMessage();
    const stale = button(older, "↻ Refresh").callback_data!;
    await send("/team");
    const newer = teamMessage();
    expect(newer.message_id).not.toBe(older.message_id);
    const before = fake.answers.length;
    fake.pressButton(PHONE, PHONE, older.message_id, stale);
    await fake.waitFor(() => fake.answers.length > before);
    expect(fake.answers.at(-1)?.text).toBe("This button is no longer valid.");

    enabled = false;
    expect(await press(newer, "↻ Refresh")).toBe("The team view is turned off.");
    enabled = true;
  });

  it("says a button is no longer valid after PPM restarts: decks live in memory", async () => {
    await send("/team");
    const m = teamMessage();
    const old = button(m, "›").callback_data!;
    await assistantTelegramBridge.stop();
    await assistantTelegramBridge.start(startOptions());
    const before = fake.answers.length;
    fake.pressButton(PHONE, PHONE, m.message_id, old);
    await fake.waitFor(() => fake.answers.length > before);
    expect(fake.answers.at(-1)?.text).toBe("This button is no longer valid.");
    // And /team works again on the new run.
    await send("/team");
    expect(teamMessage().message_id).not.toBe(m.message_id);
  });
});
