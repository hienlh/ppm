/**
 * Settings → PPM Assistant → Manager chats, the "Approves specs for you" switch (ppm/269): turning it on asks first
 * and posts, turning it off takes effect at once, and it always shows what the server's list says.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { click, installDom, installGlobal, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
installGlobal("DocumentFragment", (window as unknown as { DocumentFragment: unknown }).DocumentFragment);
installGlobal("MutationObserver", (window as unknown as { MutationObserver: unknown }).MutationObserver);
const { act, createElement } = await import("react");
const { toast } = await import("sonner");
const { api } = await import("../../src/web/lib/api-client");
const { useProjectStore } = await import("../../src/web/stores/project-store");
const { AssistantManagerChatsSection } = await import("../../src/web/components/settings/assistant/assistant-manager-chats-section");
const { focusSettingsField } = await import("../../src/web/lib/settings-field-focus");
const { useAssistantSettingsTab } = await import("../../src/web/components/settings/assistant-settings-tab-store");
const { SPEC_MANAGER_CAN, SPEC_RESET_WARNING } = await import("../../src/web/lib/spec-manager-grant");

const manager = (projectName: string, over: Record<string, unknown> = {}) => ({
  sessionId: `mgr-${projectName}`, projectName, title: "Manager", permissionMode: "default", digest: false,
  telegramDetail: "normal", approves: false, waiting: 0, rulesPending: false, ...over,
});

let list: ReturnType<typeof manager>[] = [];
const posts: string[] = [];
const patches: [string, unknown][] = [];
let answer: () => Promise<unknown> = async () => ({ updated: true });
let view: Mounted | null = null;
const spies: Array<{ mockRestore(): void }> = [];
const toasts: string[] = [];
const before = useProjectStore.getState().projects;

beforeEach(() => {
  posts.length = patches.length = toasts.length = 0;
  answer = async () => ({ updated: true });
  useProjectStore.setState({ projects: [{ name: "Web", path: "/tmp/web" }] as never });
  spies.push(spyOn(api, "get").mockImplementation((async (url: string) => {
    if (url === "/api/assistant/managers") return { managers: list };
    return { settings: { manager_default_mode: "default", manager_template: "" }, managerTemplateBuiltIn: "" };
  }) as never));
  spies.push(spyOn(api, "post").mockImplementation((async (url: string) => {
    posts.push(url);
    return answer();
  }) as never));
  spies.push(spyOn(api, "patch").mockImplementation((async (url: string, body: unknown) => {
    patches.push([url, body]);
    return answer();
  }) as never));
  spies.push(spyOn(toast, "error").mockImplementation(((title: string) => toasts.push(title)) as never));
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const s of spies.splice(0)) s.mockRestore();
  useProjectStore.setState({ projects: before });
});
afterAll(uninstallDom);

const settle = () => act(async () => { await new Promise((r) => setTimeout(r, 0)); });
async function show(...managers: ReturnType<typeof manager>[]) {
  list = managers;
  view = await mount(createElement(AssistantManagerChatsSection));
  await settle();
}
const toggle = (p = "Web") => document.querySelector(`[aria-label="Approves specs for you in ${p}"]`) as HTMLButtonElement;
const button = (text: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === text) ?? null;
const asked = () => document.body.textContent?.includes("manager chat approve specs for you?") ?? false;

describe("Approves specs for you", () => {
  it("asks before turning it on, and Cancel changes nothing", async () => {
    await show(manager("Web"));
    expect(toggle().getAttribute("aria-checked")).toBe("false");
    expect(toggle().closest("[data-settings-field]")?.getAttribute("data-settings-field")).toBe("managers.web.spec_approvals");
    await click(toggle());
    expect(document.body.textContent).toContain("Let the Web manager chat approve specs for you?");
    expect(document.body.textContent).toContain(SPEC_MANAGER_CAN);
    expect(document.body.textContent).toContain(SPEC_RESET_WARNING);
    expect(posts).toEqual([]);
    await click(button("Cancel"));
    expect(asked()).toBe(false);
    expect(posts).toEqual([]);
    expect(patches).toEqual([]);
  });

  it("posts the grant after Allow", async () => {
    await show(manager("Web"));
    await click(toggle());
    await click(button("Allow"));
    await settle();
    expect(posts).toEqual(["/api/assistant/managers/Web/spec-approvals"]);
    expect(patches).toEqual([]);
    expect(toasts).toEqual([]);
  });

  it("turns off at once, and says when and where it was turned on", async () => {
    await show(manager("Web", { approves: true, approvedAt: Date.UTC(2026, 11, 23, 3), approvedBy: "settings" }));
    expect(toggle().getAttribute("aria-checked")).toBe("true");
    const since = document.querySelector("[data-manager-specs-since]")?.textContent;
    expect(since).toMatch(/^On since .*23.* · turned on in Settings$/);
    await click(toggle());
    await settle();
    expect(asked()).toBe(false);
    expect(patches).toEqual([["/api/assistant/managers/Web", { approves: false }]]);
    expect(posts).toEqual([]);
  });

  it("names the card, names nothing when the server does not know, and dates nothing when off", async () => {
    await show(manager("Web", { approves: true, approvedAt: 0, approvedBy: "card" }));
    expect(document.querySelector("[data-manager-specs-since]")?.textContent).toEndWith("· turned on from a card");
    await view!.unmount();
    await show(manager("Web", { approves: true, approvedAt: 0 }));
    expect(document.querySelector("[data-manager-specs-since]")?.textContent).not.toContain("·");
    await view!.unmount();
    await show(manager("Web"));
    expect(document.querySelector("[data-manager-specs-since]")).toBeNull();
  });

  it("is disabled while saving, and a refused press leaves it off", async () => {
    let refuse!: (e: Error) => void;
    answer = () => new Promise((_, reject) => { refuse = reject; });
    await show(manager("Web"));
    await click(toggle());
    await click(button("Allow"));
    expect(toggle().disabled).toBe(true);
    await act(async () => { refuse(new Error("no")); });
    await settle();
    expect(toasts).toEqual(["Could not turn it on"]);
    expect(toggle().getAttribute("aria-checked")).toBe("false");
    expect(toggle().disabled).toBe(false);
  });

  it("on a removed project can only be turned off", async () => {
    await show(manager("gone"), manager("old", { approves: true }));
    expect(toggle("gone").disabled).toBe(true);
    expect(toggle("old").disabled).toBe(false);
  });

  it("is where a link to it lands: the Manager chats sub-tab, not General", async () => {
    useAssistantSettingsTab.getState().setTab("general");
    await show(manager("Web"));
    expect(await focusSettingsField("managers.web.spec_approvals", 0)).toBe(true);
    expect(useAssistantSettingsTab.getState().tab).toBe("managers");
    expect(document.querySelector("[data-settings-field-focused]")?.getAttribute("data-settings-field")).toBe("managers.web.spec_approvals");
    useAssistantSettingsTab.getState().setTab("general");
  });
});
