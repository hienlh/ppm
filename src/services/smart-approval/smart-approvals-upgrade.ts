import { configService } from "../config.service.ts";
import { getDb } from "../db.service.ts";
import { rememberedApprovals } from "../remembered-approvals/remembered-approvals.service.ts";
import { createLogger } from "../logger.ts";

const log = createLogger("smart-approval");

/**
 * What answering "Turn on" to the Smart approvals question does on an install that existed before
 * it (decisions.md: "ask once"): every chat in Ask moves to Smart, Smart becomes every provider's
 * default for new chats, and remembered approvals ("Allow & remember") are switched on. A chat a
 * tab has open is told, so the tab's next message does not send its old mode back. PPM Assistant
 * chats are left alone: their own setting decides, not a chat mode.
 *
 * "Turn off" records the answer and changes nothing. Hard limits apply either way.
 */
export async function applySmartApprovalsUpgrade(): Promise<{ movedChats: number }> {
  const ids = (getDb().query(
    "SELECT session_id FROM session_metadata WHERE permission_mode = 'default' AND COALESCE(assistant, 0) = 0",
  ).all() as Array<{ session_id: string }>).map((r) => r.session_id);
  const { applyChatPermissionMode } = await import("../../server/ws/chat.ts");
  for (const id of ids) {
    try {
      await applyChatPermissionMode(id, "acceptEdits");
    } catch (e) {
      log.warn(`session=${id} could not be moved to Smart: ${(e as Error).message}`);
    }
  }
  const ai = configService.get("ai");
  const providers = Object.fromEntries(Object.entries(ai.providers).map(([id, p]) => [id, { ...p, permission_mode: "acceptEdits" as const }]));
  configService.set("ai", { ...ai, providers });
  rememberedApprovals.setEnabled(true);
  configService.set("smart_approvals", { enabled: true });
  log.info(`Smart approvals turned on: ${ids.length} chat(s) moved from Ask to Smart, Smart is every provider's default`);
  return { movedChats: ids.length };
}
