/**
 * The web reads `/api/schedules` when the server says the schedules changed, not on a timer. The list is about 300 KB
 * and the old timers (10 s in Settings, 30 s in the shared store) made 300–690 reads every 30 minutes on a machine
 * with nothing happening. Each test counts reads over a stretch of simulated time with no event, then with events.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);

const { api } = await import("../../src/web/lib/api-client");
const hooks = await import("../../src/web/hooks/use-schedules");
const { useSchedulesFeed, useSchedulesOverviewStore } = await import("../../src/web/stores/schedules-overview-store");
const { useSessionSchedules } = await import("../../src/web/hooks/use-session-schedules");
const { watchSchedules, COALESCE_MS, SCHEDULES_CHANGED_EVENT, SCHEDULES_RESYNC_EVENT } = hooks;

let reads: string[] = [];
let intervals: Array<() => void> = [];
const spies: Array<{ mockRestore(): void }> = [];
let visibility: "visible" | "hidden" = "visible";

const emit = (type: string) => window.dispatchEvent(new CustomEvent(type));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const setVisibility = (v: "visible" | "hidden") => {
  visibility = v;
  document.dispatchEvent(new Event("visibilitychange"));
};

beforeEach(() => {
  reads = [];
  intervals = [];
  visibility = "visible";
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visibility });
  spies.push(spyOn(api, "get").mockImplementation((async (url: string) => { reads.push(url); return []; }) as never));
  // Every interval a view starts is captured instead of run, so a test can "let a day pass" by calling them all.
  // A 30 s clock for "in 8h 10m" is fine; it must not read.
  spies.push(spyOn(globalThis, "setInterval").mockImplementation(((fn: () => void) => {
    intervals.push(fn);
    return 0;
  }) as never));
});
afterEach(() => {
  for (const s of spies.splice(0)) s.mockRestore();
  useSchedulesOverviewStore.setState({ list: [], loaded: false, error: null });
});

describe("watching the schedules", () => {
  it("reads once, and not again however long nothing happens", async () => {
    const stop = watchSchedules(() => api.get("/api/schedules"));
    expect(reads).toEqual(["/api/schedules"]);
    expect(intervals).toHaveLength(0);
    await sleep(COALESCE_MS + 300);
    expect(reads).toHaveLength(1);
    stop();
  });

  it("folds a burst of events into one read after the first", async () => {
    const stop = watchSchedules(() => api.get("/api/schedules"));
    for (let i = 0; i < 6; i++) emit(SCHEDULES_CHANGED_EVENT);
    expect(reads).toHaveLength(1);
    await sleep(COALESCE_MS + 300);
    expect(reads).toHaveLength(2);
    stop();
  });

  it("reads nothing while the page is hidden, then once when it is shown", async () => {
    const stop = watchSchedules(() => api.get("/api/schedules"));
    setVisibility("hidden");
    for (let i = 0; i < 5; i++) emit(SCHEDULES_CHANGED_EVENT);
    await sleep(COALESCE_MS + 300);
    expect(reads).toHaveLength(1);
    setVisibility("visible");
    expect(reads).toHaveLength(2);
    setVisibility("hidden");
    setVisibility("visible");
    expect(reads).toHaveLength(2);
    stop();
  });

  it("reads again after a reconnect, unless it just read", async () => {
    const stop = watchSchedules(() => api.get("/api/schedules"));
    emit(SCHEDULES_RESYNC_EVENT);
    await sleep(COALESCE_MS + 300);
    expect(reads).toHaveLength(1);
    const realNow = Date.now;
    const later = spyOn(Date, "now").mockImplementation(() => realNow() + 60_000);
    emit(SCHEDULES_RESYNC_EVENT);
    await sleep(COALESCE_MS + 300);
    later.mockRestore();
    expect(reads).toHaveLength(2);
    stop();
  });

  it("stops listening when the view goes", async () => {
    const stop = watchSchedules(() => api.get("/api/schedules"));
    emit(SCHEDULES_CHANGED_EVENT);
    stop();
    await sleep(COALESCE_MS + 300);
    emit(SCHEDULES_CHANGED_EVENT);
    await sleep(COALESCE_MS + 300);
    expect(reads).toHaveLength(1);
  });
});

describe("the views that show schedules", () => {
  let view: Mounted | null = null;
  afterEach(async () => {
    await view?.unmount();
    view = null;
  });

  it("the shared list reads once on mount and never on its clock", async () => {
    const Feed = () => { useSchedulesFeed(); return null; };
    view = await mount(<Feed />);
    expect(reads).toEqual(["/api/schedules"]);
    expect(intervals.length).toBeGreaterThan(0);
    // A day of clock ticks.
    for (let tick = 0; tick < 2880; tick++) for (const fn of intervals) fn();
    await sleep(50);
    expect(reads).toHaveLength(1);
    emit(SCHEDULES_CHANGED_EVENT);
    await sleep(COALESCE_MS + 300);
    expect(reads).toHaveLength(2);
  });

  it("the Settings list reads once on mount and starts no timer", async () => {
    const Section = () => { hooks.useSchedules(); return null; };
    view = await mount(<Section />);
    expect(reads).toEqual(["/api/schedules"]);
    expect(intervals).toHaveLength(0);
  });

  it("a chat's own list reads its own chat, once, and again on a change", async () => {
    const Chip = () => { useSessionSchedules("11111111-1111-4111-8111-111111111111"); return null; };
    view = await mount(<Chip />);
    expect(reads).toEqual(["/api/schedules?session=11111111-1111-4111-8111-111111111111"]);
    expect(intervals).toHaveLength(0);
    emit(SCHEDULES_CHANGED_EVENT);
    emit(SCHEDULES_CHANGED_EVENT);
    await sleep(COALESCE_MS + 300);
    expect(reads).toHaveLength(2);
  });
});
