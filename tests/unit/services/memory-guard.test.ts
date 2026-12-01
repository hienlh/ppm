import { describe, expect, it } from "bun:test";
import {
  selectIdleReleases, MAX_MEMORY_RELEASES_PER_TICK, MIN_QUIET_UNDER_BLOCK_MS, MIN_QUIET_UNDER_WARN_MS,
} from "../../../src/services/memory-guard/idle-subprocess-release.ts";
import { lowMemoryMessage, nextAlertLevel, RECOVER_MARGIN_GB } from "../../../src/services/memory-guard/low-memory-alert.ts";
import { MemoryGuard, pressureOf } from "../../../src/services/memory-guard/memory-guard.service.ts";
import { MemoryWaits } from "../../../src/services/memory-guard/memory-waits.ts";
import { cliDescendants, stillRunning } from "../../../src/services/cli-leftover-reaper.ts";
import type { PulseSample } from "../../../src/services/memory-pulse.ts";

const MIN = 60_000;
const GB = 1024;

describe("selectIdleReleases", () => {
  const now = 1_000 * MIN;
  it("releases chats quiet longer than the setting, tab open or not", () => {
    const picks = selectIdleReleases(
      [{ sessionId: "old", quietSince: now - 61 * MIN }, { sessionId: "recent", quietSince: now - 5 * MIN }],
      now, { idleMinutes: 60, pressure: "none" },
    );
    expect(picks).toEqual([{ sessionId: "old", why: "idle" }]);
    expect(selectIdleReleases([{ sessionId: "old", quietSince: 0 }], now, { idleMinutes: 0, pressure: "none" })).toEqual([]);
  });

  it("under the block threshold also releases the longest-quiet few, never one that just finished", () => {
    const quiet = [
      { sessionId: "a", quietSince: now - 10 * MIN },
      { sessionId: "b", quietSince: now - 30 * MIN },
      { sessionId: "c", quietSince: now - 20 * MIN },
      { sessionId: "d", quietSince: now - 25 * MIN },
      { sessionId: "fresh", quietSince: now - MIN_QUIET_UNDER_BLOCK_MS + 1 },
    ];
    const picks = selectIdleReleases(quiet, now, { idleMinutes: 60, pressure: "block" });
    expect(picks).toEqual([
      { sessionId: "b", why: "memory" }, { sessionId: "d", why: "memory" }, { sessionId: "c", why: "memory" },
    ]);
    expect(picks.length).toBe(MAX_MEMORY_RELEASES_PER_TICK);
  });

  it("under the warn threshold releases up to three chats quiet for five minutes or more", () => {
    const quiet = [
      { sessionId: "q4", quietSince: now - 4 * MIN },
      { sessionId: "q6", quietSince: now - 6 * MIN },
      { sessionId: "q20", quietSince: now - 20 * MIN },
      { sessionId: "q9", quietSince: now - 9 * MIN },
      { sessionId: "q7", quietSince: now - 7 * MIN },
      { sessionId: "edge", quietSince: now - MIN_QUIET_UNDER_WARN_MS },
    ];
    expect(selectIdleReleases(quiet, now, { idleMinutes: 60, pressure: "warn" })).toEqual([
      { sessionId: "q20", why: "memory" }, { sessionId: "q9", why: "memory" }, { sessionId: "q7", why: "memory" },
    ]);
    // Without pressure, only the idle setting applies.
    expect(selectIdleReleases(quiet, now, { idleMinutes: 60, pressure: "none" })).toEqual([]);
    // Under the block threshold the bar drops to two minutes: the four-minute chat qualifies.
    expect(selectIdleReleases([{ sessionId: "q4", quietSince: now - 4 * MIN }], now, { idleMinutes: 60, pressure: "block" }))
      .toEqual([{ sessionId: "q4", why: "memory" }]);
  });

  it("releases a chat waiting for memory at once, whatever the pressure, outside the per-reading cap", () => {
    const quiet = [
      { sessionId: "waiter", quietSince: now - 1_000, waitingForMemory: true },
      { sessionId: "a", quietSince: now - 30 * MIN },
      { sessionId: "b", quietSince: now - 29 * MIN },
      { sessionId: "c", quietSince: now - 28 * MIN },
    ];
    expect(selectIdleReleases(quiet, now, { idleMinutes: 0, pressure: "none" })).toEqual([{ sessionId: "waiter", why: "memory_wait" }]);
    const warn = selectIdleReleases(quiet, now, { idleMinutes: 0, pressure: "warn" });
    expect(warn[0]).toEqual({ sessionId: "waiter", why: "memory_wait" });
    expect(warn.filter((p) => p.why === "memory").length).toBe(MAX_MEMORY_RELEASES_PER_TICK);
  });
});

