/**
 * Which chat a schedule's "Open chat" opens, and where in which chat one of its runs is. Pure, so
 * the Schedules window, its tests and anything else that links to a schedule's chat agree.
 */
import type { ScheduleRun, ScheduleView } from "../../../types/scheduler";

/** Why that chat is the schedule's: the words differ, the opening does not. */
export type ScheduleChatRole = "reminder" | "owner" | "runs";

export interface ScheduleChat {
  sessionId: string;
  role: ScheduleChatRole;
  /** The chat's provider, which for an owner is its own and not necessarily the schedule's. */
  providerId: string;
  /** A PPM Assistant chat: it opens in the Assistant, never in the schedule's project. */
  assistant: boolean;
}

/**
 * The chat a schedule belongs to: the chat a reminder sends into, else the chat that owns a script
 * or prompt schedule ("Owned by chat"), else the one chat a prompt schedule runs its turns in. A
 * script with no owner has none: its ticks are a process, not a chat.
 */
export function scheduleChatOf(
  s: Pick<ScheduleView, "kind" | "provider_id" | "target_session_id" | "created_by_session_id" | "session_id" | "owner_provider_id" | "owner_is_assistant">,
): ScheduleChat | null {
  // A reminder is saved with its chat's provider, and a prompt schedule's runs chat is its own.
  const own = (sessionId: string, role: ScheduleChatRole): ScheduleChat => ({ sessionId, role, providerId: s.provider_id, assistant: false });
  if (s.kind === "session") return s.target_session_id ? own(s.target_session_id, "reminder") : null;
  if (s.created_by_session_id) {
    return {
      sessionId: s.created_by_session_id, role: "owner",
      providerId: s.owner_provider_id ?? s.provider_id, assistant: s.owner_is_assistant === true,
    };
  }
  if (s.kind === "prompt" && s.session_id) return own(s.session_id, "runs");
  return null;
}

export interface RunChatTarget {
  sessionId: string;
  /** The run's own turn in that chat; absent for a run older than turn ids were kept. */
  turnId?: string;
}

/**
 * Where a run happened: its chat and, when it was recorded, its turn there. `session_id` is the
 * chat the run's turn went into; `rotated_to_session_id` is the fresh chat that replaced it once
 * the context filled, which holds none of this run, so it is never the place to open. A script
 * tick has no chat and a skipped tick never reached it, so neither has anywhere to open.
 */
export function runChatTarget(run: Pick<ScheduleRun, "session_id" | "turn_id" | "status">): RunChatTarget | null {
  // A skipped tick is recorded with the schedule's chat but never sent anything into it.
  if (!run.session_id || run.status === "skipped") return null;
  return run.turn_id ? { sessionId: run.session_id, turnId: run.turn_id } : { sessionId: run.session_id };
}
