import { describe, expect, test } from "bun:test";
import { readAssistantSettings } from "../../../src/shared/assistant-settings";
import { dismissedInBulk, type AssistantCard } from "../../../src/shared/assistant-cards";
import { dismissCountText } from "../../../src/web/lib/dismiss-old-reports-text";

describe("report expiry setting", () => {
  test("defaults to 3 days, takes 0 (never) and refuses anything else", () => {
    expect(readAssistantSettings({}).value.report_expiry_days).toBe(3);
    expect(readAssistantSettings({ report_expiry_days: 0 }).value.report_expiry_days).toBe(0);
    expect(readAssistantSettings({ report_expiry_days: 30 }).value.report_expiry_days).toBe(30);
    for (const bad of [-1, 1.5, 366, "3"]) {
      const { value, errors } = readAssistantSettings({ report_expiry_days: bad });
      expect(value.report_expiry_days).toBe(3);
      expect(errors.some((e) => e.startsWith("report_expiry_days"))).toBe(true);
    }
  });
});

describe("dismiss old reports", () => {
  test("states the count before anything is dismissed", () => {
    expect(dismissCountText(null, 3, null)).toBe("Counting…");
    expect(dismissCountText(0, 1, "ppm")).toBe("No report older than 1 day in ppm.");
    expect(dismissCountText(117, 3, null)).toBe("117 reports older than 3 days across all projects will be dismissed.");
    expect(dismissCountText(1, 7, "Nxsys")).toBe("1 report older than 7 days in Nxsys will be dismissed.");
  });

  test("a card dismissed in bulk can be restored, one dismissed by hand cannot", () => {
    const base = { id: "x", kind: "done", status: "dismissed", createdAt: 1 } as unknown as AssistantCard;
    const bulk = { ...base, answer: { by: "user", channel: "ppm", at: 2, bulk: { batch: "b", olderThanDays: 3, by: "user" } } } as AssistantCard;
    const byHand = { ...base, answer: { by: "user", channel: "ppm", at: 2 } } as AssistantCard;
    expect(dismissedInBulk(bulk)).toBe(true);
    expect(dismissedInBulk(byHand)).toBe(false);
    expect(dismissedInBulk({ ...bulk, status: "open" } as AssistantCard)).toBe(false);
  });
});