describe("pressureOf", () => {
  it("is block under the block threshold, warn under the warn one, none above or unread", () => {
    const s = { warnFreeGB: 15, blockFreeGB: 10 };
    expect(pressureOf(9 * GB, s)).toBe("block");
    expect(pressureOf(11 * GB, s)).toBe("warn");
    expect(pressureOf(15 * GB, s)).toBe("none");
    expect(pressureOf(null, s)).toBe("none");
    expect(pressureOf(11 * GB, { warnFreeGB: 0, blockFreeGB: 10 })).toBe("none");
  });
});

describe("nextAlertLevel", () => {
  it("notifies once per level reached, and resets only well above the warn line", () => {
    let r = nextAlertLevel(0, 14 * GB, 15, 10);
    expect(r).toEqual({ level: 1, notify: true });
    r = nextAlertLevel(r.level, 13 * GB, 15, 10);
    expect(r).toEqual({ level: 1, notify: false });
    r = nextAlertLevel(r.level, 9 * GB, 15, 10);
    expect(r).toEqual({ level: 2, notify: true });
    r = nextAlertLevel(r.level, 16 * GB, 15, 10);
    expect(r).toEqual({ level: 2, notify: false });
    r = nextAlertLevel(r.level, (15 + RECOVER_MARGIN_GB) * GB, 15, 10);
    expect(r).toEqual({ level: 0, notify: false });
    expect(nextAlertLevel(0, 1, 0, 0)).toEqual({ level: 0, notify: false });
  });
});

describe("lowMemoryMessage", () => {
  it("names what grew fastest, the MCP count and what was released, as measurements", () => {
    const m = lowMemoryMessage({
      freeMB: 4505, limitMB: 53146, level: 2, blockGB: 10,
      growth: { pid: 1, name: "claude", session: "20decca7-91e5", fromMB: 1256, toMB: 3714, seconds: 30 },
      growthChat: { title: "NX-6294", project: "Nxsys" },
      mcpServers: 18, released: 2,
    });
    expect(m.title).toBe("Low memory: 4.4 of 51.9 GB free");
    expect(m.body).toBe(
      'Growing fastest: chat "NX-6294" (Nxsys), +2458 MB in 30 s (now 3714 MB). 18 MCP server processes are running under the chats. '
      + "PPM released 2 quiet chat subprocesses. Under 10 GB: new test runs, type checks and builds from chats are held until memory comes back.",
    );
  });
});

