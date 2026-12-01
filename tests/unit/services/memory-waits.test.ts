import { afterEach, describe, expect, it } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  MemoryWaits, memoryWakeMessage, pickWakes, WAKE_SPACING_MS, type MemoryWait,
} from "../../../src/services/memory-guard/memory-waits.ts";
import { memoryWaitTool, memoryWaitToolDefinition, type MemoryWaitDeps } from "../../../src/services/session-collab/collab-memory-wait.ts";
import type { CollabCaller } from "../../../src/services/session-collab/collab-context.ts";
import { MAX_MEMORY_WAIT_HOURS, MEMORY_WAIT_TOOL } from "../../../src/shared/memory-wait-tool.ts";
import { decideHeavyGate } from "../../../src/services/memory-guard/heavy-command-gate.ts";

const MIN = 60_000;
const GB = 1024;
const wait = (id: string, freeGB: number, since: number, expiresAt = since + 600 * MIN): MemoryWait =>
  ({ sessionId: id, projectName: "p", providerId: "claude", freeGB, since, expiresAt });

describe("pickWakes", () => {
  const now = 1_000 * MIN;

  it("wakes the oldest wait whose amount is free, one per spacing", () => {
    const waits = [wait("new", 12, now - MIN), wait("old", 12, now - 10 * MIN), wait("big", 20, now - 30 * MIN)];
    expect(pickWakes(waits, 13 * GB, now, 0)).toEqual([{ wait: waits[1]!, why: "free" }]);
    expect(pickWakes(waits, 13 * GB, now, now - WAKE_SPACING_MS + 1)).toEqual([]);
    expect(pickWakes(waits, 11 * GB, now, 0)).toEqual([]);
    expect(pickWakes(waits, null, now, 0)).toEqual([]);
  });

  it("wakes every wait past its deadline, whatever the memory and the spacing", () => {
    const late = wait("late", 30, now - 600 * MIN, now - 1);
    expect(pickWakes([late, wait("fresh", 30, now)], null, now, now)).toEqual([{ wait: late, why: "expired" }]);
  });
});

describe("MemoryWaits", () => {
  let dir = "";
  afterEach(() => { if (dir) rmSync(dir, { recursive: true, force: true }); dir = ""; });

  it("takes woken waits off the list, spaces wakes and keeps a short grace for the woken", () => {
    let t = 100 * MIN;
    const w = new MemoryWaits({ file: () => null, now: () => t });
    w.set(wait("a", 12, t - 2 * MIN));
    w.set(wait("b", 12, t - MIN));
    expect(w.takeWakes(13 * GB).map((d) => d.wait.sessionId)).toEqual(["a"]);
    expect(w.isWaiting("a")).toBe(false);
    expect(w.recentlyWoken("a")).toBe(true);
    t += MIN;
    expect(w.takeWakes(13 * GB)).toEqual([]);
    t += WAKE_SPACING_MS;
    expect(w.takeWakes(13 * GB).map((d) => d.wait.sessionId)).toEqual(["b"]);
    expect(w.recentlyWoken("a")).toBe(false);
    expect(w.recentlyWoken("b")).toBe(true);
    expect(w.list()).toEqual([]);
  });

  it("asking again replaces the wait, and the list survives a restart through its file", () => {
    dir = mkdtempSync(join(tmpdir(), "ppm-memory-waits-"));
    const file = join(dir, "memory-waits.json");
    const first = new MemoryWaits({ file: () => file, now: () => 0 });
    first.set(wait("a", 12, 0));
    first.set({ ...wait("a", 16, 5), note: "run release.sh" });
    const second = new MemoryWaits({ file: () => file, now: () => 0 });
    expect(second.list()).toEqual([{ ...wait("a", 16, 5), note: "run release.sh" }]);
    expect(second.clear("a")).toBe(true);
    expect(JSON.parse(readFileSync(file, "utf-8"))).toEqual([]);
  });

  it("ignores an unreadable or malformed file and keeps only well-formed waits", () => {
    dir = mkdtempSync(join(tmpdir(), "ppm-memory-waits-"));
    const file = join(dir, "memory-waits.json");
    writeFileSync(file, JSON.stringify([wait("ok", 12, 0), { sessionId: "bad", freeGB: "12" }]));
    expect(new MemoryWaits({ file: () => file, now: () => 0 }).list().map((x) => x.sessionId)).toEqual(["ok"]);
    writeFileSync(file, "{not json");
    expect(new MemoryWaits({ file: () => file, now: () => 0 }).list()).toEqual([]);
  });
});

