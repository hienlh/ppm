/**
 * Whom an agent may report to, as the pickers offer it: the project's other agents, its manager
 * chat and the PPM Assistant — never the agent itself or anyone below it, which would loop. The
 * server checks the same rules again on every write; this only keeps the picker from offering
 * a choice that is certain to be refused.
 */
import { ASSISTANT_NODE_ID, descendantIds, type OrgTreeModel } from "./org-tree";

export interface SuperiorChoice {
  /** What the API takes as `superiorSessionId`; null means "no explicit superior". */
  value: string | null;
  label: string;
  hint: string;
  kind: "default" | "assistant" | "manager" | "agent";
}

export function validSuperiors(
  model: OrgTreeModel,
  target: { projectName: string; selfId?: string | null; isManager?: boolean },
): SuperiorChoice[] {
  const project = model.projects.find((p) => p.name === target.projectName);
  const out: SuperiorChoice[] = [{
    value: null, kind: "default", label: "Default",
    hint: project?.managerSessionId ? "The project's manager chat" : "The PPM Assistant",
  }];
  const assistantId = model.root.sessionId;
  if (assistantId) out.push({ value: assistantId, kind: "assistant", label: "PPM Assistant", hint: "Reports straight to the Assistant" });
  // A manager chat reports only to the Assistant.
  if (target.isManager) return out;
  const below = target.selfId ? descendantIds(model.nodes.get(target.selfId) ?? model.root) : new Set<string>();
  if (project?.managerSessionId && project.managerSessionId !== target.selfId) {
    const manager = model.nodes.get(project.managerSessionId);
    out.push({ value: project.managerSessionId, kind: "manager", label: manager?.name ?? "Manager", hint: "Manager chat" });
  }
  for (const n of model.nodes.values()) {
    if (n.kind !== "agent" || n.projectName !== target.projectName || n.archived) continue;
    if (n.id === target.selfId || below.has(n.id) || n.id === ASSISTANT_NODE_ID) continue;
    out.push({ value: n.id, kind: "agent", label: n.name, hint: n.subtitle ?? "Agent" });
  }
  return out;
}
