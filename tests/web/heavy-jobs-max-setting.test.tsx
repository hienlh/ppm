/**
 * Settings → AI Provider's heavy-job queue (ppm/157): the "Queue heavy jobs" switch (off when unset) and, with it on,
 * "Heavy jobs at once" (3 when unset, 0 = no limit): saves `heavy_gate_enabled` / `heavy_jobs_max`, brings a typed
 * number into 0..8, and a cleared field is left unsaved.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { MemoryGuardSettingsFields } = await import("../../src/web/components/settings/memory-guard-settings");
const { memoryGuardSettings, DEFAULT_HEAVY_JOBS_MAX, MAX_HEAVY_JOBS_MAX } = await import("../../src/shared/memory-guard");

afterAll(uninstallDom);

describe("memoryGuardSettings heavy queue", () => {
  it("is off by default and only a boolean turns it on", () => {
    expect(memoryGuardSettings({}).heavyGateEnabled).toBe(false);
    expect(memoryGuardSettings({ heavy_gate_enabled: true }).heavyGateEnabled).toBe(true);
    expect(memoryGuardSettings({ heavy_gate_enabled: false }).heavyGateEnabled).toBe(false);
    expect(memoryGuardSettings({ heavy_gate_enabled: "yes" as unknown as boolean }).heavyGateEnabled).toBe(false);
  });

  it("limit defaults to 3, keeps 0..8 whole numbers (0 = no limit), and refuses the rest", () => {
    expect(DEFAULT_HEAVY_JOBS_MAX).toBe(3);
    expect(memoryGuardSettings({}).heavyJobsMax).toBe(3);
    for (const ok of [0, 1, 8]) expect(memoryGuardSettings({ heavy_jobs_max: ok }).heavyJobsMax).toBe(ok);
    for (const bad of [9, 2.5, -1, Number.NaN]) {
      expect(memoryGuardSettings({ heavy_jobs_max: bad }).heavyJobsMax).toBe(3);
    }
    expect(MAX_HEAVY_JOBS_MAX).toBe(8);
  });
});

describe("MemoryGuardSettingsFields heavy queue fields", () => {
  async function render(settings: Record<string, number | boolean>) {
    const saved: Record<string, number | boolean>[] = [];
    const view = await mount(
      <MemoryGuardSettingsFields
        settings={settings}
        revision={0}
        labelSize="text-xs"
        fieldGap="space-y-1"
        onSave={(patch) => saved.push(patch as Record<string, number | boolean>)}
      />,
    );
    const input = () => view.container.querySelector("#ai-heavy-jobs-max") as HTMLInputElement | null;
    const toggle = view.container.querySelector("#ai-heavy-gate") as HTMLElement;
    const blurWith = async (value: string) => {
      await act(async () => {
        const el = input()!;
        el.value = value;
        el.dispatchEvent(new window.FocusEvent("focusout", { bubbles: true }) as unknown as Event);
      });
    };
    return { view, input, toggle, saved, blurWith };
  }

  it("shows the switch off with no limit field, and saves turning it on", async () => {
    const { view, input, toggle, saved } = await render({});
    try {
      expect(view.container.textContent).toContain("Queue heavy jobs (tests, builds)");
      expect(toggle.getAttribute("aria-checked")).toBe("false");
      expect(input()).toBeNull();
      await act(async () => {
        toggle.click();
      });
      expect(saved).toEqual([{ heavy_gate_enabled: true }]);
    } finally {
      await view.unmount();
    }
  });

  it("with the queue on shows the limit in force and saves a change as heavy_jobs_max", async () => {
    const { view, input, toggle, saved, blurWith } = await render({ heavy_gate_enabled: true });
    try {
      expect(toggle.getAttribute("aria-checked")).toBe("true");
      expect(input()!.value).toBe("3");
      expect(input()!.min).toBe("0");
      expect(view.container.textContent).toContain("Heavy jobs at once (0 = no limit, 1 = one at a time)");
      await blurWith("5");
      expect(saved).toEqual([{ heavy_jobs_max: 5 }]);
      await blurWith("0");
      expect(saved.at(-1)).toEqual({ heavy_jobs_max: 0 });
      await act(async () => {
        toggle.click();
      });
      expect(saved.at(-1)).toEqual({ heavy_gate_enabled: false });
    } finally {
      await view.unmount();
    }
  });

  it("brings a typed number into 0..8 and leaves a cleared field unsaved", async () => {
    const { view, input, saved, blurWith } = await render({ heavy_gate_enabled: true, heavy_jobs_max: 4 });
    try {
      expect(input()!.value).toBe("4");
      await blurWith("-3");
      expect(saved).toEqual([{ heavy_jobs_max: 0 }]);
      expect(input()!.value).toBe("0");
      await blurWith("50");
      expect(saved.at(-1)).toEqual({ heavy_jobs_max: 8 });
      await blurWith("");
      expect(saved.length).toBe(2);
      expect(input()!.value).toBe("4"); // the saved value in the props, which this harness does not update
    } finally {
      await view.unmount();
    }
  });
});
