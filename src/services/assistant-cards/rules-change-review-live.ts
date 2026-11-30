import { managerRulesView } from "../assistant-managers/manager-rules.service.ts";
import { getManagerRules } from "../assistant-managers/manager-rules-db.ts";
import { createOrgRulesService } from "../org-rules/org-rules.service.ts";
import { heldBaseChanged } from "../org-rules/org-rules-proposal-hash.ts";
import { readOrgRulesRow, readProjectRules, scopeKey } from "../org-rules/org-rules-store.ts";
import type { OrgRuleScope } from "../../shared/org-rules.ts";
import type { AssistantCard } from "../../shared/assistant-cards.ts";
import type { RulesChangeSources } from "./rules-change-review.ts";

/**
 * The live layers behind `reviewRulesChange` and the stale-card sweep: the same stored values the
 * Settings dialog, the Rules screen and the decision routes read. Kept apart so the review and the
 * sweep themselves can be tested without a database.
 */
const orgRules = createOrgRulesService();

/** A layer's stored values: a project's through its manager columns or org row, as its readers see them. */
const storedOf = (scope: { kind: string; id: string }) =>
  scope.kind === "project" ? readProjectRules(scope.id) : readOrgRulesRow(scope as OrgRuleScope);

export const liveRulesChangeSources: RulesChangeSources = {
  managerRules(projectName, projectKey) {
    const rules = managerRulesView(projectName);
    return {
      base: rules.accepted ?? rules.approved ?? "", proposed: rules.proposed, hash: rules.pendingHash,
      baseChanged: projectKey !== null && heldBaseChanged(`project/${projectKey}`, rules),
    };
  },
  layer(scope) {
    const { layer } = orgRules.layerDetail(scope);
    const stored = storedOf(scope);
    return {
      base: layer.accepted, proposed: layer.held?.proposed ?? null, hash: layer.held?.hash ?? null,
      baseChanged: stored !== null && heldBaseChanged(scopeKey(scope as OrgRuleScope), stored),
    };
  },
};

/**
 * The hash of the change a rules card's layer holds now: null when it holds none (or the project
 * has no manager any more, so nothing can be decided there); undefined when the card names no
 * layer PPM can look up, which the sweep leaves alone.
 */
export function heldHashFor(card: Pick<AssistantCard, "projectKey" | "payload">): string | null | undefined {
  const scope = card.payload.rulesScope;
  if (scope) return storedOf(scope)?.pendingHash ?? null;
  if (!card.projectKey) return undefined;
  return getManagerRules(card.projectKey)?.pendingHash ?? null;
}