describe("MemoryGuard", () => {
  const sample = (t: number, freeMB: number, treeMB: number): PulseSample => ({
    t, commit: { freeMB, limitMB: 60 * GB }, mcpServers: 4,
    branches: [{ pid: 9, name: "claude", session: "s1", treeMB }],
  });

  it("releases on every reading and notifies when the level rises", () => {
    const releases: Array<{ idleMinutes: number; pressure: string }> = [];
    const notes: Array<{ title: string; body: string; sessionId: string; project: string }> = [];
    const guard = new MemoryGuard({
      settings: () => ({ warnFreeGB: 15, blockFreeGB: 10, idleCliReleaseMinutes: 60 }),
      release: (o) => { releases.push(o); return []; },
      chatInfo: () => ({ title: "T", project: "P" }),
      notify: (n) => notes.push(n),
    });
    guard.onPulse(sample(0, 30 * GB, 1000));
    guard.onPulse(sample(15_000, 12 * GB, 2000));
    guard.onPulse(sample(30_000, 12 * GB, 2500));
    guard.onPulse(sample(45_000, 8 * GB, 4000));
    expect(releases.map((r) => r.pressure)).toEqual(["none", "warn", "warn", "block"]);
    expect(notes.length).toBe(2);
    expect(notes[0]).toMatchObject({ sessionId: "s1", project: "P", title: "Low memory: 12.0 of 60.0 GB free" });
    expect(notes[1]!.body).toContain('+3000 MB in 45 s');
  });

  it("wakes a chat whose memory is back before the release pass, which then leaves it alone", () => {
    let t = 10 * MIN;
    const waits = new MemoryWaits({ file: () => null, now: () => t });
    waits.set({ sessionId: "w", projectName: "p", providerId: "claude", freeGB: 12, since: 0, expiresAt: t + 60 * MIN });
    const order: string[] = [];
    const guard = new MemoryGuard({
      settings: () => ({ warnFreeGB: 15, blockFreeGB: 10, idleCliReleaseMinutes: 60 }),
      release: () => { order.push(`release:${waits.isWaiting("w")}:${waits.recentlyWoken("w")}`); return []; },
      waits,
      wake: (d, message) => order.push(`wake:${d.wait.sessionId}:${d.why}:${message.startsWith("[PPM] Memory is back")}`),
      chatInfo: () => null,
      notify: () => {},
    });
    guard.onPulse(sample(t, 11 * GB, 1000));
    expect(order).toEqual(["release:true:false"]);
    t += 15_000;
    guard.onPulse(sample(t, 13 * GB, 1000));
    expect(order.slice(1)).toEqual(["wake:w:free:true", "release:false:true"]);
  });
});

describe("CLI leftovers", () => {
  const list = [
    { pid: 1, ppid: 0, name: "bun", privateMB: 0, startedAt: 1 },
    { pid: 10, ppid: 1, name: "claude", privateMB: 0, startedAt: 2 },
    { pid: 11, ppid: 10, name: "cmd", privateMB: 0, startedAt: 3 },
    { pid: 12, ppid: 11, name: "node", privateMB: 0, startedAt: 4 },
    { pid: 20, ppid: 1, name: "claude", privateMB: 0, startedAt: 5 },
  ];

  it("takes the MCP servers below the released CLI, and only those", () => {
    expect(cliDescendants(list, [10])).toEqual([{ pid: 11, startedAt: 3 }, { pid: 12, startedAt: 4 }]);
    // What a shell command started (a dev server left running) is left alone, as on Linux.
    const withShell = [...list, { pid: 13, ppid: 10, name: "bash", privateMB: 0, startedAt: 6 }, { pid: 14, ppid: 13, name: "node", privateMB: 0, startedAt: 7 }];
    expect(cliDescendants(withShell, [10])).toEqual([{ pid: 11, startedAt: 3 }, { pid: 12, startedAt: 4 }]);
    // The CLI already gone: its children are still found by the parent pid they keep.
    expect(cliDescendants(list.filter((p) => p.pid !== 10), [10])).toEqual([{ pid: 11, startedAt: 3 }, { pid: 12, startedAt: 4 }]);
  });

  it("ends only processes that are still the same ones (a reused pid has another start time)", () => {
    const later = [{ pid: 11, ppid: 0, name: "cmd", privateMB: 0, startedAt: 3 }, { pid: 12, ppid: 0, name: "x", privateMB: 0, startedAt: 99 }];
    expect(stillRunning([{ pid: 11, startedAt: 3 }, { pid: 12, startedAt: 4 }, { pid: 13, startedAt: 5 }], later)).toEqual([11]);
  });
});
