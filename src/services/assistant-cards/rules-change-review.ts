import { escapeHiddenCharacters } from "../../shared/reveal-hidden-characters.ts";
import type { AssistantCard } from "../../shared/assistant-cards.ts";
import type { RulesChangeReview } from "../../shared/rules-change-review.ts";
import { heldChangeLines } from "../org-rules/org-rules-diff.ts";

/**
 * The whole of a held rules change, for a card whose stored copy is not the whole change. Read
 * from the layer itself, against the rules in force, the way the change was diffed when it was
 * held (`heldChangeLines`), so the lines come in file order and none is left out or cut.
 *
 * Only reads: Approve and Revert still go through the decision routes, which refuse a hash that is
 * no longer the one waiting (409). `waiting` and `baseChanged` say the same things ahead of time,
 * so the card does not offer Approve where the route would refuse it.
 */

/** What a layer holds right now: its rules in force, and the change waiting on it if any. */
export interface HeldRulesSource {
  base: string;
  proposed: string | null;
  hash: string | null;
  /** The rules in force moved after an agent proposed the change, so the route refuses Approve. */
  baseChanged?: boolean;
}

export interface RulesChangeSources {
  /** A managed project's own manager rules (`.ppm/manager.md`), by project name and key. */
  managerRules(projectName: string, projectKey: string | null): HeldRulesSource;
  /** A layer of the agent org chart's rules other than a managed project's. */
  layer(scope: { kind: string; id: string }): HeldRulesSource;
}

const NOTHING = { changes: null, proposed: null, hiddenCharacters: false, baseChanged: false } as const;
const NOT_WAITING: RulesChangeReview = { waiting: false, ...NOTHING };

const hasRuleLines = (text: string): boolean => text.split(/\r?\n/).some((line) => line.trim() !== "");

/** The held change a `rules_change` card names, as it stands now. */
export function reviewRulesChange(card: Pick<AssistantCard, "projectName" | "payload"> & { projectKey?: string | null }, sources: RulesChangeSources): RulesChangeReview {
  const hash = card.payload.rulesHash;
  const scope = card.payload.rulesScope;
  if (!hash || (!scope && !card.projectName)) return NOT_WAITING;
  const held = scope ? sources.layer(scope) : sources.managerRules(card.projectName!, card.projectKey ?? null);
  if (held.hash !== hash || held.proposed === null) return NOT_WAITING;
  // Still waiting, but only Revert can act on it; nothing is drawn that Approve could not put in force.
  if (held.baseChanged) return { waiting: true, ...NOTHING, baseChanged: true };
  // An empty file (or one of blank lines) would remove every rule: never approved from a card that shows nothing.
  if (!hasRuleLines(held.proposed)) return { waiting: true, ...NOTHING };
  const diff = heldChangeLines(held.base, held.proposed);
  if (!diff) {
    // Too large to compare line by line: the whole text that Approve puts in force.
    const text = held.proposed.replace(/\r\n?/g, "\n");
    const proposed = escapeHiddenCharacters(text);
    return { waiting: true, ...NOTHING, proposed, hiddenCharacters: proposed !== text };
  }
  let hidden = false;
  const changes = diff.map((c) => {
    const line = escapeHiddenCharacters(c.line);
    if (line !== c.line) hidden = true;
    return { op: c.op, line };
  });
  return { waiting: true, ...NOTHING, changes, hiddenCharacters: hidden };
}
