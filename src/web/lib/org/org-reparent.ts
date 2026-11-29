/**
 * Drag a node onto another to change whom it reports to. Which drops are possible is decided here,
 * from the same list of valid superiors the "Change superior" picker offers; the server still
 * checks the change and its refusal is shown if it differs (the chart moved under the pointer).
 */
import { validSuperiors } from "./org-superiors";
import type { OrgNode, OrgTreeModel } from "./org-tree";

/** Only an active agent can be moved: a manager reports to the Assistant, a chat to who started it. */
export const canDragNode = (node: OrgNode): boolean => node.kind === "agent" && !node.archived && !!node.member;

/**
 * The superior to store when `dragId` is dropped on `targetId`, or null when the drop is not one:
 * the target is not a valid superior for the agent (itself, below it, another project's), or is
 * already its explicit superior.
 */
export function dropSuperior(model: OrgTreeModel, dragId: string, targetId: string): string | null {
  const dragged = model.nodes.get(dragId);
  if (!dragged || !canDragNode(dragged) || !dragged.projectName) return null;
  const target = model.nodes.get(targetId);
  if (!target || target.kind === "chat") return null;
  const choice = validSuperiors(model, { projectName: dragged.projectName, selfId: dragId })
    .find((c) => c.value !== null && c.value === (target.sessionId ?? target.id));
  if (!choice?.value) return null;
  // Dropping on the node it already reports to changes nothing.
  if (dragged.parentId === targetId) return null;
  return choice.value;
}
