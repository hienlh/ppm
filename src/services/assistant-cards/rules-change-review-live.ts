import { managerRulesView } from "../assistant-managers/manager-rules.service.ts";
import { createOrgRulesService } from "../org-rules/org-rules.service.ts";
import type { RulesChangeSources } from "./rules-change-review.ts";

/**
 * The live layers behind `reviewRulesChange`: the same views the Settings dialog and the Rules
 * screen read, so the card shows what those screens would. Kept apart so the review itself can be
 * tested without a database.
 */
const orgRules = createOrgRulesService();

export const liveRulesChangeSources: RulesChangeSources = {
  managerRules(projectName) {
    const rules = managerRulesView(projectName);
    return { base: rules.accepted ?? rules.approved ?? "", proposed: rules.proposed, hash: rules.pendingHash };
  },
  layer(scope) {
    const { layer } = orgRules.layerDetail(scope);
    return { base: layer.accepted, proposed: layer.held?.proposed ?? null, hash: layer.held?.hash ?? null };
  },
};
