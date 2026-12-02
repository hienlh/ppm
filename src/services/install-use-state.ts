/**
 * Whether this install is new, for the "PPM has new features" settle (`feature-intros.service.ts`).
 * Being wrong in one direction turns features on that the user was promised would stay off until
 * they chose, so every doubt answers "not new":
 *
 * - A chat was ever recorded: a row in `session_metadata`, or the durable `first_chat` milestone
 *   that deleting chats leaves behind (`install-milestones-schema.ts`).
 * - The install was already asked about features, or decided one: any entry in the
 *   `feature_intros` record (a skip, an answer, a Settings visit), or any switch set in
 *   `ai.ppm_tools`.
 * - Either read failed (a locked or half-migrated database): "unknown", which the settle treats as
 *   "do nothing".
 */
import { configService } from "./config.service.ts";
import { getDb } from "./db.service.ts";
import { createLogger } from "./logger.ts";
import { FIRST_CHAT_MILESTONE } from "./install-milestones-schema.ts";

const log = createLogger("feature-intros");

export type ChatHistory = "never" | "chatted" | "unknown";

/** Whether a chat was ever recorded on this install; "unknown" when the database cannot say. */
export function chatHistory(): ChatHistory {
  try {
    const row = getDb().query(
      `SELECT EXISTS (SELECT 1 FROM session_metadata) OR EXISTS (SELECT 1 FROM install_milestones WHERE name = ?) AS chatted`,
    ).get(FIRST_CHAT_MILESTONE) as { chatted: number } | null;
    return row?.chatted ? "chatted" : "never";
  } catch (e) {
    log.warn(`Could not read whether this install ever had a chat: ${(e as Error).message}`);
    return "unknown";
  }
}

/** Anything showing the install was already asked about a feature, or decided one itself. */
export function alreadyAskedAboutFeatures(): boolean {
  const record = configService.get("feature_intros") as unknown;
  if (record && typeof record === "object" && !Array.isArray(record) && Object.keys(record).length > 0) return true;
  const switches = configService.get("ai").ppm_tools;
  return !!switches && Object.keys(switches).length > 0;
}

export type InstallUse = "new" | "in-use" | "unknown";

/** "new" only when no chat was ever recorded and nothing about features was ever asked or set. */
export function installUse(): InstallUse {
  const chats = chatHistory();
  if (chats === "unknown") return "unknown";
  if (chats === "chatted" || alreadyAskedAboutFeatures()) return "in-use";
  return "new";
}
