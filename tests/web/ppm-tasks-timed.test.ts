/**
 * A task's due time and milestones: how a time reads on the task page (its own zone, and the
 * viewer's clock when that differs), what a milestone row says about waking a chat, and the whole
 * list a write sends when one is added or removed.
 */
import { describe, expect, it } from "bun:test";
import {
  MILESTONE_LIMITS, milestoneInputError, milestoneInputs, milestoneWakeText, taskTimeLabel, wallClockLabel,
  withMilestoneAdded, withMilestoneRemoved, zoneCity, type TaskMilestone,
  milestoneScheduleIds,
} from "../../src/shared/ppm-tasks-timed";
import { localMomentToEpoch, parseLocalMoment } from "../../src/shared/task-reminder";

const atMs = (at: string, zone: string) => localMomentToEpoch(parseLocalMoment(at)!, zone);

const milestone = (id: string, label: string, at: string, timezone: string, scheduleId: number | null): TaskMilestone =>
  ({ id, label, at, timezone, atMs: atMs(at, timezone), scheduleId });

describe("taskTimeLabel", () => {
  it("reads the wall clock of the time's own zone, with the zone's city", () => {
    expect(wallClockLabel("2026-12-12T19:00")).toBe("Sat 12 Dec 19:00");
    expect(zoneCity("America/Argentina/Buenos_Aires")).toBe("Buenos Aires");
    const t = { at: "2026-12-12T19:00", timezone: "Europe/London", atMs: atMs("2026-12-12T19:00", "Europe/London") };
    expect(taskTimeLabel(t, "Europe/London")).toBe("Sat 12 Dec 19:00 London");
  });

  it("adds the viewer's clock when it reads another time", () => {
    const t = { at: "2026-12-12T19:00", timezone: "Europe/London", atMs: atMs("2026-12-12T19:00", "Europe/London") };
    // Saigon is UTC+7 and London UTC+0 in December: 19:00 there is 02:00 the next day here.
    expect(taskTimeLabel(t, "Asia/Saigon")).toBe("Sat 12 Dec 19:00 London · Sun 13 Dec 02:00 your time");
  });

  it("leaves the viewer's clock out when it reads the same, or when the instant is unknown", () => {
    const t = { at: "2026-12-12T19:00", timezone: "Europe/Lisbon", atMs: atMs("2026-12-12T19:00", "Europe/Lisbon") };
    expect(taskTimeLabel(t, "Europe/London")).toBe("Sat 12 Dec 19:00 Lisbon");
    expect(taskTimeLabel({ at: "2026-12-12T19:00", timezone: "Europe/London" }, "Asia/Saigon")).toBe("Sat 12 Dec 19:00 London");
  });

  it("shows text that is not a local moment as it is", () => {
    expect(wallClockLabel("tomorrow")).toBe("tomorrow");
  });
});

describe("milestoneWakeText", () => {
  const now = atMs("2026-12-12T12:00", "UTC");
  it("says a future milestone with a schedule wakes the chat", () => {
    expect(milestoneWakeText({ atMs: now + 60_000, scheduleId: 7 }, now)).toBe("wakes the chat at that time");
  });
  it("says a future milestone with no schedule wakes nothing", () => {
    expect(milestoneWakeText({ atMs: now + 60_000, scheduleId: null }, now)).toBe("no wake-up");
  });
  it("says a past milestone has passed, schedule or not", () => {
    expect(milestoneWakeText({ atMs: now - 60_000, scheduleId: 7 }, now)).toBe("passed");
  });
});

describe("the milestone list a write sends", () => {
  const list = [
    milestone("m1", "Draft to Jim", "2026-12-12T19:00", "Europe/London", 11),
    milestone("m2", "Review", "2026-12-13T09:00", "Asia/Saigon", null),
  ];

  it("sends every milestone as label, time and zone only", () => {
    expect(milestoneInputs(list)).toEqual([
      { label: "Draft to Jim", at: "2026-12-12T19:00", timezone: "Europe/London" },
      { label: "Review", at: "2026-12-13T09:00", timezone: "Asia/Saigon" },
    ]);
    expect(milestoneInputs(undefined)).toEqual([]);
  });

  it("adds one at the end with its name trimmed, keeping the others unchanged", () => {
    expect(withMilestoneAdded(list, { label: "  Ship  ", at: "2026-12-14T10:00", timezone: "UTC" })).toEqual([
      ...milestoneInputs(list),
      { label: "Ship", at: "2026-12-14T10:00", timezone: "UTC" },
    ]);
  });

  it("removes one by id", () => {
    expect(withMilestoneRemoved(list, "m1")).toEqual([{ label: "Review", at: "2026-12-13T09:00", timezone: "Asia/Saigon" }]);
    expect(withMilestoneRemoved(list, "nope")).toEqual(milestoneInputs(list));
  });
});

describe("milestoneInputError", () => {
  const ok = { label: "Draft", at: "2026-12-12T19:00", timezone: "Europe/London" };
  it("accepts a named milestone with a real time and zone", () => {
    expect(milestoneInputError(ok, 0)).toBeNull();
  });
  it("refuses an empty or too long name", () => {
    expect(milestoneInputError({ ...ok, label: "   " }, 0)).toBe("Give the milestone a name");
    expect(milestoneInputError({ ...ok, label: "x".repeat(MILESTONE_LIMITS.label + 1) }, 0)).toContain("at most 80");
  });
  it("refuses a missing or impossible time", () => {
    expect(milestoneInputError({ ...ok, at: "" }, 0)).toBe("Pick a date and time");
    expect(milestoneInputError({ ...ok, at: "2026-02-30T10:00" }, 0)).toBe("Pick a date and time");
  });
  it("refuses an eleventh milestone", () => {
    expect(milestoneInputError(ok, MILESTONE_LIMITS.count)).toContain("at most 10");
  });
});

describe("milestoneScheduleIds", () => {
  it("lists the wake-ups of milestones that have one, so the reminders list leaves them out", () => {
    const m = (id: string, scheduleId: number | null) => ({ id, label: id, at: "2026-12-12T19:00", timezone: "UTC", atMs: 0, scheduleId });
    expect(milestoneScheduleIds([m("a", 3), m("b", null), m("c", 9)])).toEqual([3, 9]);
    expect(milestoneScheduleIds(undefined)).toEqual([]);
  });
});
