/**
 * Settings → PPM Assistant → Permissions, the three switches that let Full mode ask less (ppm/343): each is off until
 * the user turns it on, turning one on asks first and saves only after "Turn on", turning one off saves at once, and the
 * two that only matter in Full mode are shown in Ask mode only while they are on, so none stays on out of sight.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
installGlobal("DocumentFragment", (window as unknown as { DocumentFragment: unknown }).DocumentFragment);
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
const { act, createElement } = await import("react");
const { api } = await import("../../src/web/lib/api-client");
const { AssistantPermissionsSettings, LOOSER_SWITCHES, FULL_ONLY_IN_ASK_NOTE } = await import("../../src/web/components/settings/assistant/assistant-permissions-settings");

let stored: Record<string, unknown> = {};
const puts: Record<string, unknown>[] = [];
let view: Mounted | null = null;
const spies: Array<{ mockRestore(): void }> = [];

beforeEach(() => {
  puts.length = 0;
  spies.push(spyOn(api, "get").mockImplementation((async (url: string) => {
    if (url === "/api/db/connections") return [];
    return { settings: { ...stored }, providers: [], limits: { instructionsMaxChars: 1000, maxServers: 10 } };
  }) as never));
  spies.push(spyOn(api, "put").mockImplementation((async (_url: string, body: Record<string, unknown>) => {
    puts.push(body);
    stored = { ...stored, ...body };
    return { settings: { ...stored }, providers: [], limits: { instructionsMaxChars: 1000, maxServers: 10 } };
  }) as never));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
});
afterAll(uninstallDom);

const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 0)); });
async function show(settings: Record<string, unknown>) {
  stored = settings;
  view = await mount(createElement(AssistantPermissionsSettings));
  await settle();
  await settle();
}
const toggle = (key: string) => document.querySelector(`[data-looser-switch="${key}"]`) as HTMLButtonElement | null;
const button = (text: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === text) ?? null;

describe("Full mode asking less", () => {
  it("shows all three off in Full mode, and only the Telegram one in Ask mode", async () => {
    await show({ permission_mode: "full" });
    for (const key of Object.keys(LOOSER_SWITCHES)) {
      expect(toggle(key)?.getAttribute("aria-checked")).toBe("false");
    }
    await view!.unmount();
    await show({ permission_mode: "ask" });
    expect(toggle("full_mode_uncapped")).toBeNull();
    expect(toggle("full_mode_escalation")).toBeNull();
    expect(toggle("telegram_script_approval")?.getAttribute("aria-checked")).toBe("false");
  });

  it("keeps a Full-only switch left on in sight in Ask mode, and it can be turned off there", async () => {
    await show({ permission_mode: "ask", full_mode_uncapped: true });
    expect(toggle("full_mode_uncapped")?.getAttribute("aria-checked")).toBe("true");
    expect(toggle("full_mode_escalation")).toBeNull();
    expect(document.body.textContent).toContain(FULL_ONLY_IN_ASK_NOTE);
    await click(toggle("full_mode_uncapped")!);
    await settle();
    expect(puts).toEqual([{ full_mode_uncapped: false }]);
  });

  it("asks before turning one on: Cancel saves nothing, Turn on saves only that key", async () => {
    await show({ permission_mode: "full" });
    await click(toggle("full_mode_uncapped")!);
    expect(document.body.textContent).toContain(LOOSER_SWITCHES.full_mode_uncapped.confirm);
    await click(button("Cancel")!);
    expect(puts).toEqual([]);
    await click(toggle("full_mode_uncapped")!);
    await click(button("Turn on")!);
    await settle();
    expect(puts.length).toBe(1);
    expect(puts[0].full_mode_uncapped).toBe(true);
    expect(puts[0].full_mode_escalation).toBeUndefined();
    expect(toggle("full_mode_uncapped")?.getAttribute("aria-checked")).toBe("true");
  });

  it("turns one off at once, without asking", async () => {
    await show({ permission_mode: "ask", telegram_script_approval: true });
    expect(toggle("telegram_script_approval")?.getAttribute("aria-checked")).toBe("true");
    await click(toggle("telegram_script_approval")!);
    await settle();
    expect(document.body.textContent).not.toContain(LOOSER_SWITCHES.telegram_script_approval.confirm);
    expect(puts.length).toBe(1);
    expect(puts[0].telegram_script_approval).toBe(false);
  });
});
