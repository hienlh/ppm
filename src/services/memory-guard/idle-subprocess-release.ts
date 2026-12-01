/**
 * Which chats' subprocesses to release. Pure: the chat registry hands in the quiet ones.
 *
 * A chat's Claude CLI is ~700 MB on its own and about 1.2 GB with its MCP servers, and PPM used to
 * keep it for as long as any tab showed the chat: on 20/11/2026, 18–19 of them held 12.7–13.6 GB
 * when the machine ran out of memory. Reasons to let one go, all only between turns, with no card
 * waiting and no background work (the caller's filter):
 * - `memory_wait`: the chat asked PPM to wake it once memory comes back (`memory_wait`) and ended
 *   its turn. It has nothing to keep warm, so its CLI goes on the next reading, whatever the
 *   pressure: holding ~1.2 GB while waiting for memory is the very thing it waits on.
 * - `idle`: nothing has happened in the chat for the configured minutes
 *   (`DEFAULT_IDLE_CLI_RELEASE_MINUTES` unless set). The next message starts a new subprocess,
 *   which costs a few seconds.
 * - `memory`: free commit is under the warn threshold. The longest-quiet go first, a few per
 *   reading, and never one whose turn ended moments ago (the user is probably reading it): five
 *   minutes of quiet under the warn threshold, two under the block threshold. Releasing only under
 *   the block threshold made that threshold the floor free memory settled on — on 01/12/2026 it sat
 *   at 10–11 GB for hours while chats idle for 20 minutes kept their CLIs.
 */

export type MemoryPressure = "none" | "warn" | "block";

export interface QuietSession {
  sessionId: string;
  /** When the chat last did anything: its last turn ended, or its last client left. */
  quietSince: number;
  /** The chat is waiting for memory through `memory_wait`. */
  waitingForMemory?: boolean;
}

export interface ReleasePick {
  sessionId: string;
  why: "idle" | "memory" | "memory_wait";
}

/** Released under memory pressure per reading, at most (`memory_wait` releases are not counted). */
export const MAX_MEMORY_RELEASES_PER_TICK = 3;
/** Under the warn threshold, a chat quiet for less than this is not released for memory. */
export const MIN_QUIET_UNDER_WARN_MS = 5 * 60_000;
/** Under the block threshold, a chat quiet for less than this is not released for memory. */
export const MIN_QUIET_UNDER_BLOCK_MS = 2 * 60_000;

export function selectIdleReleases(
  quiet: readonly QuietSession[],
  now: number,
  opts: { idleMinutes: number; pressure: MemoryPressure },
): ReleasePick[] {
  const picks: ReleasePick[] = [];
  const left: QuietSession[] = [];
  for (const q of quiet) {
    if (q.waitingForMemory) picks.push({ sessionId: q.sessionId, why: "memory_wait" });
    else if (opts.idleMinutes > 0 && now - q.quietSince >= opts.idleMinutes * 60_000) picks.push({ sessionId: q.sessionId, why: "idle" });
    else left.push(q);
  }
  if (opts.pressure !== "none") {
    const minQuiet = opts.pressure === "block" ? MIN_QUIET_UNDER_BLOCK_MS : MIN_QUIET_UNDER_WARN_MS;
    const byOldest = left.filter((q) => now - q.quietSince >= minQuiet).sort((a, b) => a.quietSince - b.quietSince);
    for (const q of byOldest.slice(0, MAX_MEMORY_RELEASES_PER_TICK)) picks.push({ sessionId: q.sessionId, why: "memory" });
  }
  return picks;
}
