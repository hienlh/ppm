/**
 * A chat's `session_schedule_propose_script` and `session_schedule_set_enabled` against the real
 * card broker, the real deferred cards and a test database: nothing is created or changed until
 * the card is allowed, what is created is what the card showed, a file that changed while the card
 * waited creates nothing, and a schedule of another project or chat reads exactly like one that
 * does not exist. A script proposal never holds the call: it answers "pending" at once, and the
 * chat is told the outcome later, as a message.
 */
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { openTestDb, setDb } from "../../../src/services/db.service.ts";
import { getSchedule, getSchedules, insertSchedule } from "../../../src/services/scheduler-db.service.ts";
import { createCollabApprovalBroker } from "../../../src/services/session-collab/collab-approval-broker.ts";
import {
  scheduleProposalToolCall, type ScheduleProposalToolEnv,
} from "../../../src/services/session-collab/collab-schedule-proposals.ts";
import { createProposedSchedule, proposalStaleReason } from "../../../src/services/schedule-proposals/script-proposal-create.ts";
import { createDeferredApprovals, type DeferredApprovals } from "../../../src/services/deferred-approvals/deferred-approvals.service.ts";
import { memoryDeferredApprovalsStore, type DeferredApprovalRecord } from "../../../src/services/deferred-approvals/deferred-approvals-store.ts";
import { executeScriptProposal } from "../../../src/services/deferred-approvals/deferred-script-proposal.ts";
import { DEFERRED_APPROVAL_TTL_MS, MAX_DEFERRED_PER_CHAT } from "../../../src/shared/deferred-approvals.ts";
import { setScheduleEnabled } from "../../../src/services/schedule-proposals/schedule-toggle.ts";
import type { ScheduleTargetDeps } from "../../../src/services/session-schedules/session-schedule-target.ts";
import type { SessionCollabApprovalRequest, SessionCollabScheduleApproval } from "../../../src/shared/session-collab.ts";

const CHAT = "chat-proposer-1";
const OTHER_CHAT = "chat-proposer-2";
const SCRIPT = "export default async function main(ctx) { ctx.log(\"tick\"); }\n";
let root: string, projectPath: string, otherPath: string;
let cards: SessionCollabApprovalRequest[];
let provider: string;
let changes: number;
let unattendedNow = false;
let now = Date.UTC(2026, 11, 3, 8, 0, 0);
let timers: Array<{ at: number; fn: () => void; live: boolean }> = [];
/** What the chat was told about its deferred cards, in order. */
let told: Array<{ id: string; text: string }>;
let deferredShown: DeferredApprovalRecord[];
let deferred: DeferredApprovals;
const advance = async (ms: number) => {
  now += ms;
  for (const t of timers) if (t.live && t.at <= now) { t.live = false; t.fn(); }
  await Bun.sleep(0);
};

const broker = createCollabApprovalBroker({
  chat: () => ({ announce: (_s, event) => { cards.push(event); return true; }, resolved: () => {} }),
  unattended: () => unattendedNow,
});

const target: ScheduleTargetDeps = {
  canonical: (id) => id,
  stored: (id, read) => read(id),
  isDesign: () => false,
  isAssistant: () => false,
  hasClaudeTranscript: () => false,
  projectByPath: (p) => (p === projectPath ? { name: "proj", path: projectPath } : p === otherPath ? { name: "other", path: otherPath } : null),
  projectPath: (id) => (id === CHAT ? projectPath : id === OTHER_CHAT ? otherPath : null),
  provider: () => "claude",
};

const env: ScheduleProposalToolEnv = {
  target,
  ask: (sessionId, input: SessionCollabScheduleApproval, signal) => broker.request(sessionId, input, signal),
  defer: (input) => deferred.propose(input),
  providerId: () => provider,
  card: () => ({ nextRuns: (_c, _z, n) => Array.from({ length: n }, (_, i) => `run ${i + 1}`), machineZone: "Asia/Saigon", chat: () => null }),
  create: createProposedSchedule,
  setEnabled: setScheduleEnabled,
  changed: () => { changes++; },
  unattended: () => unattendedNow,
};

