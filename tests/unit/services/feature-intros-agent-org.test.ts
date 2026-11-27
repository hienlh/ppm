/**
 * The agent org chart is asked about once, as one setting (`agent_org.enabled`), and is off until
 * the user turns it on: the tour's answer writes it, and a choice already made settles it.
 */
import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import "../../test-setup.ts";
import { configService } from "../../../src/services/config.service.ts";
import { answerFeatureIntro, featureIntrosView, readFeatureIntroStates, settleFeaturesDecidedInSettings } from "../../../src/services/feature-intros.service.ts";
import { isOrgEnabled, orgEnabledChoice } from "../../../src/services/org/org-settings.ts";
import { FEATURE_INTROS } from "../../../src/shared/feature-intros.ts";
import { configKeyTier } from "../../../src/services/config-write-guard.ts";

const ID = "agent-org-2026-11";
let saved: unknown;

beforeEach(() => {
  saved = configService.get("agent_org");
  configService.set("feature_intros", Object.fromEntries(FEATURE_INTROS.filter((i) => i.id !== ID).map((i) => [i.id, { answer: "off" as const, skips: 0, via: "tour" as const }])));
  configService.set("agent_org", {});
});
afterEach(() => configService.set("agent_org", (saved ?? {}) as never));

describe("agent org introduction", () => {
  it("is off and undecided until asked, and stands for the one setting", () => {
    const intro = FEATURE_INTROS.find((i) => i.id === ID)!;
    expect(intro.setting).toBe("agent_org");
    expect(intro.tools).toEqual([]);
    expect(isOrgEnabled()).toBe(false);
    expect(orgEnabledChoice()).toBeUndefined();
    expect(featureIntrosView().pending.map((i) => i.id)).toEqual([ID]);
  });

  it("Turn on / Turn off writes agent_org.enabled", () => {
    answerFeatureIntro(ID, "on");
    expect(isOrgEnabled()).toBe(true);
    expect(featureIntrosView().pending).toEqual([]);
  });

  it("Turn off records the choice, so the chart stays off and is not asked again", () => {
    answerFeatureIntro(ID, "off");
    expect(isOrgEnabled()).toBe(false);
    expect(orgEnabledChoice()).toBe(false);
    expect(featureIntrosView().pending).toEqual([]);
  });

  it("a choice already made settles the question without asking", () => {
    configService.set("agent_org", { enabled: false });
    expect(settleFeaturesDecidedInSettings()).toBe(true);
    expect(readFeatureIntroStates()[ID]).toMatchObject({ answer: "off", via: "settings" });
    expect(featureIntrosView().pending).toEqual([]);
  });

  it("cannot be switched on by a generic config write", () => {
    expect(configKeyTier("agent_org.enabled")).toBe("dedicated");
  });
});
