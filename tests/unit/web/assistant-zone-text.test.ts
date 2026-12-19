import { describe, expect, test } from "bun:test";
import { zoneForTimeSave, zoneLine } from "@/lib/assistant-zone-text";

describe("the Assistant's zone in the digest and quiet hours pane", () => {
  test("saving a time never replaces a zone already chosen, from a device in another zone", () => {
    expect(zoneForTimeSave("Europe/London", "Asia/Saigon")).toBeUndefined();
    expect(zoneForTimeSave("Europe/London", "Europe/London")).toBeUndefined();
  });

  test("the first time saved with no zone chosen takes this device's", () => {
    expect(zoneForTimeSave(undefined, "Asia/Saigon")).toBe("Asia/Saigon");
    expect(zoneForTimeSave("", "Asia/Saigon")).toBe("Asia/Saigon");
    expect(zoneForTimeSave(undefined, undefined)).toBeUndefined();
  });

  test("the line names the zone in use and this device's when it differs", () => {
    expect(zoneLine("Europe/London", "Asia/Saigon")).toBe("Times are in Europe/London. This device is on Asia/Saigon.");
    expect(zoneLine("Europe/London", "Europe/London")).toBe("Times are in Europe/London.");
    expect(zoneLine(undefined, "Asia/Saigon")).toBe("No zone chosen yet: times are in the server's zone. Saving a time here sets this device's zone (Asia/Saigon).");
    expect(zoneLine(undefined, undefined)).toBe("No zone chosen yet: times are in the server's zone. Saving a time here sets this device's zone.");
  });
});
