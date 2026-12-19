import { describe, expect, test } from "bun:test";
import { parseWatchedMachines, watchedMachinesText } from "@/lib/assistant-watched-machines";

describe("watched machines field", () => {
  test("names are trimmed, split on commas or lines, and repeats dropped ignoring case", () => {
    expect(parseWatchedMachines(" hierens-macbook-pro , contabo\nHIERENS-MACBOOK-PRO,, ")).toEqual({ ok: true, names: ["hierens-macbook-pro", "contabo"] });
    expect(parseWatchedMachines("")).toEqual({ ok: true, names: [] });
  });

  test("the server's limits: at most 8 names of at most 64 characters, no control characters", () => {
    const nine = Array.from({ length: 9 }, (_, i) => `m${i}`).join(",");
    expect(parseWatchedMachines(nine)).toEqual({ ok: false, error: "At most 8 machines." });
    expect(parseWatchedMachines("x".repeat(65)).ok).toBe(false);
    expect(parseWatchedMachines("bad\u0007name").ok).toBe(false);
    expect(parseWatchedMachines(Array.from({ length: 8 }, (_, i) => `m${i}`).join(",")).ok).toBe(true);
  });

  test("the saved list reads back as the field shows it", () => {
    expect(watchedMachinesText(["hierens-macbook-pro", "contabo"])).toBe("hierens-macbook-pro, contabo");
    expect(watchedMachinesText(undefined)).toBe("");
  });
});
