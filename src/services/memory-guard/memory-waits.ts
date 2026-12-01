import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { createLogger } from "../logger.ts";

const log = createLogger("memory-wait");

/**
 * The chats waiting for free memory (`memory_wait`), and when to wake each.
 *
 * A wait is one per chat (asking again replaces it). On every memory reading the guard asks
 * `takeWakes`: a wait whose amount is free is woken — the oldest first, and one per
 * {@link WAKE_SPACING_MS}, because the chat woken first usually starts a heavy job that takes the
 * memory the next one was waiting for, and the heavy-command gate runs one at a time anyway. A wait
 * that outlives its deadline is woken too, saying memory never came back, so no chat is left
 * waiting for good.
 *
 * Kept on disk (`file`, one per database) because a server restart is often exactly when memory
 * comes back, and a wait held only in memory would then be lost with nobody to wake the chat.
 */

export interface MemoryWait {
  sessionId: string;
  projectName: string;
  providerId: string;
  /** Wake the chat once free commit is at least this, in GB. */
  freeGB: number;
  /** What the chat said it will do once woken, handed back to it in the wake message. */
  note?: string;
  since: number;
  expiresAt: number;
}

export interface WakeDecision {
  wait: MemoryWait;
  why: "free" | "expired";
}

/** Between two wakes for free memory, at least this long. */
export const WAKE_SPACING_MS = 3 * 60_000;
/** A chat woken this recently is not released for memory: its message is on the way. */
export const WOKEN_GRACE_MS = 2 * 60_000;

/** Pure: which waits to wake on this reading. `freeMB` null when commit could not be read. */
export function pickWakes(waits: readonly MemoryWait[], freeMB: number | null, now: number, lastFreeWakeAt: number): WakeDecision[] {
  const out: WakeDecision[] = waits.filter((w) => now >= w.expiresAt).map((wait) => ({ wait, why: "expired" as const }));
  if (freeMB === null || now - lastFreeWakeAt < WAKE_SPACING_MS) return out;
  const ready = waits.filter((w) => now < w.expiresAt && freeMB >= w.freeGB * 1024).sort((a, b) => a.since - b.since);
  if (ready[0]) out.push({ wait: ready[0], why: "free" });
  return out;
}

const gb = (mb: number) => (mb / 1024).toFixed(1);

/** The message a woken chat gets, as from PPM. */
export function memoryWakeMessage(d: WakeDecision, freeMB: number | null): string {
  const asked = `you asked PPM (memory_wait) to wake you at ${d.wait.freeGB} GB free`;
  const free = freeMB === null ? "" : ` (${gb(freeMB)} GB free now)`;
  const note = d.wait.note ? `\nYour note: ${d.wait.note}` : "";
  if (d.why === "free") {
    return `[PPM] Memory is back: ${asked}${free}. Go on with what you were waiting to run. `
      + `Heavy jobs still run one at a time on this machine, so if PPM holds yours again, call memory_wait again and end your turn.${note}`;
  }
  return `[PPM] Your memory wait ran out: ${asked}, and it did not get there before the deadline${free}. `
    + `Decide whether to run with less (fewer workers, a smaller heap), wait again with memory_wait, or tell whoever asked for the job.${note}`;
}

export interface MemoryWaitsDeps {
  /** The file waits are kept in; null keeps them in memory only (tests). */
  file: () => string | null;
  now: () => number;
}

export class MemoryWaits {
  private waits = new Map<string, MemoryWait>();
  private wokenAt = new Map<string, number>();
  private lastFreeWakeAt = 0;
  private loaded = false;

  constructor(private readonly deps: MemoryWaitsDeps) {}

  set(wait: MemoryWait): void {
    this.load();
    this.waits.set(wait.sessionId, wait);
    this.save();
  }

  clear(sessionId: string): boolean {
    this.load();
    const had = this.waits.delete(sessionId);
    if (had) this.save();
    return had;
  }

  get(sessionId: string): MemoryWait | undefined {
    this.load();
    return this.waits.get(sessionId);
  }

  list(): MemoryWait[] {
    this.load();
    return [...this.waits.values()];
  }

  isWaiting(sessionId: string): boolean {
    this.load();
    return this.waits.has(sessionId);
  }

  /** Woken in the last {@link WOKEN_GRACE_MS}: its wake message may not have started its turn yet. */
  recentlyWoken(sessionId: string): boolean {
    const at = this.wokenAt.get(sessionId);
    return at !== undefined && this.deps.now() - at < WOKEN_GRACE_MS;
  }

  /** The waits to wake now, taken off the list. */
  takeWakes(freeMB: number | null): WakeDecision[] {
    this.load();
    const now = this.deps.now();
    for (const [id, at] of this.wokenAt) if (now - at >= WOKEN_GRACE_MS) this.wokenAt.delete(id);
    const picks = pickWakes([...this.waits.values()], freeMB, now, this.lastFreeWakeAt);
    if (picks.length === 0) return picks;
    for (const p of picks) {
      this.waits.delete(p.wait.sessionId);
      this.wokenAt.set(p.wait.sessionId, now);
      if (p.why === "free") this.lastFreeWakeAt = now;
    }
    this.save();
    return picks;
  }

  private load(): void {
    if (this.loaded) return;
    this.loaded = true;
    const file = this.deps.file();
    if (!file || !existsSync(file)) return;
    try {
      const raw = JSON.parse(readFileSync(file, "utf-8")) as unknown;
      if (!Array.isArray(raw)) return;
      for (const w of raw) if (isWait(w)) this.waits.set(w.sessionId, w);
    } catch (e) {
      log.warn(`could not read the memory waits: ${(e as Error).message}`);
    }
  }

  private save(): void {
    const file = this.deps.file();
    if (!file) return;
    try {
      mkdirSync(dirname(file), { recursive: true });
      const tmp = `${file}.tmp`;
      writeFileSync(tmp, JSON.stringify([...this.waits.values()]), { mode: 0o600 });
      renameSync(tmp, file);
    } catch (e) {
      log.warn(`could not save the memory waits: ${(e as Error).message}`);
    }
  }
}

function isWait(v: unknown): v is MemoryWait {
  if (!v || typeof v !== "object") return false;
  const w = v as Record<string, unknown>;
  return typeof w.sessionId === "string" && typeof w.projectName === "string" && typeof w.providerId === "string"
    && typeof w.freeGB === "number" && typeof w.since === "number" && typeof w.expiresAt === "number"
    && (w.note === undefined || typeof w.note === "string");
}

let live: MemoryWaits | null = null;

/** The server's waits, in `<ppm dir>/memory-waits.json` (`memory-waits.<profile>.json` for a profile database). */
export async function liveMemoryWaits(): Promise<MemoryWaits> {
  if (live) return live;
  const { getPpmDir } = await import("../ppm-dir.ts");
  const { getDbPath } = await import("../db.service.ts");
  const { basename, join } = await import("node:path");
  live = new MemoryWaits({
    file: () => {
      const db = basename(getDbPath()).replace(/\.db$/, "");
      const profile = db === "ppm" ? "" : db.replace(/^ppm\./, "");
      return join(getPpmDir(), profile ? `memory-waits.${profile}.json` : "memory-waits.json");
    },
    now: () => Date.now(),
  });
  return live;
}

/** The live waits if already loaded, for synchronous callers (the release pass); null before. */
export const loadedMemoryWaits = (): MemoryWaits | null => live;
