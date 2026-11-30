import { createHash } from "node:crypto";
import { resolve, isAbsolute } from "node:path";
import type { ApprovalStrictness } from "../../shared/project-approval-settings.ts";
import type { SmartCall } from "./smart-call.ts";

/**
 * The judge's verdicts, kept for a while per project, strictness and call, so work the agent repeats
 * is judged once (decisions.md: "cache verdicts for the same kind of call"). In memory only: a
 * restart judges again.
 *
 * "The same call" is the exact call: the whole command and the folder it runs in, the edited files,
 * a tool's every argument. Anything coarser let a verdict for one call approve a riskier one that
 * differed only in a value (`--env staging` and `--env production`, `SELECT` and `UPDATE` in the
 * same `psql -c`, a click on "Search" and one on "Send payment"). The project's rules are part of
 * the key too, so editing them judges again. A failed judgement is never kept.
 */

export const JUDGE_CACHE_TTL_MS = 30 * 60_000;
export const JUDGE_CACHE_MAX = 500;
/** Past this size a call is not kept: a heredoc or a large input is judged each time. */
const MAX_KIND_LENGTH = 16_000;

/** Object keys in a fixed order, so two equal inputs always read the same. */
function stable(value: unknown, depth = 0): unknown {
  if (depth > 8 || value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map((v) => stable(v, depth + 1));
  return Object.fromEntries(Object.keys(value as Record<string, unknown>).sort()
    .map((k) => [k, stable((value as Record<string, unknown>)[k], depth + 1)]));
}

/** The call as the cache compares it, or null when it is too large to keep. */
export function callKind(call: SmartCall, projectRoot: string | undefined): string | null {
  let kind: string;
  if (call.kind === "shell") {
    kind = JSON.stringify(["shell", call.tool, call.command.trim().replace(/[ \t]+/g, " "), call.cwd ?? ""]);
  } else if (call.kind === "edit") {
    if (call.paths.length === 0) return null;
    const paths = [...new Set(call.paths.map((p) => (isAbsolute(p) || !projectRoot ? p : resolve(projectRoot, p))))].sort();
    kind = JSON.stringify(["edit", call.tool, paths]);
  } else {
    try {
      kind = JSON.stringify(["tool", call.tool, stable(call.input)]);
    } catch {
      return null;
    }
  }
  return kind.length > MAX_KIND_LENGTH ? null : kind;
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
