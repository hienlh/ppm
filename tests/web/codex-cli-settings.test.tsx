/** Settings → AI Provider → Codex → Codex CLI: what each stored value shows. */
import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
installGlobal("DocumentFragment", (window as unknown as { DocumentFragment: unknown }).DocumentFragment);
let CodexCliSettings: typeof import("../../src/web/components/settings/codex-cli-settings").CodexCliSettings;
beforeAll(async () => {
  ({ CodexCliSettings } = await import("../../src/web/components/settings/codex-cli-settings"));
});

afterAll(uninstallDom);

const { act } = await import("react");

const press = async (el: Element, ...events: Event[]) => {
  await act(async () => { for (const e of events) el.dispatchEvent(e); });
};

describe("CodexCliSettings", () => {
  it("saves null when the default is chosen", async () => {
    const saved: (string | null)[] = [];
    const view = await mount(<CodexCliSettings version="path" saving={false} onSave={(v) => saved.push(v)} />);
    try {
      const trigger = view.container.querySelector("#ai-codex-cli") as HTMLElement;
      await press(trigger, new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      const option = [...document.body.querySelectorAll('[role="option"]')].find(
        (el) => el.textContent?.trim() === "PPM-managed (default)",
      )!;
      await press(
        option,
        new PointerEvent("pointermove", { bubbles: true, cancelable: true }),
        new PointerEvent("pointerup", { bubbles: true, cancelable: true }),
        new MouseEvent("click", { bubbles: true, cancelable: true }),
      );
      expect(saved).toEqual([null]);
    } finally {
      await view.unmount();
    }
  });


  it.each([
    [undefined, "PPM-managed (default)"],
    ["path", "codex on this server's PATH"],
    ["0.178.0", "PPM-managed 0.178.0 (pinned)"],
  ])("shows %s as %s", async (version, label) => {
    const view = await mount(<CodexCliSettings version={version} saving={false} onSave={() => {}} />);
    try {
      expect(view.container.querySelector("#ai-codex-cli")?.textContent).toContain(label);
    } finally {
      await view.unmount();
    }
  });
});
