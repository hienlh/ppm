/**
 * The next-step box (ppm/155): under the last answer of a turn that leaves the person a decision, a short question and
 * one to three reply buttons, the first being the AI's recommendation. The AI fills it with the `next_step` tool on
 * PPM's tab tools server, then writes its answer; when it did not and its answer ends on a question, a cheap one-shot fills it instead (the
 * fallback, with a daily cap of its own). Server side: `ppm-server/src/next_step/`.
 */

export const NEXT_STEP_TOOL = "next_step";

/** How the tool's answer opened in chats saved before ppm/315, when a box was refused because the turn had no answer yet. Nothing sends it now. */
export const NEXT_STEP_NO_ANSWER = "Not shown: your turn has no answer text after its last tool call";

export const NEXT_STEP_LIMITS = {
  recap: 300,
  ask: 100,
  reply: 24,
  replies: 3,
} as const;

/** `GET/PUT /api/settings/next-step`. */
export const NEXT_STEP_SETTINGS_PATH = "/api/settings/next-step";

export interface NextStepSettings {
  /** The `next_step` tool's switch (`ai.ppm_tools.next_step`, the same one Settings → Tools shows). */
  tool: boolean;
  /** The one-shot that fills the box when the AI did not (`ai.next_step_fallback.enabled`, on unless set). */
  fallback: boolean;
  /** What the fallback may spend per local day, list-price US dollars; 0 means never. */
  daily_budget_usd: number;
}

export const NEXT_STEP_BUDGET_LIMITS = { min: 0, max: 20 } as const;
