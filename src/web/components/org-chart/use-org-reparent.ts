/**
 * Drag-to-reparent on the desktop tree: an agent can be dragged, the nodes it may report to light
 * up while it is held, and a drop sends one `PATCH /members/:id`. Nothing moves on the screen until
 * the server has answered and announced `org:changed`, so a refused drop needs no undo: the node
 * is simply where it was, and the server's message is shown.
 */
import { useCallback, useMemo, useState } from "react";
import { toast } from "sonner";
import { orgErrorText, patchOrgMember } from "@/lib/org/org-api";
import { canDragNode, dropSuperior } from "@/lib/org/org-reparent";
import type { OrgNode, OrgTreeModel } from "@/lib/org/org-tree";
import type { NodeDragProps } from "./org-tree-view";

export const DRAG_MIME = "application/x-ppm-org-node";

export function useOrgReparent(model: OrgTreeModel | null): { dragPropsFor: (node: OrgNode) => NodeDragProps | undefined; dragging: string | null } {
  const [dragging, setDragging] = useState<string | null>(null);
  const [over, setOver] = useState<string | null>(null);

  const drop = useCallback(async (dragId: string, targetId: string) => {
    if (!model) return;
    const superior = dropSuperior(model, dragId, targetId);
    if (!superior) return;
    try {
      await patchOrgMember(dragId, { superiorSessionId: superior });
    } catch (e) {
      toast.error(orgErrorText(e));
    }
  }, [model]);

  const dragPropsFor = useMemo(() => (node: OrgNode): NodeDragProps | undefined => {
    if (!model) return undefined;
    const props: NodeDragProps = {};
    if (canDragNode(node)) {
      props.draggable = true;
      props.onDragStart = (e) => {
        e.dataTransfer.setData(DRAG_MIME, node.id);
        e.dataTransfer.effectAllowed = "move";
        // After this event: changing the dragged element while it starts dragging can cancel the drag.
        setTimeout(() => setDragging(node.id), 0);
      };
      props.onDragEnd = () => { setDragging(null); setOver(null); };
    }
    if (dragging) {
      const valid = dropSuperior(model, dragging, node.id) !== null;
      props.className = valid
        ? (over === node.id ? "border-success ring-[3px] ring-success/40" : "border-success/60 ring-2 ring-success/20")
        : node.id === dragging ? "opacity-50" : "";
      if (valid) {
        props.onDragOver = (e) => { e.preventDefault(); e.dataTransfer.dropEffect = "move"; setOver(node.id); };
        props.onDragLeave = () => setOver((cur) => (cur === node.id ? null : cur));
        props.onDrop = (e) => {
          e.preventDefault();
          const id = e.dataTransfer.getData(DRAG_MIME) || dragging;
          setDragging(null);
          setOver(null);
          void drop(id, node.id);
        };
      }
      (props as Record<string, unknown>)["data-org-drop"] = valid ? "valid" : "no";
    }
    return props;
  }, [model, dragging, over, drop]);

  return { dragPropsFor, dragging };
}
