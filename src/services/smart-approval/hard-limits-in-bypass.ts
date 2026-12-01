import { configService } from "../config.service.ts";
import { createLogger } from "../logger.ts";

const log = createLogger("smart-approval");

/**
 * Whether the always-ask limits (a message to people, production, a hard-to-undo delete, money,
 * secrets, permissions) also ask in Bypass. Off unless the user turned it on in Settings → Approvals:
 * Bypass then runs every tool with no card, as it did before Smart approvals. On, a Bypass call that
 * hits a limit asks (Allow & remember may still approve it), as in every other mode.
 *
 * Read when a chat's subprocess starts (Claude's Bypass hook is installed only while it is on; a
 * Codex chat in Bypass asks codex for nothing while it is off) and again on every call, so turning
 * it off takes effect at once and turning it on from a chat's next start.
 */
export function hardLimitsInBypass(): boolean {
  try {
    return configService.get("hard_limits_in_bypass") === true;
  } catch {
    // Unreadable settings: Bypass as the user chose it, with no card.
    return false;
  }
}

export function setHardLimitsInBypass(on: boolean): void {
  configService.set("hard_limits_in_bypass", on);
  log.info(`always-ask limits in Bypass turned ${on ? "on" : "off"}`);
}