type Result = { content: Array<{ text: string }>; isError?: boolean };
const text = (r: unknown) => (r as Result).content[0]!.text;
const propose = (args: Record<string, unknown>, session = CHAT) => scheduleProposalToolCall(env, session, "propose", args) as Promise<Result>;
const toggle = (args: Record<string, unknown>, session = CHAT) => scheduleProposalToolCall(env, session, "set_enabled", args) as Promise<Result>;

/** Waits for the card the pending call shows, then answers it. */
async function answer(choice: "allow_once" | "deny"): Promise<SessionCollabApprovalRequest> {
  for (let i = 0; i < 50 && cards.length === 0; i++) await Bun.sleep(5);
  const card = cards.at(-1)!;
  expect(broker.answer(card.requestId, { answer: choice })).toMatchObject({ ok: true });
  return card;
}

const fields = { name: "Watch", cron: "0 */5 * * * *", script: SCRIPT, timezone: "Europe/London", permissionMode: "default" };

beforeAll(() => {
  root = mkdtempSync(join(tmpdir(), "ppm-proposal-tools-"));
  projectPath = join(root, "proj");
  otherPath = join(root, "other");
  mkdirSync(projectPath, { recursive: true });
  mkdirSync(otherPath, { recursive: true });
});
afterAll(() => rmSync(root, { recursive: true, force: true }));
beforeEach(() => {
  setDb(openTestDb());
  cards = [];
  provider = "claude";
  changes = 0;
  unattendedNow = false;
  timers = [];
  told = [];
  deferredShown = [];
  deferred = createDeferredApprovals({
    store: memoryDeferredApprovalsStore(),
    now: () => now,
    setTimer: (fn, ms) => { const t = { at: now + ms, fn, live: true }; timers.push(t); return () => { t.live = false; }; },
    newId: () => `deferred-${crypto.randomUUID()}`,
    canonical: (id) => id,
    execute: async (r) => executeScriptProposal(r, {
      projectRegistered: (p) => p === projectPath || p === otherPath,
      providerId: () => provider,
      staleReason: proposalStaleReason,
      create: createProposedSchedule,
      changed: () => { changes++; },
    }),
    shown: (r) => { deferredShown.push(r); },
    resolved: () => {},
    tell: async (r, t) => { told.push({ id: r.id, text: t }); },
  });
});

/** Proposes, expects "pending", and answers the card it left. */
async function proposeAndAnswer(args: Record<string, unknown>, approved: boolean, before?: () => void) {
  const res = await propose(args);
  expect(res.isError).toBeFalsy();
  const out = JSON.parse(text(res)) as { pending: boolean; card: string };
  expect(out.pending).toBe(true);
  // Nothing exists while the card waits: the call has already returned.
  expect(getSchedules()).toHaveLength(0);
  before?.();
  return { out, answered: await deferred.answer(out.card, approved) };
}

