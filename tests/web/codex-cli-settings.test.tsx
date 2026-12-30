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

describe("CodexCliSettings", () => {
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
