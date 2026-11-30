/**
 * The size limits of the layered rules, asked about a project's manager rules. With the agent org
 * chart on, `.ppm/manager.md` is also the project layer of every agent's rules, so a change to it —
 * the user's own text, an approved change, a line the manager adds — must keep the layer within
 * 16 KB and every chat that receives it within 32 KB. While the chart is off nothing applies.
 */
import { isOrgEnabled } from "../org/org-settings.ts";
import { liveOrgRulesEnv } from "./org-rules-layers.ts";
import { checkOrgRulesLimits, OrgRulesLimitError } from "./org-rules-limits.ts";

/** Why writing `text` as the project's rules would break a limit, or null when it fits (or the chart is off). */
export function projectRulesLimitProblem(projectKey: string, text: string): string | null {
  if (!isOrgEnabled()) return null;
  try {
    checkOrgRulesLimits(liveOrgRulesEnv, { kind: "project", id: projectKey }, text);
    return null;
  } catch (e) {
    if (e instanceof OrgRulesLimitError) return e.message;
    throw e;
  }
}
