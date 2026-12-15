/**
 * Settings → AI Provider's "Heavy jobs at once" (ppm/157): shows the limit in force (3 when unset), saves
 * `heavy_jobs_max` on blur, brings a typed number into 1..8, and a cleared field is left unsaved.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { MemoryGuardSettingsFields } = await import("../../src/web/components/settings/memory-guard-settings");
const { memoryGuardSettings, DEFAULT_HEAVY_JOBS_MAX, MAX_HEAVY_JOBS_MAX } = await import("../../src/shared/memory-guard");

afterAll(uninstallDom);

describe("memoryGuardSettings heavy jobs limit", () => {
  it("defaults to 3, keeps 1..8 whole numbers, and refuses the rest", () => {
    expect(DEFAULT_HEAVY_JOBS_MAX).toBe(3);
    expect(memoryGuardSettings({}).heavyJobsMax).toBe(3);
    expect(memoryGuardSettings({ heavy_jobs_max: 1 }).heavyJobsMax).toBe(1);
    expect(memoryGuardSettings({ heavy_jobs_max: 8 }).heavyJobsMax).toBe(8);
    for (const bad of [0, 9, 2.5, -1, Number.NaN]) {
      expect(memoryGuardSettings({ heavy_jobs_max: bad }).heavyJobsMax).toBe(3);
    }
    expect(MAX_HEAVY_JOBS_MAX).toBe(8);
  });
});

describe("MemoryGuardSettingsFields heavy jobs field", () => {
  async function render(settings: Record<string, number>) {
    const saved: Record<string, number>[] = [];
    const view = await mount(
      <MemoryGuardSettingsFields
        settings={settings}
        revision={0}
        labelSize="text-xs"
        fieldGap="space-y-1"
        onSave={(patch) => saved.push(patch as Record<string, number>)}
      />,
    );
    const input = view.container.querySelector("#ai-heavy-jobs-max") as HTMLInputElement;
    const blurWith = async (value: string) => {
      await act(async () => {
        input.value = value;
        input.dispatchEvent(new window.FocusEvent("focusout", { bubbles: true }) as unknown as Event);
      });
    };
    return { view, input, saved, blurWith };
  }

  it("shows the limit in force and saves a change as heavy_jobs_max", async () => {
    const { view, input, saved, blurWith } = await render({});
    try {
      expect(input).not.toBeNull();
      expect(input.value).toBe("3");
      expect(input.min).toBe("1");
      expect(view.container.textContent).toContain("Heavy jobs at once (1 = one at a time)");
      await blurWith("5");
      expect(saved).toEqual([{ heavy_jobs_max: 5 }]);
      await blurWith("1");
      expect(saved.at(-1)).toEqual({ heavy_jobs_max: 1 });
    } finally {
      await view.unmount();
    }
  });

  it("brings a typed number into 1..8 (0 is not a value) and leaves a cleared field unsaved", async () => {
    const { view, input, saved, blurWith } = await render({ heavy_jobs_max: 4 });
    try {
      expect(input.value).toBe("4");
      await blurWith("0");
      expect(saved).toEqual([{ heavy_jobs_max: 1 }]);
      expect(input.value).toBe("1");
      await blurWith("50");
      expect(saved.at(-1)).toEqual({ heavy_jobs_max: 8 });
      await blurWith("");
      expect(saved.length).toBe(2);
      expect(input.value).toBe("4"); // the saved value in the props, which this harness does not update
    } finally {
      await view.unmount();
    }
  });
});