describe("session_schedule_propose_script", () => {
  it("answers pending at once; allowed later, it creates exactly what the card showed, on, and tells the chat", async () => {
    const { out, answered } = await proposeAndAnswer(fields, true);
    // The card left in PPM shows the whole script and can be allowed only there.
    expect(deferredShown).toHaveLength(1);
    expect(deferredShown[0]!.input).toMatchObject({ kind: "schedule", action: "create_script" });
    const shown = (deferredShown[0]!.input as SessionCollabScheduleApproval).summary;
    expect(shown.body!.text).toBe(SCRIPT);
    expect(shown.reviewInPpm).toBeTruthy();
    // No card ever went to the chat's approval slot: nothing there holds its turn.
    expect(cards).toHaveLength(0);
    expect(answered).toMatchObject({ ok: true, status: "allowed" });
    const [row] = getSchedules();
    expect(row).toMatchObject({ kind: "script", script: SCRIPT, project_path: projectPath, timezone: "Europe/London", enabled: 1, cron_expr: "0 */5 * * * *", permission_mode: "default" });
    // The proposing chat is its creator, so that chat's footer chip lists the script.
    expect(row!.created_by_session_id).toBe(CHAT);
    expect(changes).toBe(1);
    expect(told).toEqual([{ id: out.card, text: expect.stringContaining(`created as schedule #${row!.id}`) }]);
  });

  it("creates nothing when the user denies, and tells the chat so", async () => {
    const { answered } = await proposeAndAnswer(fields, false);
    expect(answered).toMatchObject({ ok: true, status: "denied" });
    expect(getSchedules()).toHaveLength(0);
    expect(told[0]!.text).toContain("denied");
  });

  it("creates nothing when its file changed while the card waited", async () => {
    const file = join(projectPath, "watch.ppm-schedule.json");
    const template = { ppmScheduleTemplate: 1, name: "From file", kind: "script", mode: "tick", cron: "0 */5 * * * *", script: SCRIPT };
    writeFileSync(file, JSON.stringify(template));
    const { answered } = await proposeAndAnswer({ file }, true, () => {
      writeFileSync(file, JSON.stringify({ ...template, script: "export default async () => { /* something else */ }" }));
    });
    expect(answered).toMatchObject({ ok: true, status: "stale" });
    expect(told[0]!.text).toContain("Nothing was created");
    expect(getSchedules()).toHaveLength(0);
  });

  it("creates nothing when the default provider changed while the card waited", async () => {
    const { answered } = await proposeAndAnswer(fields, true, () => { provider = "codex"; });
    expect(answered).toMatchObject({ ok: true, status: "stale" });
    expect(told[0]!.text).toContain("default provider changed");
    expect(getSchedules()).toHaveLength(0);
  });

  it("runs only in the chat's own project: a file elsewhere is refused before any card", async () => {
    const file = join(otherPath, "x.ppm-schedule.json");
    writeFileSync(file, JSON.stringify({ ppmScheduleTemplate: 1, name: "x", kind: "script", mode: "tick", cron: "0 */5 * * * *", script: SCRIPT }));
    const res = await propose({ file });
    expect(res.isError).toBe(true);
    expect(cards).toHaveLength(0);
    expect(deferredShown).toHaveLength(0);
  });

  it("gives the same proposal its waiting card again, and refuses past the per-chat limit", async () => {
    const first = JSON.parse(text(await propose(fields)));
    const again = JSON.parse(text(await propose(fields)));
    expect(again.card).toBe(first.card);
    expect(deferredShown).toHaveLength(1);
    for (let i = 1; i < MAX_DEFERRED_PER_CHAT; i++) expect((await propose({ ...fields, name: `Watch ${i}` })).isError).toBeFalsy();
    const over = await propose({ ...fields, name: "One too many" });
    expect(over.isError).toBe(true);
    expect(text(over)).toContain("already wait");
    // Another chat has an allowance of its own.
    expect((await propose({ ...fields, name: "Elsewhere" }, OTHER_CHAT)).isError).toBeFalsy();
  });

  it("asks nobody in a turn PPM started with nobody in it, not even with a card left for later", async () => {
    unattendedNow = true;
    const res = await propose(fields);
    expect(res.isError).toBe(true);
    expect(text(res)).toContain("unattended");
    expect(deferredShown).toHaveLength(0);
  });

  it("expires after a day with nothing done, tells the chat, and a late answer does nothing", async () => {
    const out = JSON.parse(text(await propose(fields)));
    await advance(DEFERRED_APPROVAL_TTL_MS + 1);
    expect(told).toEqual([{ id: out.card, text: expect.stringContaining("Nobody answered") }]);
    expect(await deferred.answer(out.card, true)).toMatchObject({ ok: false, status: 409 });
    expect(getSchedules()).toHaveLength(0);
  });
});

