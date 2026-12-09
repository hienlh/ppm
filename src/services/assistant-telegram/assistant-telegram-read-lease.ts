/**
 * The right to read one Telegram bot's updates, held by one process on this machine at a time
 * (`assistant-telegram-poller.ts` says why). It is a process lock (`process-lock.ts`) keyed by the
 * bot's id, not by database: two PPMs on `ppm.db` and `ppm.dev.db` reading the same bot would
 * answer every message twice just the same. Released when the bridge stops, and by the OS when
 * the process dies, so the next reader takes over within one retry.
 */
import { join } from "node:path";
import { getPpmDir } from "../ppm-dir.ts";
import { tryHoldProcessLock, type ProcessLock } from "../process-lock.ts";
import type { PollLease } from "./assistant-telegram-poller.ts";

export function telegramLeasePath(botId: string, dir: string = getPpmDir()): string {
  return join(dir, `telegram-bot-${botId.replace(/[^0-9]/g, "")}.lock`);
}

export function telegramReadLease(botId: string, dir?: string): PollLease {
  const path = telegramLeasePath(botId, dir);
  let lock: ProcessLock | null = null;
  let holderPid: number | null = null;
  return {
    hold() {
      if (lock) return true;
      const r = tryHoldProcessLock(path);
      if (r.status === "held") { lock = r.lock; holderPid = null; return true; }
      if (r.status === "busy") { holderPid = r.holderPid; return false; }
      // Cannot lock at all (no permission, odd folder): read as before rather than never.
      return true;
    },
    release() {
      lock?.release();
      lock = null;
    },
    holder: () => holderPid,
  };
}
