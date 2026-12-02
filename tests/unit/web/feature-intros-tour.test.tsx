/**
 * The "PPM has new features" screen, mounted through the real `OnboardingRoot`: when it shows for
 * a new and an existing install, what Save and Later send, the once-per-open skip rule, another
 * device's answer closing it, the tunnel popup keeping it (and the tour) back, and Settings →
 * Tools' NEW markers.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { act } from "react";
import { installDom, installGlobal, uninstallDom, mount, click, type Mounted } from "../../helpers/react-dom";
import { FEATURE_INTROS, FEATURE_INTROS_CHANGED_EVENT, type FeatureIntro } from "../../../src/shared/feature-intros";

installDom();
installGlobal("MutationObserver", window.MutationObserver);
afterAll(uninstallDom);
const { OnboardingRoot } = await import("../../../src/web/components/onboarding/onboarding-root");
const { ToolsSettingsSection } = await import("../../../src/web/components/settings/tools-settings-section");
const { featurePartAllowed } = await import("../../../src/web/lib/onboarding/feature-intros-client");
const { useFeatureIntrosStore } = await import("../../../src/web/stores/feature-intros-store");
const { useOnboardingStore } = await import("../../../src/web/stores/onboarding-store");
const { initialOnboardingState, hydrateOnboarding } = await import("../../../src/web/lib/onboarding/onboarding-state");
const { useProjectStore } = await import("../../../src/web/stores/project-store");
const { useFirstRunPopupStore } = await import("../../../src/web/stores/first-run-popup-store");
const { api } = await import("../../../src/web/lib/api-client");

const INTRO = FEATURE_INTROS[0]!;
const SECOND: FeatureIntro = { id: "second-feature", title: "A second feature", body: "More.", tools: ["open_url"], recommended: "on", since: "x" };
const VOICE = FEATURE_INTROS.find((i) => i.setting === "voice_messages")!;
const LEARN = FEATURE_INTROS.find((i) => i.setting === "voice_self_learning")!;
const AGENT_ORG = FEATURE_INTROS.find((i) => i.setting === "agent_org")!;
const WEB_BROWSER = FEATURE_INTROS.find((i) => i.setting === "web_browser")!;
let view: Mounted | null = null;
let served: { pending: FeatureIntro[]; isExistingUser: boolean; newInSettings: string[]; newInSettingsAnswers: Record<string, "on" | "off"> };
let posts: Array<[string, unknown]> = [];
let get: ReturnType<typeof spyOn>;
let post: ReturnType<typeof spyOn>;

beforeEach(() => {
  served = { pending: [INTRO], isExistingUser: true, newInSettings: [], newInSettingsAnswers: {} };
  useFirstRunPopupStore.setState({ tunnelSetupOpen: false });
  posts = [];
  useFeatureIntrosStore.getState().reset();
  useOnboardingStore.setState(initialOnboardingState());
  useProjectStore.setState({ activeProject: null } as never);
  get = spyOn(api, "get").mockImplementation(((path: string) => path === "/api/feature-intros"
    ? Promise.resolve(structuredClone(served))
    : Promise.resolve({ default_provider: "claude", providers: {}, ppm_tools: {} })) as never);
  post = spyOn(api, "post").mockImplementation(((path: string, body?: unknown) => { posts.push([path, body]); return Promise.resolve({}); }) as never);
});
afterEach(async () => { await view?.unmount(); view = null; get.mockRestore(); post.mockRestore(); });

async function flush(): Promise<void> {
  for (let i = 0; i < 5; i++) await act(async () => { await Promise.resolve(); });
}
const button = (label: string) => Array.from(document.querySelectorAll("button")).find((n) => n.textContent?.trim() === label) ?? null;
const dialog = () => document.querySelector("[data-feature-intros-screen]");
const rows = () => Array.from(document.querySelectorAll("[data-feature-intro-row]")).map((n) => n.getAttribute("data-feature-intro-row"));
const switchOf = (id: string) => document.querySelector(`[data-feature-intro-row="${id}"] [role="switch"]`);
const toggle = (id: string) => click(switchOf(id));
async function mountRoot(): Promise<void> {
  view = await mount(<OnboardingRoot openProjects={() => {}} openNavigation={() => {}} closeNavigation={() => {}} />);
  await flush();
}

describe("when the screen shows", () => {
  it("waits for a new install's basic tour, and shows at once for an install in use", () => {
    const base = { remaining: 1, isExistingUser: false, closed: false };
    for (const tourStatus of ["unseen", "choosing", "active", "paused"] as const) expect(featurePartAllowed({ ...base, tourStatus })).toBe(false);
    for (const tourStatus of ["finished", "dismissed"] as const) expect(featurePartAllowed({ ...base, tourStatus })).toBe(true);
    expect(featurePartAllowed({ ...base, isExistingUser: true, tourStatus: "unseen" })).toBe(true);
    expect(featurePartAllowed({ ...base, isExistingUser: true, tourStatus: "unseen", closed: true })).toBe(false);
    expect(featurePartAllowed({ ...base, isExistingUser: true, tourStatus: "unseen", remaining: 0 })).toBe(false);
    // A tour under way here goes first for an install in use too.
    for (const tourStatus of ["choosing", "active", "paused"] as const) expect(featurePartAllowed({ ...base, isExistingUser: true, tourStatus })).toBe(false);
    for (const tourStatus of ["finished", "dismissed"] as const) expect(featurePartAllowed({ ...base, isExistingUser: true, tourStatus })).toBe(true);
  });

  it("lets a tour reloaded mid-way finish even though its chat made the install count as in use", async () => {
    // The new user sent the tour's chat (the server now says "in use"), then reloaded: the running
    // tour comes back paused and keeps the panel.
    served.isExistingUser = true;
    const persisted = JSON.stringify({ version: 1, status: "active", familiarity: "beginner", goal: "ai", currentStep: "history",
      completed: ["project", "chat", "send"], skipped: [], projectName: "demo", sessionId: "s1" });
    useOnboardingStore.setState(hydrateOnboarding(persisted));
    useProjectStore.setState({ activeProject: { name: "demo", path: "/tmp/demo" } } as never);
    expect(useOnboardingStore.getState().status).toBe("paused");
    await mountRoot();
    expect(dialog()).toBeNull();
    expect(document.body.textContent).toContain("Continue when you're ready");
    await act(async () => { useOnboardingStore.getState().resume("demo"); });
    await flush();
    expect(dialog()).toBeNull();
    expect(useOnboardingStore.getState().status).toBe("active");
    await act(async () => { useOnboardingStore.getState().dismiss(); });
    await flush();
    expect(dialog()?.textContent).toContain(INTRO.title);
  });

  it("gives an existing user the screen directly and never starts the basic tour", async () => {
    await mountRoot();
    expect(dialog()?.textContent).toContain(INTRO.title);
    expect(document.body.textContent).not.toContain("Get started with PPM");
    expect(useOnboardingStore.getState().status).toBe("unseen");
    expect(document.activeElement).toBe(dialog());
  });

  it("queues a new user's screen until the basic tour is dismissed, or shows it when it already finished", async () => {
    served.isExistingUser = false;
    useOnboardingStore.setState({ status: "paused" });
    await mountRoot();
    expect(dialog()).toBeNull();
    await act(async () => { useOnboardingStore.getState().dismiss(); });
    expect(dialog()?.textContent).toContain(INTRO.title);
    await view!.unmount();
    useFeatureIntrosStore.getState().reset();
    useOnboardingStore.setState({ ...initialOnboardingState(), status: "finished", goal: "ai", familiarity: "beginner", currentStep: "history" });
    await mountRoot();
    expect(dialog()?.textContent).toContain(INTRO.title);
  });

  it("waits while the tunnel popup is open, and so does the basic tour", async () => {
    useFirstRunPopupStore.setState({ tunnelSetupOpen: true });
    await mountRoot();
    expect(dialog()).toBeNull();
    await act(async () => { useFirstRunPopupStore.getState().setTunnelSetupOpen(false); });
    await flush();
    expect(dialog()?.textContent).toContain(INTRO.title);
    // A new install: the tour's offer waits for the tunnel popup the same way.
    await view!.unmount();
    useFeatureIntrosStore.getState().reset();
    served = { pending: [], isExistingUser: false, newInSettings: [], newInSettingsAnswers: {} };
    useFirstRunPopupStore.setState({ tunnelSetupOpen: true });
    await mountRoot();
    expect(document.body.textContent).not.toContain("Get started with PPM");
    await act(async () => { useFirstRunPopupStore.getState().setTunnelSetupOpen(false); });
    await flush();
    expect(document.body.textContent).toContain("Get started with PPM");
  });
});

describe("answering on one screen", () => {
  it("lists every open feature at once, each switch at its recommendation", async () => {
    served.pending = [INTRO, SECOND];
    await mountRoot();
    expect(rows()).toEqual([INTRO.id, SECOND.id]);
    expect(switchOf(INTRO.id)?.getAttribute("aria-checked")).toBe(INTRO.recommended === "on" ? "true" : "false");
    expect(switchOf(SECOND.id)?.getAttribute("aria-checked")).toBe("true");
    expect(document.body.textContent).not.toMatch(/\d+ of \d+/);
  });

  it("Turn on recommended sends every switch in one request and closes the screen", async () => {
    served.pending = [INTRO, SECOND];
    await mountRoot();
    await click(button("Turn on recommended"));
    await flush();
    expect(posts).toEqual([["/api/feature-intros/answers", { answers: { [INTRO.id]: INTRO.recommended, [SECOND.id]: "on" } }]]);
    expect(dialog()).toBeNull();
  });

  it("a moved switch turns the button into Save choices and sends what the switches say", async () => {
    served.pending = [INTRO, SECOND];
    await mountRoot();
    await toggle(SECOND.id);
    expect(button("Turn on recommended")).toBeNull();
    await click(button("Save choices"));
    await flush();
    expect(posts).toEqual([["/api/feature-intros/answers", { answers: { [INTRO.id]: INTRO.recommended, [SECOND.id]: "off" } }]]);
  });

  it("keeps a moved switch when something takes the panel for a moment", async () => {
    served.pending = [INTRO, SECOND];
    await mountRoot();
    await toggle(SECOND.id);
    expect(switchOf(SECOND.id)?.getAttribute("aria-checked")).toBe("false");
    // The tunnel question (or the palette) takes over, and the screen unmounts…
    await act(async () => { useFirstRunPopupStore.getState().setTunnelSetupOpen(true); });
    await flush();
    expect(dialog()).toBeNull();
    // …and comes back with the switch where the user left it.
    await act(async () => { useFirstRunPopupStore.getState().setTunnelSetupOpen(false); });
    await flush();
    expect(switchOf(SECOND.id)?.getAttribute("aria-checked")).toBe("false");
    await click(button("Save choices"));
    await flush();
    expect(posts).toEqual([["/api/feature-intros/answers", { answers: { [INTRO.id]: INTRO.recommended, [SECOND.id]: "off" } }]]);
  });

  it("keeps voice self-learning off the save while voice messages are switched off on the same screen", async () => {
    served.pending = [VOICE, LEARN];
    await mountRoot();
    expect(VOICE.recommended).toBe("off");
    expect(switchOf(LEARN.id)?.hasAttribute("disabled")).toBe(true);
    expect(document.body.textContent).toContain("Needs voice messages on.");
    await click(button("Turn on recommended") ?? button("Save choices"));
    await flush();
    expect(posts).toEqual([["/api/feature-intros/answers", { answers: { [VOICE.id]: "off" } }]]);
  });

  it("answers voice self-learning once voice messages are switched on", async () => {
    served.pending = [VOICE, LEARN];
    await mountRoot();
    await toggle(VOICE.id);
    expect(switchOf(LEARN.id)?.hasAttribute("disabled")).toBe(false);
    await click(button("Save choices"));
    await flush();
    expect(posts).toEqual([["/api/feature-intros/answers", { answers: { [VOICE.id]: "on", [LEARN.id]: LEARN.recommended } }]]);
  });

  it("Later puts every feature off in one request, once for the whole app open", async () => {
    served.pending = [INTRO, SECOND];
    await mountRoot();
    await click(button("Later"));
    await flush();
    expect(posts).toEqual([["/api/feature-intros/skip", { ids: [INTRO.id, SECOND.id] }]]);
    expect(dialog()).toBeNull();
    // Both are still pending on the server; this open asks no more and records no more skips.
    await act(async () => { window.dispatchEvent(new CustomEvent(FEATURE_INTROS_CHANGED_EVENT)); });
    await flush();
    await act(async () => { await useFeatureIntrosStore.getState().later(); });
    expect(posts).toHaveLength(1);
    expect(document.body.textContent).not.toContain("PPM has new features");
  });

  it("the X counts as Later", async () => {
    await mountRoot();
    await click(document.querySelector('[aria-label="Close, ask me later"]'));
    await flush();
    expect(posts).toEqual([["/api/feature-intros/skip", { ids: [INTRO.id] }]]);
    expect(dialog()).toBeNull();
  });

  it("hides with no skip of its own when another tab or device put the screen off", async () => {
    served.pending = [INTRO, SECOND];
    await mountRoot();
    expect(dialog()).not.toBeNull();
    const detail = { type: FEATURE_INTROS_CHANGED_EVENT, change: "skip", ids: [INTRO.id, SECOND.id] };
    await act(async () => { window.dispatchEvent(new CustomEvent(FEATURE_INTROS_CHANGED_EVENT, { detail })); });
    await flush();
    expect(dialog()).toBeNull();
    await act(async () => { await useFeatureIntrosStore.getState().later(); });
    expect(posts).toEqual([]);
  });

  it("understands an older device's single-feature skip too", async () => {
    await mountRoot();
    const detail = { type: FEATURE_INTROS_CHANGED_EVENT, change: "skip", id: INTRO.id, answer: null };
    await act(async () => { window.dispatchEvent(new CustomEvent(FEATURE_INTROS_CHANGED_EVENT, { detail })); });
    await flush();
    expect(dialog()).toBeNull();
  });

  it("keeps the newest list when two loads finish out of order", async () => {
    const replies: Array<(value: unknown) => void> = [];
    get.mockImplementation(((path: string) => path === "/api/feature-intros"
      ? new Promise((resolve) => { replies.push(resolve); })
      : Promise.resolve({})) as never);
    const store = useFeatureIntrosStore.getState();
    const older = store.load();
    const newer = store.load();
    replies[1]!({ pending: [], isExistingUser: true, newInSettings: [] });
    await newer;
    replies[0]!({ pending: [INTRO], isExistingUser: true, newInSettings: [] });
    await older;
    expect(useFeatureIntrosStore.getState().view?.pending).toEqual([]);
  });

  it("disappears when another device answers", async () => {
    await mountRoot();
    expect(dialog()).not.toBeNull();
    served.pending = [];
    await act(async () => { window.dispatchEvent(new CustomEvent(FEATURE_INTROS_CHANGED_EVENT)); });
    await flush();
    expect(dialog()).toBeNull();
    expect(posts).toEqual([]);
  });
});

describe("the basic tour's own offer", () => {
  const offered = () => (document.body.textContent ?? "").includes("Get started with PPM");

  it("is not made to an install in use, before or after its question is answered", async () => {
    await mountRoot();
    expect(offered()).toBe(false);
    await click(button("Turn on recommended") ?? button("Save choices"));
    await flush();
    expect(dialog()).toBeNull();
    expect(offered()).toBe(false);
    expect(useOnboardingStore.getState().status).toBe("unseen");
  });

  it("is made to a new install once the server says it is new, and not before", async () => {
    served = { pending: [], isExistingUser: false, newInSettings: [], newInSettingsAnswers: {} };
    let reply: (value: unknown) => void = () => {};
    get.mockImplementation(((path: string) => path === "/api/feature-intros"
      ? new Promise((resolve) => { reply = resolve; })
      : Promise.resolve({})) as never);
    await mountRoot();
    expect(offered()).toBe(false);
    await act(async () => { reply(structuredClone(served)); });
    await flush();
    expect(offered()).toBe(true);
  });

  it("is still made when the server cannot say", async () => {
    get.mockImplementation(((path: string) => path === "/api/feature-intros"
      ? Promise.reject(new Error("offline"))
      : Promise.resolve({})) as never);
    await mountRoot();
    expect(offered()).toBe(true);
  });
});

describe("Settings → Tools", () => {
  it("marks the tools of a feature decided without the user as NEW for this visit, and records the visit", async () => {
    served = { pending: [], isExistingUser: true, newInSettings: [INTRO.id], newInSettingsAnswers: { [INTRO.id]: "off" } };
    view = await mount(<ToolsSettingsSection />);
    await flush();
    const marked = Array.from(document.querySelectorAll("[data-new-tool]")).map((n) => n.getAttribute("data-new-tool"));
    expect(marked).toEqual([...INTRO.tools]);
    expect(posts).toEqual([[`/api/feature-intros/${INTRO.id}/seen-in-settings`, undefined]]);
    // Off, and still switchable.
    const create = Array.from(document.querySelectorAll('[role="switch"]')).find((n) => n.closest("div")?.textContent?.includes("create_session"));
    expect(create?.getAttribute("aria-checked")).toBe("false");
  });

  it("lists a new install's setting features with the answer they were given and where they live", async () => {
    served = {
      pending: [], isExistingUser: false, newInSettings: [WEB_BROWSER.id, AGENT_ORG.id],
      newInSettingsAnswers: { [WEB_BROWSER.id]: "off", [AGENT_ORG.id]: "on" },
    };
    view = await mount(<ToolsSettingsSection />);
    await flush();
    const listed = Array.from(document.querySelectorAll("[data-new-feature]"));
    expect(listed.map((n) => n.getAttribute("data-new-feature"))).toEqual([WEB_BROWSER.id, AGENT_ORG.id]);
    expect(listed[0]?.textContent).toContain(WEB_BROWSER.title);
    expect(listed[0]?.textContent).toContain("Off");
    expect(listed[0]?.textContent).toContain("Change in Settings → Web Browser");
    expect(listed[1]?.textContent).toContain("On");
    expect(posts.map(([path]) => path)).toEqual([
      `/api/feature-intros/${WEB_BROWSER.id}/seen-in-settings`, `/api/feature-intros/${AGENT_ORG.id}/seen-in-settings`,
    ]);
  });

  it("shows no marker when nothing was decided without the user", async () => {
    served = { pending: [INTRO], isExistingUser: true, newInSettings: [], newInSettingsAnswers: {} };
    view = await mount(<ToolsSettingsSection />);
    await flush();
    expect(document.querySelectorAll("[data-new-tool]")).toHaveLength(0);
    expect(document.querySelector("[data-new-features-block]")).toBeNull();
    expect(posts).toEqual([]);
  });
});
