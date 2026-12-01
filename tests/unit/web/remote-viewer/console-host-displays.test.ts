import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { nextDisplayId, toViewerDisplays } from "../../../../src/web/remote-viewer/console-host/console-host-displays";

// eslint-disable-next-line @typescript-eslint/no-explicit-any
const v: any = JSON.parse(readFileSync(join(import.meta.dir, "../../../../native/ppm-console-host/protocol/vectors/displays.json"), "utf-8"));

describe("the display list the viewer offers", () => {
  for (const c of v.cases) {
    test(c.name, () => {
      const shown = toViewerDisplays(c.displays);
      // Same order and ids as the service, so a choice made in PPM's viewer means the same screen.
      expect(shown.map((d) => d.id)).toEqual(c.displays.map((d: { id: string }) => d.id));
      expect(shown.map((d) => d.label)).toEqual(c.displays.map((d: { label: string }) => d.label));
      expect(shown[0]?.primary ?? false).toBe(c.displays.length > 0);
    });
  }

  test("the phone's one-button cycle goes through every display and wraps", () => {
    const shown = toViewerDisplays(v.cases[1].displays);
    expect(nextDisplayId(shown, 0)).toBe(shown[1]!.id);
    expect(nextDisplayId(shown, shown.length - 1)).toBe(shown[0]!.id);
    expect(nextDisplayId(shown.slice(0, 1), 0)).toBeNull();
  });
});
