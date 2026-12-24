/**
 * Settings → AI Provider → Model with no model saved: it shows what the server runs on, not the list's
 * first row (ppm/242: the Claude list is ordered by family and starts with Fable).
 */
import { afterAll, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";

installDom();
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
installGlobal("DocumentFragment", (window as unknown as { DocumentFragment: unknown }).DocumentFragment);
const { act } = await import("react");
const { AISettingsSection } = await import("../../src/web/components/settings/ai-settings-section");

afterAll(uninstallDom);

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });

describe("AISettingsSection with no Claude model saved", () => {
  it("shows the server's default, not the first row", async () => {
    installGlobal("fetch", async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes("/providers/claude/models")) {
        return envelope([
          { value: "claude-fable-5-2", label: "Claude Fable 5.2" },
          { value: "claude-opus-5-5", label: "Claude Opus 5.5" },
          { value: "claude-opus-5-6", label: "Claude Opus 5.6" },
        ]);
      }
      if (url.includes("/providers/status")) return envelope([]);
      if (url.includes("/effort-status")) return envelope({ status: null });
      if (url.endsWith("/api/settings/ai")) {
        return envelope({ default_provider: "claude", providers: { claude: { type: "agent-sdk" } } });
      }
      return envelope([]); // the lists of the sections below (saved approvals and the like)
    });

    const view = await mount(<AISettingsSection />);
    try {
      await act(async () => { await new Promise((r) => setTimeout(r, 60)); });
      const trigger = view.container.querySelector("#ai-model") as HTMLButtonElement;
      expect(trigger.textContent).toContain("Claude Opus 5.6");
    } finally {
      await view.unmount();
    }
  });
});
