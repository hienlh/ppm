/**
 * Puts every setting a "PPM has new features" entry stands for back to "never chosen", in memory.
 * A new install's settle writes all of them (its recommended answers), and they would otherwise
 * stay chosen for the next test file in the same process, which then sees its features settled
 * "in Settings" before they are asked. Call it before and after any test that settles a new install.
 */
import { configService } from "../../src/services/config.service.ts";
import { getDb } from "../../src/services/db.service.ts";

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
  for (const key of ["remembered_approvals", "smart_approvals", "web_browser", "agent_org"]) config[key] = {};
  const strip = (key: string, fields: string[]) => {
    const value = config[key];
    if (!value || typeof value !== "object") return;
    const next = { ...(value as Bag) };
    for (const field of fields) delete next[field];
    config[key] = next;
  };
  strip("assistant", ["permission_mode", "settings_tools"]);
  strip("voice_message", ["enabled", "self_learning"]);
  strip("voice_reply", ["enabled"]);
  strip("clawbot", ["card_desk"]);
  strip("ai", ["ppm_tools"]);
}
