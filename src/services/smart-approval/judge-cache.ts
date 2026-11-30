import { createHash } from "node:crypto";
import { relative, resolve, dirname, isAbsolute } from "node:path";
import type { ApprovalStrictness } from "../../shared/project-approval-settings.ts";
import { simpleCommands } from "./shell-words.ts";
import type { SmartCall } from "./smart-call.ts";

/**
 * The judge's verdicts, kept for a while per project, strictness and kind of call, so the same kind
 * of work is judged once (decisions.md: "cache verdicts for the same kind of call"). In memory only:
 * a restart judges again.
 *
 * The kind of a call is what makes it the same risk, never its free text: a command's program, its
 * subcommand and first argument and the set of its flags; an edit's folder; a tool's name, the names
 * of its arguments and the host of a URL it names. A shell command that chains, pipes, substitutes or
 * redirects has no kind (each one is judged), because what follows the first program is the part
 * that could differ. A failed judgement is never kept.
 */

export const JUDGE_CACHE_TTL_MS = 30 * 60_000;
export const JUDGE_CACHE_MAX = 500;

const COMPOUND = /[;&|<>`\n\r]|\$\(|\$\{/;

/** The kind of a call, or null when it has none and must be judged every time. */
export function callKind(call: SmartCall, projectRoot: string | undefined): string | null {
  if (call.kind === "shell") {
    if (COMPOUND.test(call.command)) return null;
    const words = simpleCommands(call.command)[0];
    if (!words || words.length === 0) return null;
    const flags = [...new Set(words.slice(1).filter((w) => w.startsWith("-")).map((w) => w.split("=")[0]!))].sort();
    const operands = words.slice(1).filter((w) => !w.startsWith("-")).slice(0, 2);
    return JSON.stringify(["shell", call.tool, words[0], operands, flags]);
  }
  if (call.kind === "edit") {
    const dirs = [...new Set(call.paths.map((p) => {
      const abs = isAbsolute(p) || !projectRoot ? p : resolve(projectRoot, p);
      return projectRoot ? relative(resolve(projectRoot), dirname(abs)) : dirname(abs);
    }))].sort();
    return JSON.stringify(["edit", call.tool, dirs]);
  }
  const keys = Object.keys(call.input).sort();
  const url = ["url", "href", "uri"].map((k) => call.input[k]).find((v): v is string => typeof v === "string");
  let host = "";
  if (url) { try { host = new URL(url).host; } catch { host = "?"; } }
  return JSON.stringify(["tool", call.tool, keys, host]);
}

export interface CachedVerdict {
  allow: boolean;
  hardLimit: string | null;
  reason: string;
}

export function createJudgeCache(opts: { now?: () => number; ttlMs?: number; max?: number } = {}) {
  const now = opts.now ?? Date.now;
  const ttl = opts.ttlMs ?? JUDGE_CACHE_TTL_MS;
  const max = opts.max ?? JUDGE_CACHE_MAX;
  const entries = new Map<string, { verdict: CachedVerdict; at: number }>();
  const keyOf = (projectPath: string, strictness: ApprovalStrictness, kind: string) =>
    createHash("sha256").update(JSON.stringify([projectPath, strictness, kind])).digest("hex");
  return {
    get(projectPath: string, strictness: ApprovalStrictness, kind: string | null): CachedVerdict | null {
      if (!kind) return null;
      const key = keyOf(projectPath, strictness, kind);
      const hit = entries.get(key);
      if (!hit) return null;
      if (now() - hit.at > ttl) { entries.delete(key); return null; }
      return hit.verdict;
    },
    set(projectPath: string, strictness: ApprovalStrictness, kind: string | null, verdict: CachedVerdict): void {
      if (!kind) return;
      const key = keyOf(projectPath, strictness, kind);
      entries.delete(key);
      entries.set(key, { verdict, at: now() });
      while (entries.size > max) entries.delete(entries.keys().next().value!);
    },
    clear: () => entries.clear(),
    size: () => entries.size,
  };
}

export const judgeCache = createJudgeCache();
