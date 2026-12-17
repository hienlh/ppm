/**
 * PPM's own wakes of quiet chats (ppm/371), as Settings → AI Provider shows them. The server reads the same keys
 * (`ppm-server/src/tasks/child_alerts/wake_settings.rs`):
 * - `ai.stall_wake_minutes`: a chat on duty (its task In progress, or it said it would carry on) that went quiet with
 *   nothing to wake it is woken after this many minutes; 2 wakes in a row at most, then its owner is told.
 * - `ai.wait_chain_wake_minutes`: a chat that leaves another chat waiting for its answer is woken once after this
 *   many minutes, and the waiting chat's manager is told.
 * Whole minutes from 0 (off) to {@link MAX_CHAT_WAKE_MINUTES}; anything else reads as the default.
 */
export const DEFAULT_STALL_WAKE_MINUTES = 10;
export const DEFAULT_WAIT_CHAIN_WAKE_MINUTES = 15;
export const MAX_CHAT_WAKE_MINUTES = 24 * 60;

export interface ChatWakeConfig {
  stall_wake_minutes?: number;
  wait_chain_wake_minutes?: number;
}

export interface ChatWakeSettings {
  stallWakeMinutes: number;
  waitChainWakeMinutes: number;
}

export const isValidChatWakeMinutes = (v: unknown): v is number =>
  typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= MAX_CHAT_WAKE_MINUTES;

/** The settings in force: anything missing or invalid falls back to its default. */
export function chatWakeSettings(ai: ChatWakeConfig | undefined): ChatWakeSettings {
  return {
    stallWakeMinutes: isValidChatWakeMinutes(ai?.stall_wake_minutes) ? ai!.stall_wake_minutes! : DEFAULT_STALL_WAKE_MINUTES,
    waitChainWakeMinutes: isValidChatWakeMinutes(ai?.wait_chain_wake_minutes)
      ? ai!.wait_chain_wake_minutes!
      : DEFAULT_WAIT_CHAIN_WAKE_MINUTES,
  };
}
