import { describe, expect, test } from "bun:test";
import { checkRetentionLimits, retentionUsage, type RetentionRules } from "@/lib/storage-settings-view";

const CARDS: RetentionRules = { minDays: 3, minSizeMb: 1024, sizeOptional: false };
const BASELINES: RetentionRules = { minDays: 7, minSizeMb: 256, sizeOptional: true };

describe("card files and file-review copies limits form", () => {
  test("whole numbers at or over the floors are sent as numbers", () => {
    expect(checkRetentionLimits("30", "5120", CARDS)).toEqual({ ok: true, value: { retention_days: 30, max_size_mb: 5120 } });
    expect(checkRetentionLimits(" 3 ", "1024", CARDS)).toEqual({ ok: true, value: { retention_days: 3, max_size_mb: 1024 } });
  });

  test("days under the floor, or not a whole number, are refused with the floor named", () => {
    for (const bad of ["2", "0", "", "1.5", "1e3", "abc", "-4"]) {
      const check = checkRetentionLimits(bad, "5120", CARDS);
      expect(check.ok).toBe(false);
      if (!check.ok) expect(check.error).toContain("at least 3 days");
    }
  });

  test("a size under the floor is refused, and an empty one only where the limit is optional", () => {
    const small = checkRetentionLimits("30", "1023", CARDS);
    expect(small.ok).toBe(false);
    if (!small.ok) expect(small.error).toBe("Max size must be a whole number of at least 1024 MB.");
    expect(checkRetentionLimits("30", "", CARDS).ok).toBe(false);

    expect(checkRetentionLimits("30", "", BASELINES)).toEqual({ ok: true, value: { retention_days: 30, max_size_mb: null } });
    expect(checkRetentionLimits("30", "  ", BASELINES)).toEqual({ ok: true, value: { retention_days: 30, max_size_mb: null } });
    const under = checkRetentionLimits("30", "255", BASELINES);
    expect(under.ok).toBe(false);
    if (!under.ok) expect(under.error).toBe("Max size must be a whole number of at least 256 MB, or empty for no limit.");
  });

  test("the baselines' day floor is a week", () => {
    expect(checkRetentionLimits("6", "", BASELINES).ok).toBe(false);
    expect(checkRetentionLimits("7", "", BASELINES).ok).toBe(true);
  });
});

describe("retention usage line", () => {
  test("against a size limit it is a share of it, and over when past it", () => {
    const mb = 1024 * 1024;
    expect(retentionUsage(512 * mb, 1024)).toEqual({ label: "512 MB of 1.0 GB", fraction: 0.5, over: false });
    expect(retentionUsage(2048 * mb, 1024)).toMatchObject({ fraction: 1, over: true });
  });

  test("with no size limit it is only the size, and there is no bar", () => {
    expect(retentionUsage(3 * 1024 * 1024 * 1024, null)).toEqual({ label: "3.0 GB · no size limit", fraction: null, over: false });
  });
});
