/**
 * A lock one process holds for as long as it runs, released by the OS the moment it exits — a
 * crash, `taskkill /F` and SIGKILL included. It is a SQLite file held under `BEGIN EXCLUSIVE`:
 * SQLite takes the OS file lock (`LockFileEx` on Windows, `fcntl` elsewhere), which belongs to
 * the process and dies with it.
 *
 * Why not a pid file: `.start-lock` was one, and on 09/12/2026 two `ppm start`s racing after a
 * reboot both took it. A pid file cannot tell "empty because the other side has not written its
 * pid yet" or "names a pid that died at the reboot" from "free", so both sides overwrote it, and
 * PPM ran twice on one database for six minutes (every Telegram message answered twice).
 *
 * A second connection to the same file is refused even inside the process that holds it, so two
 * holders in one process exclude each other too. `heldHere` exists for the one caller that must
 * re-enter its own lock (the watchdog takes the start lock, then calls `startServer`, which asks
 * for it again).
 *
 * Nothing is ever written to the file: an exclusive lock on an empty database creates no journal,
 * so a full disk does not stop a lock from being taken once the file exists.
 */
import { Database } from "bun:sqlite";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

export type HoldResult =
  | { status: "held"; lock: ProcessLock }
  /** Another holder has it; `holderPid` is what it wrote beside the file, when readable. */
  | { status: "busy"; holderPid: number | null }
  /** The file could not be opened or locked for another reason (no such folder, no permission). */
  | { status: "error"; message: string };

export interface ProcessLock {
  readonly path: string;
  release(): void;
}

/** Locks this process holds, by path. Also what keeps each Database from being collected. */
const held = new Map<string, { db: Database; lock: ProcessLock }>();

const pidFileOf = (path: string) => `${path}.pid`;

function isBusy(e: unknown): boolean {
  const code = (e as { code?: string })?.code ?? "";
  const msg = (e as Error)?.message ?? "";
  return code.startsWith("SQLITE_BUSY") || code.startsWith("SQLITE_LOCKED") || /database is locked|busy/i.test(msg);
}

function readHolderPid(path: string): number | null {
  try {
    const pid = parseInt(readFileSync(pidFileOf(path), "utf-8").trim(), 10);
    return Number.isSafeInteger(pid) && pid > 0 ? pid : null;
  } catch { return null; }
}

/** Takes the lock at `path` without waiting. */
export function tryHoldProcessLock(path: string): HoldResult {
  const file = resolve(path);
  if (held.has(file)) return { status: "busy", holderPid: process.pid };
  let db: Database | null = null;
  try {
    // Create the folder only when it is missing: mkdir on an existing read-only folder throws
    // EEXIST on Windows (Bun), which would read as "cannot lock".
    const dir = dirname(file);
    if (!existsSync(dir)) mkdirSync(dir, { recursive: true });
    db = new Database(file, { create: true });
    db.exec("PRAGMA busy_timeout = 0");
    db.exec("BEGIN EXCLUSIVE");
  } catch (e) {
    try { db?.close(); } catch { /* not open */ }
    if (isBusy(e)) return { status: "busy", holderPid: readHolderPid(file) };
    return { status: "error", message: (e as Error).message };
  }
  // Only for the message a refused process prints; the lock itself never reads it.
  try { writeFileSync(pidFileOf(file), String(process.pid)); } catch { /* informational */ }
  const opened = db;
  const lock: ProcessLock = {
    path: file,
    release() {
      if (held.get(file)?.lock !== lock) return;
      held.delete(file);
      try { opened.exec("ROLLBACK"); } catch { /* closing ends it anyway */ }
      try { opened.close(); } catch { /* already closed */ }
    },
  };
  held.set(file, { db: opened, lock });
  return { status: "held", lock };
}

/** Takes the lock, retrying until `waitMs` has passed. */
export async function holdProcessLock(path: string, waitMs: number, stepMs = 200): Promise<HoldResult> {
  const until = Date.now() + waitMs;
  for (;;) {
    const r = tryHoldProcessLock(path);
    if (r.status !== "busy" || Date.now() >= until) return r;
    await Bun.sleep(Math.min(stepMs, Math.max(0, until - Date.now())));
  }
}

/** The lock at `path` if this process holds it. */
export function heldHere(path: string): ProcessLock | null {
  return held.get(resolve(path))?.lock ?? null;
}

/**
 * Whether some process holds the lock now (this one included). Probing takes the lock for an
 * instant, so a holder that is just starting may see it busy once: every holder that can race a
 * probe (the supervisor) retries for a few seconds.
 */
export function processLockHeld(path: string): { held: boolean; holderPid: number | null } {
  const file = resolve(path);
  if (held.has(file)) return { held: true, holderPid: process.pid };
  const r = tryHoldProcessLock(file);
  if (r.status === "held") { r.lock.release(); return { held: false, holderPid: null }; }
  if (r.status === "busy") return { held: true, holderPid: r.holderPid };
  return { held: false, holderPid: null };
}
