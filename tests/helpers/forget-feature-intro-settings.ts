/**
 * Puts every setting a "PPM has new features" entry stands for back to "never chosen", in memory.
 * A new install's settle writes all of them (its recommended answers), and they would otherwise
 * stay chosen for the next test file in the same process, which then sees its features settled
 * "in Settings" before they are asked. Call it before and after any test that settles a new install.
 */
import { configService } from "../../src/services/config.service.ts";
import { getDb } from "../../src/services/db.service.ts";
import type { FeatureIntroSetting } from "../../src/shared/feature-intros.ts";

/**
 * Makes the test database look like an install where no chat was ever recorded: every
 * `session_metadata` row and the durable `first_chat` milestone gone. Deleting the rows alone is
 * no longer enough, since deleting every chat is exactly what the milestone must survive.
 */
export function forgetEveryChat(): void {
  getDb().run("DELETE FROM session_metadata");
  getDb().run("DELETE FROM install_milestones");
}

type Bag = Record<string, unknown>;

export function forgetFeatureIntroSettings(): void {
  const config = (configService as unknown as { config: Bag }).config;
  // Emptied rather than deleted: a later file saves and restores these keys, and restoring an
  // absent one writes `undefined`, which the config table refuses.
  const empty = (key: string) => () => { config[key] = {}; };
  const strip = (key: string, fields: string[]) => () => {
    const value = config[key];
    if (!value || typeof value !== "object") return;
    const next = { ...(value as Bag) };
    for (const field of fields) delete next[field];
    config[key] = next;
  };
  // One entry per setting an introduction can stand for, so a new one that is not forgotten here
  // is a type error rather than a test that passes alone and fails after a settle in the same file.
  const forget: Record<FeatureIntroSetting, () => void> = {
    assistant_permission_mode: strip("assistant", ["permission_mode"]),
    assistant_settings_tools: strip("assistant", ["settings_tools"]),
    voice_messages: strip("voice_message", ["enabled"]),
    voice_self_learning: strip("voice_message", ["self_learning"]),
    voice_replies: strip("voice_reply", ["enabled"]),
    telegram_card_desk: strip("clawbot", ["card_desk"]),
    remembered_approvals: empty("remembered_approvals"),
    smart_approvals: empty("smart_approvals"),
    web_browser: empty("web_browser"),
    agent_org: empty("agent_org"),
    next_message_suggestions: () => {
      const ai = config.ai as Bag | undefined;
      const suggestions = ai?.next_message_suggestions as Bag | undefined;
      if (!ai || !suggestions) return;
      const { enabled: _drop, ...rest } = suggestions;
      config.ai = { ...ai, next_message_suggestions: rest };
    },
  };
  for (const step of Object.values(forget)) step();
  strip("ai", ["ppm_tools"])();
}
