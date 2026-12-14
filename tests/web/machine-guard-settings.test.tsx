/**
 * Settings → AI Provider → Machine guard (ppm/293): the two switches show the rules in force (database rule on, build
 * rule off when unset) and save `machine_guard` patches; the allow list adds and removes entries and refuses a blank,
 * a duplicate or an over-long one without saving.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, mount, uninstallDom } from "./helpers/react-dom";
import type { MachineGuardSettings } from "../../src/web/lib/api-settings";

installDom();
const { act } = await import("react");
const { MachineGuardSettingsFields, machineGuardSettings, allowEntryProblem, MACHINE_GUARD_ALLOW_MAX_LENGTH } = await import(
  "../../src/web/components/settings/machine-guard-settings"
);

afterAll(uninstallDom);

describe("machineGuardSettings", () => {
  it("defaults to the database rule alone and trims the allow list", () => {
    expect(machineGuardSettings(undefined)).toEqual({ noNativeRustBuild: false, blockPpmDb: true, allow: [] });
    expect(machineGuardSettings({ no_native_rust_build: true, block_ppm_db: false, allow: [" a ", ""] })).toEqual({
      noNativeRustBuild: true,
      blockPpmDb: false,
      allow: ["a"],
    });
  });

  it("says why an entry cannot be added", () => {
    expect(allowEntryProblem("  ", [])).toContain("Type");
    expect(allowEntryProblem("x", ["x"])).toContain("Already");
    expect(allowEntryProblem("x".repeat(MACHINE_GUARD_ALLOW_MAX_LENGTH + 1), [])).toContain("At most");
    expect(allowEntryProblem("ok", [])).toBeNull();
  });
});

describe("MachineGuardSettingsFields", () => {
  async function render(settings: MachineGuardSettings | undefined) {
    const saved: MachineGuardSettings[] = [];
    const view = await mount(
      <MachineGuardSettingsFields settings={settings} labelSize="text-xs" fieldGap="space-y-1" onSave={(p) => saved.push(p)} />,
    );
    const q = <T extends Element>(sel: string) => view.container.querySelector(sel) as T;
    const click = async (el: Element) => {
      await act(async () => {
        el.dispatchEvent(new window.MouseEvent("click", { bubbles: true }) as unknown as Event);
      });
    };
    const type = async (value: string) => {
      const input = q<HTMLInputElement>("#ai-guard-allow");
      await act(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
    };
    const addButton = () => [...view.container.querySelectorAll("button")].find((b) => b.textContent?.includes("Add"))!;
    return { view, q, click, type, saved, addButton };
  }

  it("shows the rules in force and saves each switch as a machine_guard patch", async () => {
    const { view, q, click, saved } = await render(undefined);
    try {
      const rust = q<HTMLButtonElement>("#ai-guard-rust-build");
      const db = q<HTMLButtonElement>("#ai-guard-ppm-db");
      expect(rust.getAttribute("aria-checked")).toBe("false");
      expect(db.getAttribute("aria-checked")).toBe("true");
      await click(rust);
      await click(db);
      expect(saved).toEqual([{ no_native_rust_build: true }, { block_ppm_db: false }]);
    } finally {
      await view.unmount();
    }
  });

  it("adds an entry, refuses a duplicate without saving, and removes one", async () => {
    const { view, click, type, saved, addButton } = await render({ allow: ["cargo check --offline"] });
    try {
      expect(view.container.textContent).toContain("cargo check --offline");
      await type("  sqlite3 ~/.ppm/ppm.db .schema ");
      await click(addButton());
      expect(saved).toEqual([{ allow: ["cargo check --offline", "sqlite3 ~/.ppm/ppm.db .schema"] }]);
      await type("cargo check --offline");
      await click(addButton());
      expect(saved.length).toBe(1);
      expect(view.container.querySelector("[role=alert]")?.textContent).toContain("Already in the list");
      await click(view.container.querySelector('[aria-label="Remove cargo check --offline"]')!);
      expect(saved.at(-1)).toEqual({ allow: [] });
    } finally {
      await view.unmount();
    }
  });
});