describe("session_schedule_set_enabled", () => {
  const script = (path: string) => insertSchedule({
    name: "Existing", cron_expr: "0 */5 * * * *", provider_id: "claude", project_path: path, prompt: "", kind: "script",
    script: SCRIPT, permission_mode: "default", timeout_ms: 300_000, enabled: true,
  });
  const reminder = (session: string, path: string) => insertSchedule({
    name: "Remind", cron_expr: "0 9 * * *", provider_id: "claude", project_path: path, prompt: "check", kind: "session",
    target_session_id: session, enabled: true,
  });

  it("pauses and turns on the chat's own reminder at once, with no card", async () => {
    const id = reminder(CHAT, projectPath);
    expect(JSON.parse(text(await toggle({ id, enabled: false }))).schedule.enabled).toBe(false);
    expect(getSchedule(id)!.enabled).toBe(0);
    expect(JSON.parse(text(await toggle({ id, enabled: true }))).schedule.enabled).toBe(true);
    expect(cards).toHaveLength(0);
  });

  it("pauses a script or prompt schedule of its project at once, with no card, and says which", async () => {
    const id = script(projectPath);
    const res = await toggle({ id, enabled: false });
    expect(res.isError).toBeFalsy();
    expect(cards).toHaveLength(0);
    expect(getSchedule(id)!.enabled).toBe(0);
    const out = JSON.parse(text(res));
    expect(out.paused).toEqual({ id, name: "Existing", kind: "script", project: "proj" });
    expect(out.note).toContain(`Paused schedule #${id} "Existing" (script) in project "proj"`);
    const prompt = insertSchedule({ name: "Nightly", cron_expr: "0 3 * * *", provider_id: "claude", project_path: projectPath, prompt: "go", kind: "prompt", enabled: true });
    expect(JSON.parse(text(await toggle({ id: prompt, enabled: false }))).paused).toMatchObject({ id: prompt, kind: "prompt" });
    expect(cards).toHaveLength(0);
    expect(changes).toBe(2);
  });

  it("pauses none of the project's schedules in a turn PPM started with nobody in it, but still the chat's own reminders", async () => {
    const id = script(projectPath);
    unattendedNow = true;
    const res = await toggle({ id, enabled: false });
    expect(res.isError).toBe(true);
    expect(text(res)).toContain("unattended");
    expect(cards).toHaveLength(0);
    expect(getSchedule(id)!.enabled).toBe(1);
    const own = reminder(CHAT, projectPath);
    expect((await toggle({ id: own, enabled: false })).isError).toBeFalsy();
    expect(getSchedule(own)!.enabled).toBe(0);
  });

  it("turns a script of its project back on only after the card is allowed, and not when denied", async () => {
    const id = script(projectPath);
    await toggle({ id, enabled: false });
    const denied = toggle({ id, enabled: true });
    expect((await answer("deny")).input).toMatchObject({ kind: "schedule", action: "enable" });
    expect((await denied).isError).toBe(true);
    expect(getSchedule(id)!.enabled).toBe(0);

    // Turning a script back on shows the script and is allowed only in PPM.
    const on = toggle({ id, enabled: true });
    const onCard = (await answer("allow_once")).input as SessionCollabScheduleApproval;
    expect(onCard.summary.body!.text).toBe(SCRIPT);
    expect(onCard.summary.reviewInPpm).toBeTruthy();
    expect((await on).isError).toBeFalsy();
    expect(getSchedule(id)!.enabled).toBe(1);
  });

  it("reads another project's schedule and another chat's reminder as missing", async () => {
    for (const id of [script(otherPath), reminder(OTHER_CHAT, otherPath), reminder(OTHER_CHAT, projectPath), 9999]) {
      const res = await toggle({ id, enabled: false });
      expect(res.isError).toBe(true);
      expect(text(res)).toContain(`no schedule with id ${id}`);
    }
    expect(cards).toHaveLength(0);
  });

  it("does not turn on a schedule that changed while the card waited", async () => {
    const id = script(projectPath);
    await toggle({ id, enabled: false });
    const call = toggle({ id, enabled: true });
    for (let i = 0; i < 50 && cards.length === 0; i++) await Bun.sleep(5);
    const { updateSchedule } = await import("../../../src/services/scheduler-db.service.ts");
    updateSchedule(id, { script: `${SCRIPT}// edited` });
    await answer("allow_once");
    expect(text(await call)).toContain("stale");
    expect(getSchedule(id)!.enabled).toBe(0);
  });
});
