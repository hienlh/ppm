import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { askClaudeJudge, judgeCall, type JudgeAsk, type JudgeVerdict } from "./approval-judge.ts";
import { callKind, judgeCache } from "./judge-cache.ts";
import { projectApprovalSettings } from "./smart-approval-context.ts";
import type { SmartCall } from "./smart-call.ts";
import { isHardLimitCategory, type HardLimitCategory } from "../../shared/hard-limit-category.ts";

/**
 * Smart's judge for one chat's call: the cached verdict for that call when there is one,
 * else one judge call with the project's strictness and rules. A failed judgement asks the user and
 * is not kept. The project's rules are its own instructions for agents, read from the files agents
 * already read (`CLAUDE.md`, `AGENTS.md`) and the manager's rules (`.ppm/manager.md`).
 */

const RULE_FILES = ["CLAUDE.md", "AGENTS.md", join(".ppm", "manager.md")];
const RULES_PER_FILE = 4_000;
const RULES_TTL_MS = 60_000;
const rulesCache = new Map<string, { text: string | null; at: number }>();

async function projectRules(projectPath: string): Promise<string | null> {
  const hit = rulesCache.get(projectPath);
  if (hit && Date.now() - hit.at < RULES_TTL_MS) return hit.text;
  const parts: string[] = [];
  for (const name of RULE_FILES) {
    try {
      const text = await readFile(join(projectPath, name), "utf8");
      if (text.trim()) parts.push(`## ${name}\n${text.slice(0, RULES_PER_FILE)}`);
    } catch {
      // A project without the file.
    }
  }
  const text = parts.length ? parts.join("\n\n") : null;
  rulesCache.set(projectPath, { text, at: Date.now() });
  return text;
}

export type ChatJudgement =
  | { allow: true; reason: string; cached: boolean }
  | { allow: false; reason: string; hardLimit: HardLimitCategory | null; failed: boolean; cached: boolean };

/** The model the judge asks: Claude Haiku on the user's account; a test or an e2e fixture swaps it. */
let defaultAsk: JudgeAsk = askClaudeJudge;
export function setSmartJudgeAsk(ask: JudgeAsk | null): void {
  defaultAsk = ask ?? askClaudeJudge;
}

export async function judgeChatCall(
  input: { call: SmartCall; projectPath: string; projectName: string; userRequest: string | null; requestFrom?: string },
  ask: JudgeAsk = defaultAsk,
): Promise<ChatJudgement> {
  const { strictness } = projectApprovalSettings(input.projectPath);
  const rules = await projectRules(input.projectPath);
  const call = callKind(input.call, input.projectPath);
  // The rules the verdict was given under are part of what it was about.
  const kind = call && JSON.stringify([call, createHash("sha256").update(rules ?? "").digest("hex")]);
  const cached = judgeCache.get(input.projectPath, strictness, kind);
  if (cached) {
    return cached.allow
      ? { allow: true, reason: cached.reason, cached: true }
      : { allow: false, reason: cached.reason, hardLimit: isHardLimitCategory(cached.hardLimit) ? cached.hardLimit : null, failed: false, cached: true };
  }
  const verdict: JudgeVerdict = await judgeCall({
    call: input.call, projectName: input.projectName, userRequest: input.userRequest,
    ...(input.requestFrom ? { requestFrom: input.requestFrom } : {}),
    projectRules: rules, strictness,
  }, ask);
  if (!verdict.ok) return { allow: false, reason: `The judge could not decide (${verdict.error}), so you are asked.`, hardLimit: null, failed: true, cached: false };
  judgeCache.set(input.projectPath, strictness, kind, { allow: verdict.allow, hardLimit: verdict.hardLimit, reason: verdict.reason });
  return verdict.allow
    ? { allow: true, reason: verdict.reason, cached: false }
    : { allow: false, reason: verdict.reason, hardLimit: isHardLimitCategory(verdict.hardLimit) ? verdict.hardLimit : null, failed: false, cached: false };
}
