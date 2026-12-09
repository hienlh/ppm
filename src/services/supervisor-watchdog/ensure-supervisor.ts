import { appendFileSync, readFileSync, renameSync, statSync, writeFileSync } from "node:fs";
import { uptime as osUptime } from "node:os";
import { resolve } from "node:path";
import { getPpmDir } from "../ppm-dir.ts";
import { decideEnsure, type EnsureAction, type WatchdogState } from "./ensure-supervisor-decision.ts";
import { commitExhausted, describeCommit, type SystemCommit } from "../system-commit.ts";

/**
 * `ppm __ensure_supervisor__`: one run of PPM's watchdog task (`ensure-supervisor-decision.ts`
 * says what it decides and why). Started hidden by the Windows Task Scheduler at logon and every
 * 2 minutes, so a run that finds PPM up must cost next to nothing: it reads `status.json` and one
 * process list and exits, without opening the database or loading the CLI. Only a run that has
 * to act loads the config, and only a start loads the server's start path.
 *
 * Never kills anything. Starting goes through `startServer`, exactly as `ppm start` does.
 */

const STATE_FILE = "watchdog-state.json";
/** The longest one watchdog run may take (it holds the start lock meanwhile). */
const WATCHDOG_RUN_LIMIT_MS = 5 * 60_000;
/** Image names a live supervisor runs under: Bun from source, the compiled `ppm` binary. */
const SUPERVISOR_IMAGES = new Set(["bun", "ppm"]);

function readJson<T>(file: string): T | null {
  try { return JSON.parse(readFileSync(file, "utf-8").replace(/^﻿/, "")) as T; } catch { return null; }
}

function writeState(dir: string, state: WatchdogState): void {
  try {
    const file = resolve(dir, STATE_FILE);
    const tmp = `${file}.${process.pid}.tmp`;
    writeFileSync(tmp, JSON.stringify(state));
    renameSync(tmp, file);
  } catch { /* the next run starts from what is there */ }
}

function logLine(dir: string, level: "INFO" | "WARN" | "ERROR", msg: string): void {
  try { appendFileSync(resolve(dir, "ppm.log"), `[${new Date().toISOString()}] [${level}] [watchdog] ${msg}\n`); } catch { /* no log */ }
}

/**
 * Whether `pid` is alive, runs under a supervisor's image and is the process the status recorded
 * (`recorded-pid.ts`: it started before the file was last written, so a pid reused since does not
 * pass for PPM). False when it is not; true when the process list is unreadable.
 */
async function supervisorRuns(pid: unknown, statusWrittenAt: number | null): Promise<boolean> {
  if (typeof pid !== "number" || pid <= 0) return false;
  try { process.kill(pid, 0); } catch { return false; }
  const { readProcessList } = await import("../process-tree-memory.ts");
  const list = await readProcessList(pid);
  // Unreadable list: trust liveness rather than start a second supervisor on top of a live one.
  if (!list) return true;
  const p = list.find((x) => x.pid === pid);
  if (!p || !SUPERVISOR_IMAGES.has(p.name)) return false;
  const { isRecordedProcess } = await import("./recorded-pid.ts");
  return isRecordedProcess(true, process.platform === "win32" ? p.startedAt : undefined, statusWrittenAt);
}

export interface EnsureRunOptions {
  /** The PPM folder; the process's own (`getPpmDir`) when omitted. */
  ppmDir?: string;
  /** What starts PPM and what tells the user it gave up. Tests pass ones that refuse. */
  start?: typeof startPpm;
  notifyGaveUp?: typeof notifyGaveUp;
}

export async function runEnsureSupervisor(opts: EnsureRunOptions = {}): Promise<EnsureAction> {
  const dir = opts.ppmDir ?? getPpmDir();
  const statusFile = resolve(dir, "status.json");
  const { dbFileForProfile, holdStartLock, supervisorLockPath } = await import("../ppm-instance-locks.ts");
  const dbFile = dbFileForProfile(profileOf(readJson<Record<string, unknown>>(statusFile), dir));
  // Taken before deciding anything: a run that starts PPM spends ~20 s getting there after a boot,
  // and on 09/12/2026 the next run, finding the old status.json still unanswered, started a second
  // PPM beside it. That run now finds the lock held and leaves the start to the first.
  const startLock = holdStartLock(dbFile, dir);
  if (startLock.status === "busy") return { action: "none", reason: "starting" };
  try {
    return await decideAndAct(opts, dir, statusFile, supervisorLockPath(dbFile, dir));
  } finally {
    if (startLock.status === "held") startLock.lock.release();
  }
}

/** The profile PPM runs under: the running one's, else the one autostart was set up with. */
function profileOf(status: Record<string, unknown> | null, dir: string): string | undefined {
  if (typeof status?.profile === "string" && status.profile) return status.profile;
  const auto = readJson<{ config?: { profile?: string } }>(resolve(dir, "autostart.json"))?.config;
  return auto?.profile || undefined;
}

