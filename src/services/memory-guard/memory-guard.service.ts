import { belowFreeGB, memoryGuardSettings, type MemoryGuardSettings } from "../../shared/memory-guard.ts";
import { createLogger } from "../logger.ts";
import { fastestGrowth, type PulseSample } from "../memory-pulse.ts";
import { describeCommit } from "../system-commit.ts";
import { lowMemoryMessage, nextAlertLevel, type AlertLevel } from "./low-memory-alert.ts";
import type { MemoryPressure, ReleasePick } from "./idle-subprocess-release.ts";
import { memoryWakeMessage, type MemoryWaits, type WakeDecision } from "./memory-waits.ts";
import type { ChatControl } from "../chat-control/chat-control.ts";
import type { ChatLifecycle } from "../chat-control/chat-lifecycle.ts";

const log = createLogger("memory-guard");

/**
 * The server's memory guard, run on every reading the watchdog takes (`onServerPulse`): every
 * minute, every 15 s while free commit is under the warn threshold.
 *
 * On each reading it first wakes the chats waiting for memory whose amount is free
 * (`memory-waits.ts`), then releases the subprocesses of chats that have been quiet too long, of
 * chats waiting for memory, and, under the warn threshold, a few more (`idle-subprocess-release.ts`).
 * It tells the user — push, Telegram, ntfy, the "Low memory"
 * notification — when free commit drops under the warn or the block threshold, naming the chat
 * whose processes grew fastest across the last readings and how many MCP server processes run.
 * The heavy-command gate (`heavy-command-gate.ts`) reads the same thresholds.
 */

export interface MemoryGuardDeps {
  settings: () => MemoryGuardSettings;
  release: (opts: { idleMinutes: number; pressure: MemoryPressure }) => ReleasePick[];
  /** The chats waiting for memory; absent where nothing waits (tests of the release alone). */
  waits?: Pick<MemoryWaits, "takeWakes">;
  /** Sends a woken chat its message. Never throws into the guard. */
  wake?: (d: WakeDecision, message: string) => void;
  /** The chat's title and project, for the notification. */
  chatInfo: (sessionId: string) => { title: string | null; project: string | null } | null;
  notify: (n: { title: string; body: string; sessionId: string; project: string }) => void;
}

export class MemoryGuard {
  private level: AlertLevel = 0;
  private readonly recent: PulseSample[] = [];

  constructor(private readonly deps: MemoryGuardDeps) {}

  onPulse(sample: PulseSample): void {
    this.recent.push(sample);
    if (this.recent.length > 4) this.recent.shift();
    const s = this.deps.settings();
    const commit = sample.commit;
    const pressure = pressureOf(commit?.freeMB ?? null, s);
    // Woken before the release pass, so a chat woken now is not released on the same reading.
    try {
      for (const d of this.deps.waits?.takeWakes(commit?.freeMB ?? null) ?? []) {
        this.deps.wake?.(d, memoryWakeMessage(d, commit?.freeMB ?? null));
      }
    } catch (e) {
      log.warn(`waking chats waiting for memory failed: ${(e as Error).message}`);
    }
    let released: ReleasePick[] = [];
    try {
      released = this.deps.release({ idleMinutes: s.idleCliReleaseMinutes, pressure });
    } catch (e) {
      log.warn(`releasing quiet subprocesses failed: ${(e as Error).message}`);
    }
    if (!commit) return;
    const next = nextAlertLevel(this.level, commit.freeMB, s.warnFreeGB, s.blockFreeGB);
    this.level = next.level;
    if (!next.notify || next.level === 0) return;

    const growth = fastestGrowth(this.recent);
    const growthChat = growth?.session ? this.deps.chatInfo(growth.session) : null;
    const { title, body } = lowMemoryMessage({
      freeMB: commit.freeMB, limitMB: commit.limitMB, level: next.level, blockGB: s.blockFreeGB,
      growth, growthChat, mcpServers: sample.mcpServers, released: released.length,
    });
    log.warn(`${title} (${describeCommit(commit)}) — ${body}`);
    this.deps.notify({ title, body, sessionId: growth?.session ?? "", project: growthChat?.project ?? "" });
  }
}

