/**
 * The `org` shared-context entry: the merged rules of one chat, as one PPM-owned entry of the
 * `<ppm-shared-context>` block — never the system prompt, so a rules change never restarts the
 * chat's stream. The shared-context path re-sends the entry when it changes, after a compaction
 * and after an error, like every entry in the block.
 *
 * Inert while the agent org chart is off: nothing is built and nothing is sent, so a manager chat
 * is told exactly what it was before the feature existed (its rules ride its own entry then).
 */
import { createLogger } from "../logger.ts";
import { composeFor } from "./org-rules-compose.ts";
import { liveOrgRulesEnv, subjectOf, type OrgRulesEnv } from "./org-rules-layers.ts";
import { ORG_RULES_EMPTY_ENTRY } from "./org-rules-merge.ts";

const log = createLogger("org-rules");

/** The merged rules text the chat is sent; null when no layer reaches the chat. Throws when it cannot be built. */
function mergedRulesText(sessionId: string, env: OrgRulesEnv): string | null {
  const subject = subjectOf(env, sessionId);
  return subject ? composeFor(env, subject).text : null;
}

/**
 * What the chat should be sent for its rules now, or undefined when nothing applies. `sentBefore`
 * is whether this chat was ever sent an `org` entry: rules that have all been removed since are
 * said once, instead of leaving the model on the old ones. Never throws: a failure is logged and
 * the turn goes without the entry.
 */
export function orgRulesEntryFor(
  sessionId: string, sentBefore: boolean, env: OrgRulesEnv = liveOrgRulesEnv, enabled: boolean = env.enabled(),
): string | undefined {
  if (!enabled) return undefined;
  try {
    const text = mergedRulesText(sessionId, env);
    // A chat the org no longer reaches (an archived agent, a child of an archived creator) is told once that its rules are gone.
    if (text === null) return sentBefore ? ORG_RULES_EMPTY_ENTRY : undefined;
    if (text) return text;
    return sentBefore ? ORG_RULES_EMPTY_ENTRY : undefined;
  } catch (e) {
    log.warn(`could not build the rules entry for ${sessionId}: ${(e as Error).message}`);
    return undefined;
  }
}

/**
 * Whether the `org` entry will carry this chat's rules this turn: the chart is on and the entry
 * can be built. `enabled` is the switch as the turn read it, so both entries of one turn agree. A manager's own entry leaves its rules out only then, so a failure here never
 * leaves a manager without them.
 */
export function orgEntryCarriesRules(sessionId: string, env: OrgRulesEnv = liveOrgRulesEnv, enabled: boolean = env.enabled()): boolean {
  if (!enabled) return false;
  try {
    return mergedRulesText(sessionId, env) !== null;
  } catch (e) {
    log.warn(`the rules entry of ${sessionId} cannot be built, so its own entry keeps the rules: ${(e as Error).message}`);
    return false;
  }
}

/** How many rule lines apply to the chat: what `/team` shows. 0 while the feature is off or for a chat no rules reach. */
export function countMergedRuleLines(sessionId: string, env: OrgRulesEnv = liveOrgRulesEnv): number {
  if (!env.enabled()) return 0;
  try {
    const subject = subjectOf(env, sessionId);
    return subject ? composeFor(env, subject).lines : 0;
  } catch (e) {
    log.warn(`could not count the rules of ${sessionId}: ${(e as Error).message}`);
    return 0;
  }
}
