/**
 * The viewer's quality table (`src/shared/remote-desktop-quality.ts` and
 * `remote-desktop-custom-quality.ts`) against the console host's own: `protocol/quality.json`
 * and the bitrates computed from it (`vectors/quality-targets.json`). A tier, a percentage or a
 * frame rate chosen in the viewer must mean the same bitrate to the service.
 */
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { DEFAULT_PRESET_ID, QUALITY_PRESETS, QUALITY_PRESET_ORDER } from "../../../../src/shared/remote-desktop-quality";
import {
  CUSTOM_FPS_DEFAULT, CUSTOM_FPS_MAX, CUSTOM_FPS_MIN, CUSTOM_QUALITY_DEFAULT_PERCENT, CUSTOM_QUALITY_MAX_MORE_PERCENT,
  CUSTOM_QUALITY_MAX_PERCENT, CUSTOM_QUALITY_MIN_PERCENT, baseBitrateKbps, clampCustomFps, clampCustomQualityPercent,
  customBitrateKbps, customQualityRatio, ratioBitrateKbps,
} from "../../../../src/shared/remote-desktop-custom-quality";

const PROTOCOL = join(import.meta.dir, "../../../../native/ppm-console-host/protocol");
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const quality: any = JSON.parse(readFileSync(join(PROTOCOL, "quality.json"), "utf-8"));
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const targets: any = JSON.parse(readFileSync(join(PROTOCOL, "vectors/quality-targets.json"), "utf-8"));

describe("quality definitions match the console host's", () => {
  test("tiers: names, labels, ratios, order and default", () => {
    expect([...QUALITY_PRESET_ORDER]).toEqual(quality.tierOrder);
    expect(DEFAULT_PRESET_ID).toBe(quality.defaultTier);
    for (const id of QUALITY_PRESET_ORDER) {
      expect({ label: QUALITY_PRESETS[id].label, ratio: QUALITY_PRESETS[id].ratio }).toEqual(quality.tiers[id]);
    }
  });

  test("custom limits", () => {
    const c = quality.custom;
    expect([CUSTOM_QUALITY_MIN_PERCENT, CUSTOM_QUALITY_DEFAULT_PERCENT, CUSTOM_QUALITY_MAX_PERCENT, CUSTOM_QUALITY_MAX_MORE_PERCENT])
      .toEqual([c.minPercent, c.defaultPercent, c.maxPercent, c.maxMorePercent]);
    expect([CUSTOM_FPS_MIN, CUSTOM_FPS_DEFAULT, CUSTOM_FPS_MAX]).toEqual([c.minFps, c.defaultFps, c.maxFps]);
    expect(customQualityRatio(0)).toBe(c.ratioMin);
    expect(customQualityRatio(1e9)).toBe(c.ratioMax);
  });
});

describe("quality-targets.json", () => {
  for (const b of targets.base) {
    test(`base bitrate ${b.width}x${b.height}`, () => {
      expect(baseBitrateKbps(b.width, b.height)).toBe(b.baseKbps);
    });
  }
  for (const t of targets.tiers) {
    test(`${t.tier} at ${t.width}x${t.height}`, () => {
      expect(ratioBitrateKbps(QUALITY_PRESETS[t.tier as keyof typeof QUALITY_PRESETS].ratio, t.width, t.height)).toBe(t.kbps);
      expect(t.fps).toBe(quality.defaultFps);
    });
  }
  for (const c of targets.custom) {
    test(`custom ${c.percent}% at ${c.fps} fps`, () => {
      const percent = clampCustomQualityPercent(c.percent, true);
      expect(customQualityRatio(percent)).toBeCloseTo(c.ratio, 10);
      expect(customBitrateKbps(percent, c.width, c.height)).toBe(c.kbps);
      expect(clampCustomFps(c.fps)).toBe(c.fpsUsed);
    });
  }
});
