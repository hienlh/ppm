/**
 * The locks that keep PPM to one instance per database (`process-lock.ts` says how they hold).
 *
 * - **start** (`start.<db>.lock`): held by whatever is starting PPM — `ppm start`, `ppm restart`
 *   recovering a dead supervisor, and the Windows watchdog run (`__ensure_supervisor__`), which
 *   takes it before it even reads `status.json`. A second starter finds it held and stops.
 *   On 09/12/2026 two watchdog runs 12 s apart both decided PPM was down and both started it.
 * - **supervisor** (`supervisor.<db>.lock`): held by the supervisor for its whole life, taken
 *   before it touches `status.json` or spawns anything. A supervisor that cannot take it exits,
 *   so even a start that bypasses the start lock (a service manager, a stray `__supervise__`)
 *   cannot put a second tree on the database. Self-replace hands it over: the old supervisor
 *   lets go right before it spawns the new one, which waits up to {@link SUPERVISOR_LOCK_WAIT_MS}.
 *
 * Both are per database file, so a `ppm.dev.db` instance never blocks a `ppm.db` one.
 */
import { join } from "node:path";
import { getPpmDir } from "./ppm-dir.ts";
import { holdProcessLock, heldHere, tryHoldProcessLock, type HoldResult, type ProcessLock } from "./process-lock.ts";

/** How long a new supervisor waits for the lock: a self-replace hands it over within this. */
export const SUPERVISOR_LOCK_WAIT_MS = 5_000;

/** The database file a profile uses (`db.service.ts` `getDbPath`): `ppm.db`, or `ppm.<profile>.db`. */
export function dbFileForProfile(profile?: string | null): string {
  return profile ? `ppm.${profile}.db` : "ppm.db";
}

export function startLockPath(dbFile: string, dir: string = getPpmDir()): string {
  return join(dir, `start.${dbFile}.lock`);
}

export function supervisorLockPath(dbFile: string, dir: string = getPpmDir()): string {
  return join(dir, `supervisor.${dbFile}.lock`);
}

/**
 * Takes the start lock, or finds this process already holding it (the watchdog took it, then
 * called `startServer`). Held until the process exits.
 */
export function holdStartLock(dbFile: string, dir?: string): HoldResult {
  const path = startLockPath(dbFile, dir);
  const mine = heldHere(path);
  return mine ? { status: "held", lock: mine } : tryHoldProcessLock(path);
}

let supervisorLock: ProcessLock | null = null;
let supervisorDbFile: string | null = null;

/** Takes the supervisor lock for this process's life, waiting `waitMs` for a handover. */
export async function claimSupervisorInstance(dbFile: string, waitMs = SUPERVISOR_LOCK_WAIT_MS, dir?: string): Promise<HoldResult> {
  const r = await holdProcessLock(supervisorLockPath(dbFile, dir), waitMs);
  if (r.status === "held") { supervisorLock = r.lock; supervisorDbFile = dbFile; }
  return r;
}

/** Self-replace: lets go right before the replacement is spawned, so it can take the lock. */
export function handOffSupervisorInstance(): void {
  supervisorLock?.release();
  supervisorLock = null;
}

/** Image names a live supervisor runs under: Bun from source, the compiled `ppm` binary. */
const SUPERVISOR_IMAGES = new Set(["bun", "ppm"]);

/**
 * The supervisor holding `dbFile`'s lock, when it is a live process under a supervisor's image —
 * the one `ppm stop --kill` must also stop when status.json names another (or none). Null when
 * nobody holds the lock, the holder is this process, or its pid cannot be confirmed (a pid file
 * left by an earlier holder must never get an unrelated process killed).
 */
export async function supervisorLockHolder(dbFile: string, dir?: string): Promise<number | null> {
  const { processLockHeld } = await import("./process-lock.ts");
  const h = processLockHeld(supervisorLockPath(dbFile, dir));
  if (!h.held || !h.holderPid || h.holderPid === process.pid) return null;
  try { process.kill(h.holderPid, 0); } catch { return null; }
  const { readProcessList } = await import("./process-tree-memory.ts");
  const p = (await readProcessList(h.holderPid))?.find((x) => x.pid === h.holderPid);
  return p && SUPERVISOR_IMAGES.has(p.name) ? h.holderPid : null;
}

/**
 * Self-replace failed and this supervisor carries on: it takes the lock back, waiting for the
 * replacement it just killed to let go of it. Null when it never let go.
 */
export async function reclaimSupervisorInstance(waitMs = SUPERVISOR_LOCK_WAIT_MS, dir?: string): Promise<HoldResult | null> {
  if (supervisorLock || !supervisorDbFile) return null;
  const r = await holdProcessLock(supervisorLockPath(supervisorDbFile, dir), waitMs);
  if (r.status === "held") supervisorLock = r.lock;
  return r;
}
