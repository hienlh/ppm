/**
 * PPM's memory guard: the thresholds every part of it reads, in one place.
 *
 * Free commit below `warnFreeGB` → a notification naming the chat that is growing fastest.
 * Below `blockFreeGB` → new heavy commands (test runners, type checks, builds, e2e) are refused,
 * idle chat subprocesses are released, and a supervisor waiting to restart a server that died
 * of it keeps waiting. Thresholds are absolute GB, not a share of the limit: the limit moves when
 * Windows grows or shrinks its page file, and what a test run takes does not.
 *
 * `idleCliReleaseMinutes`: a chat's subprocess (and the MCP servers under it) is released once
 * the chat has been idle that long even with a tab open on it; 0 keeps it for as long as a tab is.
 *
 * `chatMemoryMaxGB` (ppm-rs only, ppm/107): the most a chat's commands may hold at once, RAM and swap
 * together, set on the chat's systemd slice; the kernel kills the command that crosses it. 0 is off.
 * Linux with systemd only.
 *
 * `heavyGateEnabled` (ppm-rs only): whether a heavy command (test run, type check, build, e2e) queues behind
 * other heavy jobs. On when unset. Off, it never waits for another job; the hold under `blockFreeGB` still applies.
 * `heavyMaxParallel`, with the queue on: how many heavy jobs may run at once, 0 = no limit, 1 when unset. An install
 * that only has the older `ai.heavy_jobs_max` keeps that number. The server's side is `memory_guard/heavy_queue.rs`.
 *
 * Stored as `ai.memory_warn_free_gb`, `ai.memory_block_free_gb`, `ai.idle_cli_release_minutes`,
 * `ai.chat_memory_max_gb`, `ai.heavy_gate_enabled`, `ai.heavy_max_parallel`.
 */

export const DEFAULT_MEMORY_WARN_FREE_GB = 15;
export const DEFAULT_MEMORY_BLOCK_FREE_GB = 10;
/**
 * Ten minutes: long enough to keep the process for a quick follow-up, short enough that chats left
 * idle do not each hold ~1.2 GB (CLI plus MCP servers) for an hour. A new process takes a few seconds.
 */
export const DEFAULT_IDLE_CLI_RELEASE_MINUTES = 10;
export const MAX_MEMORY_FREE_GB = 512;
export const MAX_IDLE_CLI_RELEASE_MINUTES = 7 * 24 * 60;
/** One test run once held 39 GB of RAM and 29 GB of swap; 16 GB leaves room for a large build. */
export const DEFAULT_CHAT_MEMORY_MAX_GB = 16;
export const MAX_CHAT_MEMORY_MAX_GB = 1024;
export const DEFAULT_HEAVY_MAX_PARALLEL = 1;
export const MAX_HEAVY_MAX_PARALLEL = 8;

export interface MemoryGuardSettings {
  warnFreeGB: number;
  blockFreeGB: number;
  idleCliReleaseMinutes: number;
  chatMemoryMaxGB: number;
  heavyGateEnabled: boolean;
  heavyMaxParallel: number;
}

export interface MemoryGuardConfig {
  memory_warn_free_gb?: number;
  memory_block_free_gb?: number;
  idle_cli_release_minutes?: number;
  chat_memory_max_gb?: number;
  heavy_gate_enabled?: boolean;
  heavy_max_parallel?: number;
  /** Read only: the limit as an older version saved it, used while `heavy_max_parallel` is unset. */
  heavy_jobs_max?: number;
}

/** A free-commit threshold: a number of GB from 0 (off) to {@link MAX_MEMORY_FREE_GB}, halves allowed. */
export const isValidFreeGB = (v: unknown): v is number =>
  typeof v === "number" && Number.isFinite(v) && v >= 0 && v <= MAX_MEMORY_FREE_GB && Math.round(v * 2) === v * 2;

export const isValidIdleCliReleaseMinutes = (v: unknown): v is number =>
  typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= MAX_IDLE_CLI_RELEASE_MINUTES;

export const isValidChatMemoryMaxGB = (v: unknown): v is number =>
  typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= MAX_CHAT_MEMORY_MAX_GB;

export const isValidHeavyMaxParallel = (v: unknown): v is number =>
  typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= MAX_HEAVY_MAX_PARALLEL;

/** The settings in force: anything missing or invalid falls back to its default. */
export function memoryGuardSettings(ai: MemoryGuardConfig | undefined): MemoryGuardSettings {
  const warn = isValidFreeGB(ai?.memory_warn_free_gb) ? ai!.memory_warn_free_gb! : DEFAULT_MEMORY_WARN_FREE_GB;
  const block = isValidFreeGB(ai?.memory_block_free_gb) ? ai!.memory_block_free_gb! : DEFAULT_MEMORY_BLOCK_FREE_GB;
  const idle = isValidIdleCliReleaseMinutes(ai?.idle_cli_release_minutes)
    ? ai!.idle_cli_release_minutes!
    : DEFAULT_IDLE_CLI_RELEASE_MINUTES;
  const chatMax = isValidChatMemoryMaxGB(ai?.chat_memory_max_gb) ? ai!.chat_memory_max_gb! : DEFAULT_CHAT_MEMORY_MAX_GB;
  const parallel = [ai?.heavy_max_parallel, ai?.heavy_jobs_max].find(isValidHeavyMaxParallel) ?? DEFAULT_HEAVY_MAX_PARALLEL;
  return {
    warnFreeGB: warn, blockFreeGB: block, idleCliReleaseMinutes: idle, chatMemoryMaxGB: chatMax,
    heavyGateEnabled: ai?.heavy_gate_enabled !== false, heavyMaxParallel: parallel,
  };
}

/** True when `freeMB` is under `thresholdGB`; a threshold of 0 is off. */
export const belowFreeGB = (freeMB: number, thresholdGB: number): boolean =>
  thresholdGB > 0 && freeMB < thresholdGB * 1024;
