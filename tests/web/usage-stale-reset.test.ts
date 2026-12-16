import { expect, test } from "bun:test";
import { formatResetTime } from "../../src/web/components/settings/accounts/account-usage-format";
const now = Date.parse("2026-12-16T14:00:00Z");
const bucket = {utilization:1, resetsAt:"2026-12-16T08:00:00Z", resetsInMinutes:null, resetsInHours:0.05, windowHours:168};
test("passed absolute reset does not keep its stored three-minute countdown", () => {
  expect(formatResetTime(bucket,now)).toBe("Reset time passed; waiting to re-read");
});
test("absolute reset counts down instead of using saved relative fields", () => {
  expect(formatResetTime({...bucket,resetsAt:"2026-12-16T14:05:00Z"},now)).toBe("5m");
  expect(formatResetTime({...bucket,resetsAt:"2026-12-16T14:05:00Z"},now+300000)).toBe("Reset time passed; waiting to re-read");
});
test("legacy relative-only reset remains supported", () => {
  expect(formatResetTime({...bucket,resetsAt:""},now)).toBe("3m");
});