async function decideAndAct(opts: EnsureRunOptions, dir: string, statusFile: string, supervisorLock: string): Promise<EnsureAction> {
  const status = readJson<Record<string, unknown>>(statusFile);
  let statusAgeMs: number | null = null;
  try { statusAgeMs = Date.now() - statSync(statusFile).mtimeMs; } catch { /* none */ }
  const state = readJson<WatchdogState>(resolve(dir, STATE_FILE)) ?? { starts: [] };
  if (!Array.isArray(state.starts)) state.starts = [];
  const now = Date.now();
  let bootAt: number | null = null;
  try { bootAt = now - osUptime() * 1000; } catch { /* unknown */ }
  // A supervisor status.json does not name (one just starting, or a stray) still holds the database.
  const { processLockHeld } = await import("../process-lock.ts");
  const supervisorAlive = await supervisorRuns(status?.supervisorPid, statusAgeMs === null ? null : now - statusAgeMs)
    || processLockHeld(supervisorLock).held;

  // The common run, PPM up: no memory read, no config, no database.
  let commit: SystemCommit | null = null;
  if (!supervisorAlive && status) {
    const { readSystemCommit } = await import("../system-commit.ts");
    commit = await readSystemCommit();
  }

  const { decision, state: next } = decideEnsure({
    now, bootAt, statusState: typeof status?.state === "string" ? status.state : null, statusAgeMs,
    supervisorAlive, state, memoryExhausted: commitExhausted(commit),
  });
  writeState(dir, next);

  switch (decision.action) {
    case "none":
      return decision;
    case "wait":
      logLine(dir, "WARN", `PPM is not running, but the machine is out of memory (${commit ? describeCommit(commit) : "unreadable"}): waiting ${Math.round(decision.waitedMs / 1000)}s so far before starting it`);
      return decision;
    case "give-up":
      logLine(dir, "ERROR", `PPM was started ${decision.starts} times in 30 minutes and is down again: not starting it again for now`);
      await (opts.notifyGaveUp ?? notifyGaveUp)(decision.starts);
      return decision;
    case "start": {
      const waited = decision.afterWaitMs !== undefined ? ` after waiting ${Math.round(decision.afterWaitMs / 1000)}s for memory` : "";
      logLine(dir, "WARN", `PPM is not running (${decision.why === "boot" ? "first run since the machine started" : "its last run did not stop"}) — starting it${waited}`);
      await (opts.start ?? startPpm)(dir, status, decision);
      return decision;
    }
  }
}

async function notifyGaveUp(starts: number): Promise<void> {
  try {
    const { configService } = await import("../config.service.ts");
    configService.load();
    const { notificationService } = await import("../notification.service.ts");
    await notificationService.broadcast("memory", {
      title: "PPM is down",
      body: `PPM went down ${starts} times in 30 minutes; its watchdog stopped restarting it for now. Start it with 'ppm start' once the machine has memory again.`,
      project: "",
      sessionId: "",
    }, { coalesceKey: "watchdog-gave-up" });
  } catch { /* nothing else to tell it with */ }
}

async function startPpm(dir: string, status: Record<string, unknown> | null, decision: Extract<EnsureAction, { action: "start" }>): Promise<void> {
  const { writeRestartRequest } = await import("../restart-news/start-reason.ts");
  // Who asked: the previous run's own death (`previous-run-death.ts`) outranks this as the reason.
  writeRestartRequest(dir, decision.why === "boot"
    ? { kind: "boot", requestedBy: "PPM's watchdog task (Task Scheduler), at logon" }
    : { kind: "manual", detail: "PPM's watchdog task found PPM not running", requestedBy: "PPM's watchdog task (Task Scheduler)" });
  const auto = readJson<{ config?: { port?: number; profile?: string; minimal?: boolean } }>(resolve(dir, "autostart.json"))?.config;
  const port = typeof status?.port === "number" ? status.port : auto?.port;
  const profile = typeof status?.profile === "string" ? status.profile : auto?.profile;
  const minimal = status?.minimalMode === true || auto?.minimal === true;
  const { startServer } = await import("../../server/index.ts");
  await startServer({ port: port ? String(port) : undefined, profile: profile || undefined, minimal });
}

/** The process entry: one run, then exit (a start leaves PPM running detached, as `ppm start` does). */
export async function ensureSupervisorMain(): Promise<never> {
  // A run holds the start lock until it exits: one that hung would keep every later run from
  // starting PPM. A real start takes under a minute (`startServer` waits 10 s, then 35 s for a URL).
  setTimeout(() => {
    try { logLine(getPpmDir(), "ERROR", "watchdog run did not finish within 5 minutes — exiting so the next run can start PPM"); } catch { /* none */ }
    process.exit(1);
  }, WATCHDOG_RUN_LIMIT_MS).unref();
  try {
    await runEnsureSupervisor();
    process.exit(0);
  } catch (e) {
    try { logLine(getPpmDir(), "ERROR", `watchdog run failed: ${(e as Error).message}`); } catch { /* none */ }
    process.exit(1);
  }
}

if (import.meta.main) await ensureSupervisorMain();
