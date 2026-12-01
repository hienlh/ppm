/**
 * A Claude one-shot started before it is needed: the CLI boots, signs in and waits for its one
 * prompt on stdin, so the call that takes it pays only for the model's answer. Smart approvals'
 * judge uses it (`completeOnceWarm`): every judgement used to start a CLI from nothing, which took
 * 12-14 s on a busy host and sometimes past the judge's limit, and a judgement that does not come
 * back shows the user a card.
 *
 * One spare at a time, for one set of options (model and system prompt), on the account picked
 * when it started. It answers one prompt and exits; whoever takes it starts the next. One nobody
 * takes is stopped after `SPARE_IDLE_MS`, so a burst of judgements keeps one CLI warm and a quiet
 * chat keeps none.
 */
import { mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { query } from "./claude-cli-process-group.ts";
import {
  buildClaudeOneShotOptions, readOneShotRun, resolveAccount, type ClaudeOneShotContext,
} from "./claude-complete-once.ts";
import { OneShotError } from "./one-shot-error.ts";
import { getPpmDir } from "../services/ppm-dir.ts";
import type { OneShotInput, OneShotResult } from "../types/chat.ts";

export const SPARE_IDLE_MS = 120_000;

export interface OneShotSpare {
  /** The options it was started with; a call with other options cannot take it. */
  readonly key: string;
  /** Whether it can still answer: not taken, not stopped, its CLI still running. */
  usable(): boolean;
  /** Hands it the prompt and waits for the answer, at most `timeoutMs`. */
  take(prompt: string, timeoutMs: number): Promise<OneShotResult>;
  dispose(): void;
}

export const spareKey = (input: Pick<OneShotInput, "model" | "systemPrompt">): string => JSON.stringify([input.model, input.systemPrompt ?? null]);

export async function startOneShotSpare(template: Omit<OneShotInput, "prompt">, ctx: ClaudeOneShotContext): Promise<OneShotSpare> {
  const account = await resolveAccount(template.accountId);
  const cwd = resolve(getPpmDir(), "one-shot");
  mkdirSync(cwd, { recursive: true });
  const abortController = new AbortController();
  let deliver!: (text: string) => void;
  const prompt = new Promise<string>((done) => { deliver = done; });
  async function* messages() {
    yield { type: "user" as const, message: { role: "user" as const, content: await prompt }, parent_tool_use_id: null, session_id: "" };
  }
  const options = buildClaudeOneShotOptions({ ...template, prompt: "" }, ctx, { cwd, env: ctx.buildEnv(account), abortController });
  const run = (ctx.runQuery ?? query)({ prompt: messages() as any, options });
  let state: "waiting" | "taken" | "done" = "waiting";
  // Read from the start, so the CLI is not left blocked on its output while it waits.
  const answer = readOneShotRun(run, account).finally(() => { state = "done"; });
  answer.catch(() => { /* a spare nobody took may simply be stopped */ });
  const idle = setTimeout(() => dispose(), SPARE_IDLE_MS);
  (idle as { unref?: () => void }).unref?.();
  function dispose(): void {
    clearTimeout(idle);
    if (state !== "done") abortController.abort();
    state = "done";
  }
  return {
    key: spareKey(template),
    usable: () => state === "waiting" && !abortController.signal.aborted,
    async take(text, timeoutMs) {
      if (state !== "waiting") throw new OneShotError("PROVIDER_ERROR", "The warm Claude process is gone");
      state = "taken";
      clearTimeout(idle);
      const timer = setTimeout(() => abortController.abort(), timeoutMs);
      deliver(text);
      try {
        return await answer;
      } catch (e) {
        if (abortController.signal.aborted) throw new OneShotError("TIMEOUT", "Claude took too long to answer");
        throw e;
      } finally {
        clearTimeout(timer);
      }
    },
    dispose,
  };
}
