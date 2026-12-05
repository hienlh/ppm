import { describe, expect, it } from "bun:test";
import { featureIntroSettingsLink, parseFeatureIntrosView } from "../../../src/web/lib/onboarding/feature-intros-client";
import { answersToSave, switchesStartAt } from "../../../src/web/components/onboarding/feature-intro-answers";
import { FEATURE_INTROS } from "../../../src/shared/feature-intros";

const view = (intro: Record<string, unknown>) => ({ pending: [intro], isExistingUser: true, newInSettings: [] });

describe("parseFeatureIntrosView", () => {
  it("keeps a setting-backed feature's setting, so the screen links to where it lives", () => {
    const parsed = parseFeatureIntrosView(view({
      id: "assistant-full-mode-2026-11", title: "t", body: "b", tools: [], setting: "assistant_permission_mode", since: "2026-11",
    }));
    expect(parsed?.pending[0]?.setting).toBe("assistant_permission_mode");
  });

  it("drops a setting it does not know, and keeps tool features as they were", () => {
    const odd = parseFeatureIntrosView(view({ id: "x", title: "t", body: "b", tools: [], setting: "something_else" }));
    expect(odd?.pending[0]?.setting).toBeUndefined();
    const tools = parseFeatureIntrosView(view({ id: "y", title: "t", body: "b", tools: ["create_session"], recommended: "on" }));
    expect(tools?.pending[0]).toEqual({ id: "y", title: "t", body: "b", tools: ["create_session"], recommended: "on", since: "" });
  });

  it("starts a switch with no recommendation it understands off, never on by a guess", () => {
    for (const recommended of [undefined, "yes", true]) {
      expect(parseFeatureIntrosView(view({ id: "z", title: "t", body: "b", tools: [], recommended }))?.pending[0]?.recommended).toBe("off");
    }
  });

  it("keeps every setting the registry uses", () => {
    for (const intro of FEATURE_INTROS.filter((i) => i.setting)) {
      const parsed = parseFeatureIntrosView(view({ id: intro.id, title: "t", body: "b", tools: [], setting: intro.setting }));
      expect(parsed?.pending[0]?.setting).toBe(intro.setting);
    }
  });

  it("keeps the answers of the features marked NEW, and only those", () => {
    const parsed = parseFeatureIntrosView({
      pending: [], isExistingUser: false, newInSettings: ["a", "b"], newInSettingsAnswers: { a: "on", b: "maybe", c: "off" },
    });
    expect(parsed?.newInSettingsAnswers).toEqual({ a: "on" });
  });
});

describe("featureIntroSettingsLink", () => {
  it("sends each kind of feature to the pane where it is decided", () => {
    expect(featureIntroSettingsLink({ setting: "voice_messages" })?.category).toBe("voice");
    expect(featureIntroSettingsLink({ setting: "assistant_permission_mode" })?.category).toBe("assistant");
    expect(featureIntroSettingsLink({ setting: "smart_approvals" })?.category).toBe("approvals");
    expect(featureIntroSettingsLink({})?.category).toBe("tools");
  });

  it("offers no pane for the org chart, which has none yet", () => {
    expect(featureIntroSettingsLink({ setting: "agent_org" })).toBeNull();
  });
});

describe("the one screen's switches", () => {
  const VOICE = FEATURE_INTROS.find((i) => i.setting === "voice_messages")!;
  const LEARN = FEATURE_INTROS.find((i) => i.setting === "voice_self_learning")!;

  it("start at every feature's recommendation", () => {
    expect(switchesStartAt(FEATURE_INTROS)).toEqual(Object.fromEntries(FEATURE_INTROS.map((i) => [i.id, i.recommended])));
  });

  it("leave self-learning out while voice messages are switched off beside it", () => {
    const off = answersToSave([VOICE, LEARN], { [VOICE.id]: "off", [LEARN.id]: "on" });
    expect(off.answers).toEqual({ [VOICE.id]: "off" });
    expect([...off.blocked]).toEqual([LEARN.id]);
    const on = answersToSave([VOICE, LEARN], { [VOICE.id]: "on", [LEARN.id]: "on" });
    expect(on.answers).toEqual({ [VOICE.id]: "on", [LEARN.id]: "on" });
    expect(on.blocked.size).toBe(0);
    // Voice messages already on (not on the screen): self-learning is answered as it stands.
    expect(answersToSave([LEARN], { [LEARN.id]: "off" }).answers).toEqual({ [LEARN.id]: "off" });
  });

  it("leave voice replies out too while voice messages are switched off: there is nothing to answer", () => {
    const REPLIES = FEATURE_INTROS.find((i) => i.setting === "voice_replies")!;
    const off = answersToSave([VOICE, LEARN, REPLIES], { [VOICE.id]: "off", [LEARN.id]: "on", [REPLIES.id]: "on" });
    expect(off.answers).toEqual({ [VOICE.id]: "off" });
    expect([...off.blocked].sort()).toEqual([LEARN.id, REPLIES.id].sort());
    const on = answersToSave([VOICE, REPLIES], { [VOICE.id]: "on", [REPLIES.id]: "on" });
    expect(on.answers).toEqual({ [VOICE.id]: "on", [REPLIES.id]: "on" });
  });
});
