import { describe, expect, it } from "bun:test";
import { describeCron } from "../../../src/shared/cron-in-words";

describe("describeCron, 5 fields", () => {
  it.each([
    ["* * * * *", "Every minute"],
    ["*/1 * * * *", "Every minute"],
    ["*/15 * * * *", "Every 15 minutes"],
    ["5 * * * *", "Hourly at :05"],
    ["0 */2 * * *", "Every 2 hours at :00"],
    ["0 8 * * *", "Daily at 08:00"],
    ["30 9 * * 1-5", "Weekdays at 09:30"],
    ["0 10 * * 0,6", "Weekends at 10:00"],
    ["0 9 * * 1,3", "Mon, Wed at 09:00"],
    ["0 7 1 * *", "Monthly on day 1 at 07:00"],
    ["0 8 15 11 *", "Nov 15 at 08:00"],
  ])("%s reads as %s", (expr, words) => {
    expect(describeCron(expr)).toBe(words);
  });

  it("leaves shapes it has no words for as written", () => {
    for (const expr of ["0 8-17/2 * * *", "0,30 * * * *", "*/0 * * * *", "0 8 * * 1-9"]) expect(describeCron(expr)).toBe(expr);
  });

  it("gives no words to a step that does not divide its range, since it does not fire evenly", () => {
    // */45 fires at :00 and :45, then :00 again 15 minutes later; */5 hours leaves 4 hours at midnight.
    for (const expr of ["*/45 * * * *", "*/7 * * * *", "0 */5 * * *", "*/60 * * * *"]) expect(describeCron(expr)).toBe(expr);
  });
});

describe("describeCron, 6 fields (seconds first)", () => {
  it.each([
    ["0 */3 * * * *", "Every 3 minutes"],
    ["0 * * * * *", "Every minute"],
    ["* * * * * *", "Every second"],
    ["*/10 * * * * *", "Every 10 seconds"],
    ["*/1 * * * * *", "Every second"],
    ["30 * * * * *", "Every minute, at second 30"],
    ["15 */5 * * * *", "Every 5 minutes, at second 15"],
    ["0 5 * * * *", "Hourly at :05"],
    ["30 5 * * * *", "Hourly at :05:30"],
    ["0 0 */6 * * *", "Every 6 hours at :00"],
    ["0 0 8 * * *", "Daily at 08:00"],
    ["30 0 8 * * *", "Daily at 08:00:30"],
    ["0 30 9 * * 1-5", "Weekdays at 09:30"],
    ["0 0 7 1 * *", "Monthly on day 1 at 07:00"],
  ])("%s reads as %s", (expr, words) => {
    expect(describeCron(expr)).toBe(words);
  });

  it("leaves shapes it has no words for as written", () => {
    for (const expr of ["*/5 0 * * * *", "0,30 * * * * *", "60 * * * * *", "0 0 8-17/2 * * *", "*/7 * * * * *", "0 */45 * * * *"]) expect(describeCron(expr)).toBe(expr);
  });

  it("is not fooled by surrounding space, and leaves other field counts alone", () => {
    expect(describeCron("  0 */3 * * * *  ")).toBe("Every 3 minutes");
    expect(describeCron("0 0 8 * * * 2027")).toBe("0 0 8 * * * 2027");
    expect(describeCron("@daily")).toBe("@daily");
  });
});
