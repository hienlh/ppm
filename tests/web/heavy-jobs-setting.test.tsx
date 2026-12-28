/**
 * Settings → AI Provider's heavy-job queue: the "Queue heavy jobs" switch (on when unset) and, with it on, "Heavy jobs
 * at once" (1 when unset, 0 = no limit). What is saved is `heavy_queue_enabled` / `heavy_max_parallel`; keys an older
 * build wrote (`heavy_jobs_max`, `heavy_gate_enabled`) are neither shown nor used.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { MemoryGuardSettingsFields } = await import("../../src/web/components/settings/memory-guard-settings");
const { memoryGuardSettings } = await import("../../src/shared/memory-guard");

afterAll(uninstallDom);

describe("memoryGuardSettings heavy queue", () => {
  it("is on unless it was switched off", () => {
    expect(memoryGuardSettings({}).heavyQueueEnabled).toBe(true);
    expect(memoryGuardSettings({ heavy_queue_enabled: false }).heavyQueueEnabled).toBe(false);
    expect(memoryGuardSettings({ heavy_queue_enabled: "no" as unknown as boolean }).heavyQueueEnabled).toBe(true);
  });

  it("does not read what an older build saved (any chat could write it then)", () => {
    const legacy = memoryGuardSettings({ heavy_gate_enabled: false, heavy_jobs_max: 0 } as never);
    expect(legacy.heavyQueueEnabled).toBe(true);
    expect(legacy.heavyMaxParallel).toBe(1);
  });

  it("runs one at a time when unset, and keeps 0 (no limit) to 8", () => {
    expect(memoryGuardSettings({}).heavyMaxParallel).toBe(1);
    for (const ok of [0, 1, 8]) expect(memoryGuardSettings({ heavy_max_parallel: ok }).heavyMaxParallel).toBe(ok);
    for (const bad of [9, 2.5, -1, Number.NaN]) {
      expect(memoryGuardSettings({ heavy_max_parallel: bad }).heavyMaxParallel).toBe(1);
    }
  });

  it("never falls back to the older heavy_jobs_max", () => {
    const at = (ai: object) => memoryGuardSettings(ai as never).heavyMaxParallel;
    expect(at({ heavy_jobs_max: 3 })).toBe(1);
    expect(at({ heavy_jobs_max: 0 })).toBe(1);
    expect(at({ heavy_jobs_max: 3, heavy_max_parallel: 2 })).toBe(2);
    expect(at({ heavy_jobs_max: 3, heavy_max_parallel: 9 })).toBe(1);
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

  it("shows the switch on with one job at a time, and saves a new limit", async () => {
    const { view, input, toggle, saved, blurWith } = await render({});
    try {
      expect(view.container.textContent).toContain("Queue heavy jobs (tests, builds)");
      expect(toggle.getAttribute("aria-checked")).toBe("true");
      expect(input()!.value).toBe("1");
      expect(input()!.min).toBe("0");
      expect(view.container.textContent).toContain("Heavy jobs at once (0 = no limit, 1 = one at a time)");
      await blurWith("5");
      await blurWith("0");
      await blurWith("50");
      expect(saved).toEqual([{ heavy_max_parallel: 5 }, { heavy_max_parallel: 0 }, { heavy_max_parallel: 8 }]);
      await blurWith("");
      expect(saved.length).toBe(3);
      await act(async () => toggle.click());
      expect(saved.at(-1)).toEqual({ heavy_queue_enabled: false });
    } finally {
      await view.unmount();
    }
  });

  it("switched off hides the limit, says low memory still holds a job, and saves turning it on", async () => {
    const { view, input, toggle, saved } = await render({ heavy_queue_enabled: false });
    try {
      expect(toggle.getAttribute("aria-checked")).toBe("false");
      expect(input()).toBeNull();
      const note = view.container.querySelector("#ai-heavy-gate-description")!.textContent!.replace(/\s+/g, " ");
      expect(note).toContain("it is still held while free memory is under the number above");
      await act(async () => toggle.click());
      expect(saved).toEqual([{ heavy_queue_enabled: true }]);
    } finally {
      await view.unmount();
    }
  });

  it("ignores what an older build saved: on, one at a time", async () => {
    const { view, input, toggle } = await render({ heavy_jobs_max: 0, heavy_gate_enabled: false } as never);
    try {
      expect(toggle.getAttribute("aria-checked")).toBe("true");
      expect(input()!.value).toBe("1");
    } finally {
      await view.unmount();
    }
  });
});
