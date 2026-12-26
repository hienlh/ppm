import { describe, expect, test } from "bun:test";
import { byPriority, priorityForMove, priorityRanks } from "../../src/web/lib/accounts-view/account-rank";
import { daysLeft, formatDay, formatResetDateTime, formatResetDayTime, formatTimeLeft, zoneLabel } from "../../src/web/lib/accounts-view/reset-date-time";
import { NOW, ZONE, local } from "./accounts-view-fixtures";

const RANGE = { min: -100, max: 100 };
const acc = (...p: number[]) => p.map((priority, i) => ({ id: String.fromCharCode(97 + i), priority }));

describe("priority rank and moves", () => {
  test("dense ranks over distinct priorities", () => {
    expect([...priorityRanks(acc(0, 5, 0, -2)).values()]).toEqual([2, 1, 2, 3]);
  });

  test("rows order by priority, ties keep server order", () => {
    expect(byPriority([{ id: "a", priority: 0 }, { id: "b", priority: 3 }, { id: "c", priority: 0 }]).map((r) => r.id)).toEqual(["b", "a", "c"]);
  });

  test("sharing a rank, the account steps out ahead of its equals", () => {
    expect(priorityForMove(acc(0, 0, 0), "c", "up", RANGE)).toBe(1);
    expect(priorityForMove(acc(0, 0, 0), "c", "down", RANGE)).toBe(-1);
  });

  test("alone, it jumps past the neighbour group", () => {
    expect(priorityForMove(acc(5, 0), "b", "up", RANGE)).toBe(6);
    expect(priorityForMove(acc(5, 0), "a", "down", RANGE)).toBe(-1);
  });

  test("no whole number left between groups: it joins the neighbour", () => {
    expect(priorityForMove(acc(6, 5, 0), "c", "up", RANGE)).toBe(5);
  });

  test("already first or last, or at the server's edge: refused", () => {
    expect(priorityForMove(acc(5, 0), "a", "up", RANGE)).toBeNull();
    expect(priorityForMove(acc(5, 0), "b", "down", RANGE)).toBeNull();
    expect(priorityForMove(acc(100, 100), "a", "up", RANGE)).toBeNull();
    expect(priorityForMove(acc(0), "zz", "up", RANGE)).toBeNull();
  });
});

describe("reset date-times", () => {
  test("exact local moment, 24-hour", () => {
    expect(formatResetDateTime(local("2026-12-26 00:15"), ZONE)).toBe("Sat 26 Dec 00:15");
    expect(formatResetDateTime(local("2027-01-04 16:05"), ZONE)).toBe("Mon 4 Jan 16:05");
    expect(formatResetDayTime(local("2026-12-26 00:15"), ZONE)).toBe("Sat 00:15");
    expect(formatDay(local("2026-12-31 23:59"), ZONE)).toBe("Thu 31 Dec");
  });

  test("missing or broken times give null, never 'Invalid Date'", () => {
    expect(formatResetDateTime(null, ZONE)).toBeNull();
    expect(formatResetDateTime("", ZONE)).toBeNull();
    expect(formatResetDateTime("nope", ZONE)).toBeNull();
    expect(formatTimeLeft(undefined, NOW)).toBeNull();
  });

  test("time left and days left from the same moment", () => {
    expect(formatTimeLeft(local("2026-12-26 09:00"), NOW)).toBe("in 9h 50m");
    expect(formatTimeLeft(local("2026-12-25 20:00"), NOW)).toBe("now");
    expect(daysLeft(local("2027-01-04 23:59"), NOW)).toBe(10);
  });

  test("zone label", () => {
    expect(zoneLabel(ZONE, NOW)).toBe("GMT+7");
  });
});
