/**
 * Single source of truth for the Claude models PPM offers.
 *
 * Consumed by config validation, the agent-SDK provider model dropdown,
 * `ppm init`, and the proxy test dialog — adding a model means editing
 * this list only.
 *
 * Invite-only models (e.g. Claude Mythos, Project Glasswing) are omitted on
 * purpose: they would appear as selectable options that fail at request time
 * for accounts without access.
 */

import type { EffortLevel } from "../shared/effort-status.ts";

export interface ClaudeModelOption {
  /** Model ID sent to the Claude API / Agent SDK. */
  value: string;
  /** Short label for UI dropdowns. */
  label: string;
  /** Capability hint shown next to the label in the `ppm init` prompt. */
  hint: string;
  /** Effort levels supported by this model in Claude Code (`[]` = model ignores effort). */
  supportedEfforts?: readonly EffortLevel[];
}

const ALL_CLAUDE_EFFORTS: readonly EffortLevel[] = ["low", "medium", "high", "xhigh", "max"];
const NO_XHIGH_CLAUDE_EFFORTS: readonly EffortLevel[] = ["low", "medium", "high", "max"];
const NO_CLAUDE_EFFORTS: readonly EffortLevel[] = [];

/** Ordered newest/most-capable first; the first entry is not automatically the default. */
export const CLAUDE_MODELS: readonly ClaudeModelOption[] = [
  { value: "claude-opus-5-6", label: "Claude Opus 5.6", hint: "balanced, recommended", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-sonnet-5-6", label: "Claude Sonnet 5.6", hint: "fast", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-opus-5-5", label: "Claude Opus 5.5", hint: "powerful", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-fable-5-2", label: "Claude Fable 5.2", hint: "flagship", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-fable-5-1", label: "Claude Fable 5.1", hint: "flagship", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-opus-5", label: "Claude Opus 5", hint: "most powerful", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-fable-5", label: "Claude Fable 5", hint: "flagship", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-opus-4-8", label: "Claude Opus 4.8", hint: "powerful", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-opus-4-7", label: "Claude Opus 4.7", hint: "powerful", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-opus-4-6", label: "Claude Opus 4.6", hint: "powerful", supportedEfforts: NO_XHIGH_CLAUDE_EFFORTS },
  { value: "claude-sonnet-5-5", label: "Claude Sonnet 5.5", hint: "fast", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-sonnet-5", label: "Claude Sonnet 5", hint: "fast", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-sonnet-4-6", label: "Claude Sonnet 4.6", hint: "fast", supportedEfforts: NO_XHIGH_CLAUDE_EFFORTS },
  { value: "claude-haiku-5-5", label: "Claude Haiku 5.5", hint: "fast, cheap", supportedEfforts: ALL_CLAUDE_EFFORTS },
  { value: "claude-haiku-4-5", label: "Claude Haiku 4.5", hint: "cheap", supportedEfforts: NO_CLAUDE_EFFORTS },
];

/** What an agent-sdk chat runs on when the settings name no model: Opus 5.6 (with 1M context on). Must match the
 *  default AI config in ppm-server `basic/settings_ai.rs`. A model list's first row is not it: ppm-rs orders the list
 *  by family, Fable first. */
export const DEFAULT_CLAUDE_MODEL = "claude-opus-5-6";

/** Model IDs accepted by config validation. */
export const CLAUDE_MODEL_IDS: readonly string[] = CLAUDE_MODELS.map((m) => m.value);

/** Label used by the `ppm init` model prompt, e.g. "Claude Opus 5 (most powerful)". */
export function claudeModelInitName(model: ClaudeModelOption): string {
  return `${model.label} (${model.hint})`;
}
