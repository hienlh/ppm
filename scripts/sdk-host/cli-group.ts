// A CLI as the leader of a process group of its own, the group ended when the CLI exits. Port of the TS reference's
// src/providers/claude-cli-process-group.ts (endProcessGroup, the detached spawn); the SDK spawn hook that uses it
// arrives with chat turns (docs/design/sdk-host.md §6, step 4). Windows has no process groups: there Rust kills
// the recorded pids by lineage.
import { spawn, type ChildProcess } from "node:child_process";
import { readFileSync } from "node:fs";

/** Longer than Playwright MCP's own 15 s limit on closing its browsers. */
export const GROUP_KILL_GRACE_MS = 20_000;
const GROUP_POLL_MS = 500;

function signalGroup(pgid: number, signal: NodeJS.Signals | 0): boolean {
  try {
    process.kill(-pgid, signal);
    return true;
  } catch {
    return false;
  }
}

/** SIGTERM to the group now, SIGKILL after `graceMs` to whatever is still in it. */
export function endProcessGroup(pgid: number, graceMs = GROUP_KILL_GRACE_MS): void {
  if (process.platform === "win32" || !signalGroup(pgid, "SIGTERM")) return;
  const deadline = Date.now() + graceMs;
  const timer = setInterval(() => {
    if (!signalGroup(pgid, 0)) return clearInterval(timer);
    if (Date.now() < deadline) return;
    signalGroup(pgid, "SIGKILL");
    clearInterval(timer);
  }, GROUP_POLL_MS);
  timer.unref();
}

/**
 * A process's start time as Rust reads it (ppm-sdk-host/src/proc.rs), so a pid reused by another process is never
 * taken for the CLI: the `starttime` field of /proc/<pid>/stat on Linux. Elsewhere null, and Rust reads it itself.
 */
export function startTime(pid: number): string | null {
  if (process.platform !== "linux") return null;
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    return stat.slice(stat.lastIndexOf(")") + 2).split(" ")[19] ?? null;
  } catch {
    return null;
  }
}

/** Spawns `command` detached (its own group on Unix); the group is ended when the leader exits. */
export function spawnInOwnGroup(command: string, args: string[], env: Record<string, string>, graceMs?: number): ChildProcess {
  const child = spawn(command, args, { env, stdio: ["pipe", "pipe", "pipe"], detached: true });
  child.once("exit", () => {
    if (child.pid && process.platform !== "win32" && signalGroup(child.pid, 0)) endProcessGroup(child.pid, graceMs);
  });
  return child;
}