describe("memoryWakeMessage", () => {
  it("says the memory is back, or that the wait ran out, and hands the note back", () => {
    const d = { wait: { ...wait("a", 12, 0), note: "run the e2e" }, why: "free" as const };
    const free = memoryWakeMessage(d, 12.6 * GB);
    expect(free).toStartWith("[PPM] Memory is back: you asked PPM (memory_wait) to wake you at 12 GB free (12.6 GB free now).");
    expect(free).toEndWith("Your note: run the e2e");
    expect(memoryWakeMessage({ ...d, why: "expired" }, 9 * GB)).toStartWith("[PPM] Your memory wait ran out");
  });
});

describe("memory_wait tool", () => {
  const caller: CollabCaller = {
    sessionId: "s1", providerId: "claude", projectName: "ppm", projectPath: "/p", title: "t", kind: "session" as CollabCaller["kind"], unattended: false,
  };
  const setup = (freeMB: number | null) => {
    const waits = new MemoryWaits({ file: () => null, now: () => 1_000 });
    const deps: MemoryWaitDeps = { waits, readFreeMB: async () => freeMB, now: () => 1_000 };
    return { waits, deps };
  };
  const answer = (r: unknown) => JSON.parse((r as { content: Array<{ text: string }> }).content[0]!.text);

  it("is listed under its name and asks the chat to end its turn", () => {
    const def = memoryWaitToolDefinition();
    expect(def.name).toBe(MEMORY_WAIT_TOOL);
    expect(def.description).toContain("END YOUR TURN");
    expect(def.inputSchema.required).toEqual(["free_gb"]);
  });

  it("records a wait for the caller's own chat when the memory is not free yet", async () => {
    const { waits, deps } = setup(10.5 * GB);
    const r = answer(await memoryWaitTool(deps, caller, { free_gb: 12, hours: 2, note: "  release  " }));
    expect(r).toMatchObject({ status: "waiting", free_gb: 12, free_now_gb: 10.5 });
    expect(r.message).toContain("End your turn now");
    expect(waits.get("s1")).toEqual({ sessionId: "s1", projectName: "ppm", providerId: "claude", freeGB: 12, note: "release", since: 1_000, expiresAt: 1_000 + 2 * 3_600_000 });
  });

  it("sets no wait when the memory is already free, and 0 cancels one", async () => {
    const { waits, deps } = setup(14 * GB);
    expect(answer(await memoryWaitTool(deps, caller, { free_gb: 12 }))).toMatchObject({ status: "free_now", free_now_gb: 14 });
    expect(waits.isWaiting("s1")).toBe(false);
    waits.set(wait("s1", 20, 0));
    expect(answer(await memoryWaitTool(deps, caller, { free_gb: 0 }))).toMatchObject({ status: "cancelled" });
    expect(answer(await memoryWaitTool(deps, caller, { free_gb: 0 }))).toMatchObject({ status: "not_waiting" });
  });

  it("refuses odd input without recording anything", async () => {
    const { waits, deps } = setup(1 * GB);
    for (const args of [{}, { free_gb: "12" }, { free_gb: 0.5 }, { free_gb: 12, hours: MAX_MEMORY_WAIT_HOURS + 1 }, { free_gb: 12, hours: 0 }, { free_gb: 12, note: 3 }]) {
      const r = await memoryWaitTool(deps, caller, args as Record<string, unknown>) as { isError?: boolean };
      expect(r.isError).toBe(true);
    }
    expect(waits.list()).toEqual([]);
  });
});

describe("heavy-command gate refusal", () => {
  it("points the chat at memory_wait instead of a loop", () => {
    const v = decideHeavyGate({ command: "bun test", freeMB: 8 * GB, blockGB: 10, running: [], leased: false, waitedMs: 0 });
    expect(v.action).toBe("deny");
    if (v.action === "deny") {
      expect(v.reason).toContain("Call memory_wait");
      expect(v.reason).toContain("end your turn");
    }
  });
});
