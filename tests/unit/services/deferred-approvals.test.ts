/**
 * Deferred cards outlive the server: a card waiting when PPM stops waits again after it starts,
 * one whose day ran out while PPM was down expires at start, and each database keeps its own file.
 * Also the turn a card's outcome opens counts as one PPM started with nobody in it.
 */
import { afterEach, describe, expect, it } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createDeferredApprovals, type DeferredApprovalsEnv } from "../../../src/services/deferred-approvals/deferred-approvals.service.ts";
import {
  deferredApprovalsFileFor, fileDeferredApprovalsStore, memoryDeferredApprovalsStore, type DeferredApprovalsStore,
} from "../../../src/services/deferred-approvals/deferred-approvals-store.ts";
import { chatControl, isUnattendedTurn, markTurnUnattended, setChatControl, type ChatControl } from "../../../src/services/chat-control/chat-control.ts";
import { DEFERRED_APPROVAL_TTL_MS, isDeferredApprovalId } from "../../../src/shared/deferred-approvals.ts";
import type { SessionCollabScheduleApproval } from "../../../src/shared/session-collab.ts";

const dirs: string[] = [];
afterEach(() => { for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true }); });

const card: SessionCollabScheduleApproval = {
  kind: "schedule", action: "create_script", summary: { headline: "Create the script schedule \"Watch\"", facts: [] } as SessionCollabScheduleApproval["summary"],
};

function harness(store: DeferredApprovalsStore, startAt: number) {
  let now = startAt;
  const timers: Array<{ at: number; fn: () => void; live: boolean }> = [];
  const told: string[] = [];
  const env: DeferredApprovalsEnv = {
    store, now: () => now,
    setTimer: (fn, ms) => { const t = { at: now + ms, fn, live: true }; timers.push(t); return () => { t.live = false; }; },
    newId: () => `deferred-${crypto.randomUUID()}`,
    canonical: (id) => id,
    execute: async () => ({ status: "allowed", message: "done" }),
    shown: () => {}, resolved: () => {},
    tell: async (_r, text) => { told.push(text); },
  };
  const service = createDeferredApprovals(env);
  return {
    service, told,
    advance: async (ms: number) => {
      now += ms;
      for (const t of timers) if (t.live && t.at <= now) { t.live = false; t.fn(); }
      await Bun.sleep(0);
    },
  };
}

const proposal = { sessionId: "chat-1", projectName: "p", projectPath: "/p", providerId: "claude", kind: "create_script" as const, input: card, payload: {}, dedupeKey: "k" };

describe("deferred cards across a restart", () => {
  it("a waiting card waits again after a restart, and one whose day ran out meanwhile expires at start", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ppm-deferred-"));
    dirs.push(dir);
    const file = deferredApprovalsFileFor(join(dir, "ppm.db"))!;
    const t0 = Date.UTC(2026, 11, 3, 8, 0, 0);

    const before = harness(fileDeferredApprovalsStore(file), t0);
    before.service.start();
    const made = before.service.propose(proposal);
    expect(made.ok).toBe(true);
    const id = (made as { id: string }).id;
    expect(isDeferredApprovalId(id)).toBe(true);
    before.service.stop();

    // Started again an hour later: still waiting, still answerable.
    const later = harness(fileDeferredApprovalsStore(file), t0 + 60 * 60_000);
    later.service.start();
    expect(later.service.listForSession("chat-1").map((c) => c.id)).toEqual([id]);
    later.service.stop();

    // Started again after its day: it expires at once and the chat is told.
    const afterDay = harness(fileDeferredApprovalsStore(file), t0 + DEFERRED_APPROVAL_TTL_MS + 60_000);
    afterDay.service.start();
    await afterDay.advance(0);
    expect(afterDay.told).toEqual([expect.stringContaining("Nobody answered")]);
    expect(afterDay.service.listForSession("chat-1")).toEqual([]);
    expect(await afterDay.service.answer(id, true)).toMatchObject({ ok: false, status: 409 });
  });

  it("keeps each database's cards in a file of its own", () => {
    expect(deferredApprovalsFileFor("/h/.ppm/ppm.db")).toBe(join("/h/.ppm", "deferred-approvals.json"));
    expect(deferredApprovalsFileFor("/h/.ppm/ppm.dev.db")).toBe(join("/h/.ppm", "deferred-approvals.dev.json"));
    expect(deferredApprovalsFileFor(":memory:")).toBeNull();
  });

  it("refuses a second answer while the first is being carried out", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ppm-deferred-"));
    dirs.push(dir);
    let release!: () => void;
    const slow = createDeferredApprovals({
      store: fileDeferredApprovalsStore(join(dir, "d2.json")), now: () => Date.now(), setTimer: () => () => {}, newId: () => `deferred-${crypto.randomUUID()}`,
      canonical: (id) => id, shown: () => {}, resolved: () => {}, tell: async () => {},
      execute: () => new Promise((resolve) => { release = () => resolve({ status: "allowed", message: "done" }); }),
    });
    const id = (slow.propose(proposal) as { id: string }).id;
    const first = slow.answer(id, true);
    expect(await slow.answer(id, false)).toMatchObject({ ok: false, status: 409 });
    release();
    expect(await first).toMatchObject({ ok: true, status: "allowed" });
  });
});