/** How short of memory the machine is: under the block threshold, under the warn threshold, or neither. */
export function pressureOf(freeMB: number | null, s: Pick<MemoryGuardSettings, "warnFreeGB" | "blockFreeGB">): MemoryPressure {
  if (freeMB === null) return "none";
  if (belowFreeGB(freeMB, s.blockFreeGB)) return "block";
  return belowFreeGB(freeMB, s.warnFreeGB) ? "warn" : "none";
}

/**
 * Sends a woken chat its message: `ppm_ui`, PPM's own message in the chat's own mode, which answers
 * no card and waits behind a running turn instead of steering it. Once the chat has it, says so on
 * the lifecycle bus (`woken`), so a wake no turn ever answers is told to its manager. Never throws.
 */
export async function sendMemoryWake(
  control: Pick<ChatControl, "sendUserMessage">, lifecycle: Pick<ChatLifecycle, "emit">, d: WakeDecision, message: string,
): Promise<void> {
  const w = d.wait;
  const sentAt = Date.now();
  try {
    const r = await control.sendUserMessage(w.sessionId, message, { origin: "ppm_ui", projectName: w.projectName, providerId: w.providerId });
    if (!r.ok) {
      log.warn(`session=${w.sessionId} could not be woken (${d.why}): ${r.error}`);
      return;
    }
    log.info(`session=${w.sessionId} woken (${d.why}) after waiting for ${w.freeGB} GB free`);
    lifecycle.emit("woken", {
      sessionId: r.sessionId, kind: "memory",
      detail: d.why === "free" ? `memory came back (${w.freeGB} GB free asked)` : `its memory wait ran out (${w.freeGB} GB free asked)`,
      sentAt,
      ...(r.delivered === "queued" ? { queued: true as const } : {}),
      projectName: w.projectName, providerId: w.providerId,
    });
  } catch (e) {
    log.warn(`session=${w.sessionId} could not be woken (${d.why}): ${(e as Error).message}`);
  }
}

/**
 * Wire the guard to the live server: the watchdog's readings, the chat registry, notifications.
 * `subscribe` replaces the watchdog as the source of readings; only an e2e fixture passes one, to
 * feed the guard commit readings the machine it runs on cannot be made to give.
 */
export async function startMemoryGuard(opts: { subscribe?: (onPulse: (sample: PulseSample) => void) => void } = {}): Promise<void> {
  const { onServerPulse } = await import("../memory-watchdog.ts");
  const { configService } = await import("../config.service.ts");
  const { releaseQuietSubprocesses } = await import("../../server/ws/chat.ts");
  const { getSessionTitle, getSessionProjectName } = await import("../db.service.ts");
  const { notificationService } = await import("../notification.service.ts");
  const { chatControl } = await import("../chat-control/chat-control.ts");
  const { chatLifecycle } = await import("../chat-control/chat-lifecycle.ts");
  const { liveMemoryWaits } = await import("./memory-waits.ts");
  const waits = await liveMemoryWaits();
  const guard = new MemoryGuard({
    settings: () => memoryGuardSettings(configService.get("ai") as never),
    release: (opts) => releaseQuietSubprocesses({ ...opts, waits }),
    waits,
    wake: (d, message) => {
      const control = chatControl();
      if (control) void sendMemoryWake(control, chatLifecycle, d, message);
    },
    chatInfo: (sessionId) => {
      try {
        return { title: getSessionTitle(sessionId), project: getSessionProjectName(sessionId) };
      } catch {
        return null;
      }
    },
    notify: ({ title, body, sessionId, project }) => {
      void notificationService.broadcast("memory", { title, body, sessionId, project }, { ownKey: "memory-low" });
    },
  });
  (opts.subscribe ?? onServerPulse)((sample) => guard.onPulse(sample));
}
