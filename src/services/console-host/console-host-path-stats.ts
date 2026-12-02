/**
 * Which way each Remote Desktop opening went, kept so Settings can show how often the old
 * path was still needed. That count is what tells us when the old path can go: it should
 * reach zero on a machine with the service installed.
 *
 * A small JSON file in PPM's folder, written whole through a rename so a crash never leaves
 * half a file. Counts only: no device, address or time beyond the last opening.
 */
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { getPpmDir } from "../ppm-dir.ts";
import { CONSOLE_HOST_OPEN_PATHS, type ConsoleHostOpenPath, type ConsoleHostPathStats } from "../../shared/console-host.ts";

function statsFile(): string {
  return join(getPpmDir(), "console-host-paths.json");
}

function empty(): ConsoleHostPathStats {
  return { counts: { direct: 0, "direct-window": 0, relay: 0, legacy: 0, blocked: 0 }, fallbacks: 0 };
}

export function readPathStats(): ConsoleHostPathStats {
  const file = statsFile();
  if (!existsSync(file)) return empty();
  try {
    const raw = JSON.parse(readFileSync(file, "utf8")) as Partial<ConsoleHostPathStats>;
    const out = empty();
    for (const p of CONSOLE_HOST_OPEN_PATHS) {
      const n = raw.counts?.[p];
      if (typeof n === "number" && Number.isSafeInteger(n) && n >= 0) out.counts[p] = n;
    }
    if (typeof raw.fallbacks === "number" && Number.isSafeInteger(raw.fallbacks) && raw.fallbacks >= 0) out.fallbacks = raw.fallbacks;
    if (raw.last && CONSOLE_HOST_OPEN_PATHS.includes(raw.last.path) && typeof raw.last.at === "string") {
      out.last = { path: raw.last.path, at: raw.last.at, ...(typeof raw.last.reason === "string" ? { reason: raw.last.reason.slice(0, 80) } : {}) };
    }
    return out;
  } catch {
    return empty();
  }
}

/** Records one opening. `legacy` with the service installed counts as a fallback. */
export function recordPathUsed(path: ConsoleHostOpenPath, reason: string | undefined, fallback: boolean, now = new Date()): ConsoleHostPathStats {
  const s = readPathStats();
  s.counts[path] += 1;
  if (fallback) s.fallbacks += 1;
  s.last = { path, at: now.toISOString(), ...(reason ? { reason: reason.slice(0, 80) } : {}) };
  const file = statsFile();
  mkdirSync(getPpmDir(), { recursive: true });
  const tmp = `${file}.${process.pid}.tmp`;
  writeFileSync(tmp, JSON.stringify(s));
  renameSync(tmp, file);
  return s;
}