describe("a card whose stored request changed after it was shown", () => {
  it("runs nothing, says why, and tells the chat", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ppm-deferred-"));
    dirs.push(dir);
    const file = join(dir, "deferred-approvals.json");
    const make = () => {
      let ran = 0;
      const told: string[] = [];
      const service = createDeferredApprovals({
        store: fileDeferredApprovalsStore(file), now: () => Date.now(), setTimer: () => () => {}, newId: () => `deferred-${crypto.randomUUID()}`,
        canonical: (id) => id, shown: () => {}, resolved: () => {}, tell: async (_r, t) => { told.push(t); },
        execute: async () => { ran++; return { status: "allowed", message: "done" }; },
      });
      return { service, told, ran: () => ran };
    };
    const first = make();
    const id = (first.service.propose({ ...proposal, payload: { proposal: { script: "shown();" } } }) as { id: string }).id;
    // Edited on disk while PPM was down: what would run is no longer what the user read.
    const saved = JSON.parse(readFileSync(file, "utf8"));
    saved.records[0].payload.proposal.script = "somethingElse();";
    writeFileSync(file, JSON.stringify(saved));
    const after = make();
    after.service.start();
    expect(await after.service.answer(id, true)).toMatchObject({ ok: false, status: 409, error: expect.stringContaining("no longer matches") });
    expect(after.ran()).toBe(0);
    expect(after.told).toEqual([expect.stringContaining("no longer matches")]);
  });
});

describe("a card read back from its file after a restart", () => {
  it("still runs when nothing changed: the hash survives the round trip", async () => {
    const dir = mkdtempSync(join(tmpdir(), "ppm-deferred-"));
    dirs.push(dir);
    const file = join(dir, "deferred-approvals.json");
    const make = () => createDeferredApprovals({
      store: fileDeferredApprovalsStore(file), now: () => Date.now(), setTimer: () => () => {}, newId: () => `deferred-${crypto.randomUUID()}`,
      canonical: (id) => id, shown: () => {}, resolved: () => {}, tell: async () => {},
      execute: async () => ({ status: "allowed", message: "done" }),
    });
    const id = (make().propose({ ...proposal, payload: { proposal: { script: "shown();", inputs: [], nothing: undefined }, providerId: "claude" } }) as { id: string }).id;
    const after = make();
    after.start();
    expect(await after.answer(id, true)).toMatchObject({ ok: true, status: "allowed" });
  });
});

describe("a card whose run cannot be recorded first", () => {
  it("is not run at all, and can be allowed again once saving works", async () => {
    let failExecuting = true;
    const kept = memoryDeferredApprovalsStore();
    const store: DeferredApprovalsStore = {
      load: () => kept.load(),
      save: (records) => {
        if (failExecuting && records.some((r) => r.status === "executing")) throw new Error("disk full");
        kept.save(records);
      },
    };
    let ran = 0;
    const service = createDeferredApprovals({
      store, now: () => Date.now(), setTimer: () => () => {}, newId: () => `deferred-${crypto.randomUUID()}`,
      canonical: (id) => id, shown: () => {}, resolved: () => {}, tell: async () => {},
      execute: async () => { ran++; return { status: "allowed", message: "done" }; },
    });
    const id = (service.propose(proposal) as { id: string }).id;
    expect(await service.answer(id, true)).toMatchObject({ ok: false, status: 503 });
    expect(ran).toBe(0);
    expect(service.waiting(id)).not.toBeNull();
    failExecuting = false;
    expect(await service.answer(id, true)).toMatchObject({ ok: true, status: "allowed" });
    expect(ran).toBe(1);
  });
});

describe("a press after the card's deadline", () => {
  it("expires the card and runs nothing, even when the expiry timer has not fired yet", async () => {
    let now = Date.UTC(2026, 11, 4, 8, 0, 0);
    let ran = 0;
    const told: string[] = [];
    const service = createDeferredApprovals({
      store: memoryDeferredApprovalsStore(), now: () => now, setTimer: () => () => {}, newId: () => `deferred-${crypto.randomUUID()}`,
      canonical: (id) => id, shown: () => {}, resolved: () => {}, tell: async (_r, t) => { told.push(t); },
      execute: async () => { ran++; return { status: "allowed", message: "done" }; },
    });
    const id = (service.propose(proposal) as { id: string }).id;
    now += DEFERRED_APPROVAL_TTL_MS;
    expect(await service.answer(id, true)).toMatchObject({ ok: false, status: 409, error: expect.stringContaining("expired") });
    expect(ran).toBe(0);
    expect(told).toEqual([expect.stringContaining("Nobody answered")]);
  });
});

describe("the turn a deferred card's outcome opens", () => {
  // The chat socket layer registers the process-wide control on import; put it back for the files after this one.
  const before = chatControl();
  afterEach(() => setChatControl(before));

  it("is unattended while it is PPM's, and not once the user writes in it or a later turn starts", () => {
    let state: { turnOrigin: string; turnId: string } = { turnOrigin: "ppm_ui", turnId: "turn-1" };
    setChatControl({ liveState: () => state } as unknown as ChatControl);
    expect(isUnattendedTurn("chat-1")).toBe(false);
    markTurnUnattended("turn-1");
    expect(isUnattendedTurn("chat-1")).toBe(true);
    // The user typed into it: the turn is theirs.
    state = { turnOrigin: "ws", turnId: "turn-1" };
    expect(isUnattendedTurn("chat-1")).toBe(false);
    // Another PPM message's turn (a task decision the user chose) is an ordinary one.
    state = { turnOrigin: "ppm_ui", turnId: "turn-2" };
    expect(isUnattendedTurn("chat-1")).toBe(false);
  });
});
