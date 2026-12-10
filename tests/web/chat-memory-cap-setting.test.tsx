/**
 * Settings → AI Provider's "Memory cap per chat" (ppm/107): it shows the cap in force (16 GB when unset),
 * saves `chat_memory_max_gb` on blur, brings a typed number into range, and 0 is a value (off), not a blank.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";

installDom();
const { act } = await import("react");
const { MemoryGuardSettingsFields } = await import("../../src/web/components/settings/memory-guard-settings");
const { memoryGuardSettings, DEFAULT_CHAT_MEMORY_MAX_GB, MAX_CHAT_MEMORY_MAX_GB } = await import("../../src/shared/memory-guard");

afterAll(uninstallDom);

describe("memoryGuardSettings chat cap", () => {
  it("defaults to 16 GB, keeps 0 and whole numbers, and refuses the rest", () => {
    expect(DEFAULT_CHAT_MEMORY_MAX_GB).toBe(16);
    expect(memoryGuardSettings({}).chatMemoryMaxGB).toBe(16);
    expect(memoryGuardSettings({ chat_memory_max_gb: 0 }).chatMemoryMaxGB).toBe(0);
    expect(memoryGuardSettings({ chat_memory_max_gb: 24 }).chatMemoryMaxGB).toBe(24);
    expect(memoryGuardSettings({ chat_memory_max_gb: 2.5 }).chatMemoryMaxGB).toBe(16);
    expect(memoryGuardSettings({ chat_memory_max_gb: MAX_CHAT_MEMORY_MAX_GB + 1 }).chatMemoryMaxGB).toBe(16);
  });
});

describe("MemoryGuardSettingsFields chat cap field", () => {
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
    const input = view.container.querySelector("#ai-chat-memory-max") as HTMLInputElement;
    const blurWith = async (value: string) => {
      await act(async () => {
        input.value = value;
        input.dispatchEvent(new window.FocusEvent("focusout", { bubbles: true }) as unknown as Event);
      });
    };
    return { view, input, saved, blurWith };
  }

  it("shows the cap in force and saves a change as chat_memory_max_gb", async () => {
    const { view, input, saved, blurWith } = await render({});
    try {
      expect(input).not.toBeNull();
      expect(input.value).toBe("16");
      expect(view.container.textContent).toContain("Memory cap per chat (GB, 0 = off)");
      await blurWith("8");
      expect(saved).toEqual([{ chat_memory_max_gb: 8 }]);
      await blurWith("0");
      expect(saved.at(-1)).toEqual({ chat_memory_max_gb: 0 });
    } finally {
      await view.unmount();
    }
  });

  it("brings a typed number into range and leaves a cleared field unsaved", async () => {
    const { view, input, saved, blurWith } = await render({ chat_memory_max_gb: 24 });
    try {
      expect(input.value).toBe("24");
      await blurWith("5000");
      expect(saved).toEqual([{ chat_memory_max_gb: 1024 }]);
      expect(input.value).toBe("1024");
      await blurWith("");
      expect(saved.length).toBe(1);
      expect(input.value).toBe("24");
    } finally {
      await view.unmount();
    }
  });
});
