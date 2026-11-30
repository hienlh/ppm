/**
 * The size limits of the layered rules: a layer holds at most 4 KB (the project layer 16 KB) and
 * what one chat receives, merged, at most 32 KB. A save that would break either is refused with the reason, before
 * anything is written.
 *
 * Text already past a limit (rules imported from the old manager files, which allowed 16 KB) is
 * never refused for being there: a save is refused only when it makes a layer or a chat's total
 * larger than the limit. Shrinking an oversize layer step by step is always allowed.
 */
import { ORG_RULES_MERGED_MAX_BYTES, orgRulesLayerMaxBytes, type OrgRuleScope } from "../../shared/org-rules.ts";
import { chatLabel, composeFor, storedRulesLookup, type RulesLookup } from "./org-rules-compose.ts";
import { childOf, layerScopes, listOrgChats, subjectOf, type OrgRulesEnv } from "./org-rules-layers.ts";
import { scopeKey } from "./org-rules-store.ts";

export class OrgRulesLimitError extends Error {}

const kb = (bytes: number): string => `${(bytes / 1024).toFixed(1)} KB`;

/** Throws an `OrgRulesLimitError` saying why when writing `text` as `scope`'s rules would break a limit. */
export function checkOrgRulesLimits(env: OrgRulesEnv, scope: OrgRuleScope, text: string, current: RulesLookup = storedRulesLookup): void {
  const bytes = Buffer.byteLength(text);
  const before = current(scope);
  const beforeBytes = Buffer.byteLength(before?.accepted ?? before?.approved ?? "");
  const max = orgRulesLayerMaxBytes(scope.kind);
  if (bytes > max && bytes > beforeBytes) {
    throw new OrgRulesLimitError(
      `${scope.kind === "project" ? "The project layer of rules" : "A layer of rules"} holds at most ${kb(max)}; this one is ${kb(bytes)}. Shorten it.`,
    );
  }
  const key = scopeKey(scope);
  const after: RulesLookup = (s) => scopeKey(s) === key ? { approved: text, accepted: text } : current(s);
  for (const chat of listOrgChats(env)) {
    const subject = subjectOf(env, chat.sessionId);
    if (!subject) continue;
    // The chat itself, and the child chat it would have: the second receives its creator's own layer too.
    for (const who of [subject, childOf(subject)]) {
      if (!layerScopes(who).some((s) => scopeKey(s) === key)) continue;
      const total = composeFor(env, who, after).bytes;
      if (total > ORG_RULES_MERGED_MAX_BYTES && total > composeFor(env, who, current).bytes) {
        const name = who.kind === "child" ? `a chat ${chatLabel(env, chat.sessionId)} starts` : chatLabel(env, chat.sessionId);
        throw new OrgRulesLimitError(
          `${name} would be sent ${kb(total)} of rules, over the ${kb(ORG_RULES_MERGED_MAX_BYTES)} one chat receives. `
          + "Shorten this layer or another one that applies to it.",
        );
      }
    }
  }
}
