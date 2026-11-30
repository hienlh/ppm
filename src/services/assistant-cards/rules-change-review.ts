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
 * no longer the one waiting (409). `waiting` says the same thing ahead of time, so the card does
 * not offer to approve a change the layer no longer holds.
 */

/** What a layer holds right now: its rules in force, and the change waiting on it if any. */
export interface HeldRulesSource {
  base: string;
  proposed: string | null;
  hash: string | null;
}

export interface RulesChangeSources {
  /** A managed project's own manager rules (`.ppm/manager.md`), by project name. */
  managerRules(projectName: string): HeldRulesSource;
  /** A layer of the agent org chart's rules other than a managed project's. */
  layer(scope: { kind: string; id: string }): HeldRulesSource;
}

const NOT_WAITING: RulesChangeReview = { waiting: false, changes: null, proposed: null, hiddenCharacters: false };

/** The held change a `rules_change` card names, as it stands now. */
export function reviewRulesChange(card: Pick<AssistantCard, "projectName" | "payload">, sources: RulesChangeSources): RulesChangeReview {
  const hash = card.payload.rulesHash;
  const scope = card.payload.rulesScope;
  if (!hash || (!scope && !card.projectName)) return NOT_WAITING;
  const held = scope ? sources.layer(scope) : sources.managerRules(card.projectName!);
  if (held.hash !== hash || held.proposed === null) return NOT_WAITING;
  const diff = heldChangeLines(held.base, held.proposed);
  if (!diff) {
    const proposed = escapeHiddenCharacters(held.proposed);
    return { waiting: true, changes: null, proposed, hiddenCharacters: proposed !== held.proposed };
  }
  let hidden = false;
  const changes = diff.map((c) => {
    const line = escapeHiddenCharacters(c.line);
    if (line !== c.line) hidden = true;
    return { op: c.op, line };
  });
  return { waiting: true, changes, proposed: null, hiddenCharacters: hidden };
}
