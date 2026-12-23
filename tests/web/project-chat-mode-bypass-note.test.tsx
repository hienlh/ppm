/**
 * Project menu → Permissions, Bypass picked (ppm/293): what the dialog says Bypass still asks
 * about follows Settings → Approvals → "Always-ask limits also in Bypass", which is off by default.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
installGlobal("DocumentFragment", (window as unknown as { DocumentFragment: unknown }).DocumentFragment);
const { act } = await import("react");
const { ProjectChatModeDialog } = await import("../../src/web/components/projects/project-chat-mode-dialog");

afterAll(uninstallDom);
let view: Mounted | null = null;
afterEach(async () => {
  await view?.unmount();
  view = null;
  // The closing dialog moves focus back on a timer; let it fire while there is still a DOM to fire in.
  await new Promise((r) => setTimeout(r, 0));
});

const envelope = (data: unknown) =>
  new Response(JSON.stringify({ ok: true, data }), { headers: { "Content-Type": "application/json" } });

/** `approvals` undefined: the server cannot say (the read fails). */
async function openWithBypass(approvals: Record<string, unknown> | undefined): Promise<string> {
  installGlobal("fetch", async (input: RequestInfo | URL) => {
    const { pathname } = new URL(String(input), "http://localhost");
    if (pathname === "/api/projects/app/settings") return envelope({ defaultPermissionMode: "bypassPermissions" });
    if (pathname === "/api/settings/ai") return envelope({ default_provider: "claude", providers: {} });
    if (pathname === "/api/approval-rules" && approvals) return envelope(approvals);
    return new Response(JSON.stringify({ ok: false, error: "no" }), { status: 500 });
  });
  view = await mount(<ProjectChatModeDialog projectName="app" open onClose={() => {}} />);
  await act(async () => { await new Promise((r) => setTimeout(r, 30)); });
  return document.body.textContent ?? "";
}

const SETTING = "“Always-ask limits also in Bypass”";

describe("Project permissions, Bypass", () => {
  it("switch off: says those calls run too, and promises no question", async () => {
    const text = await openWithBypass({ enabled: true, hardLimitsInBypass: false, rules: [] });
    expect(text).toContain("Runs every tool without asking.");
    expect(text).toContain(`permission changes run too: ${SETTING} is off in Settings → Approvals.`);
    expect(text).not.toContain("still ask");
    expect(text).not.toContain("except the calls that always ask");
  });

  it("switch on: says those calls still ask", async () => {
    const text = await openWithBypass({ enabled: true, hardLimitsInBypass: true, rules: [] });
    expect(text).toContain("Runs every tool without asking, except the calls that always ask.");
    expect(text).toContain("permission changes still ask.");
  });

  it("switch unknown: says they ask only when it is on", async () => {
    const text = await openWithBypass(undefined);
    expect(text).toContain(`ask only when ${SETTING} is on in Settings → Approvals.`);
    expect(text).not.toContain("still ask");
    expect(text).not.toContain("run too");
  });

  it("does not say the strictness limits ask in every mode", async () => {
    const text = await openWithBypass({ enabled: true, hardLimitsInBypass: false, rules: [] });
    expect(text).toContain("permission changes always ask in Smart and Ask.");
  });
});
