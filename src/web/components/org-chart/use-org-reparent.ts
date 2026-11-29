/**
 * Drag-to-reparent on the desktop tree: an agent can be dragged, the nodes it may report to light
 * up while it is held, and a drop sends one `PATCH /members/:id`. Nothing moves on the screen until
 * the server has answered and announced `org:changed`, so a refused drop needs no undo: the node
 * is simply where it was, and the server's message is shown.
 *
 * Which node is held lives in a ref as well as in state: the handlers must know it from the very
 * first `dragover`, which can arrive before React has re-rendered with the highlight.
 */
import { useCallback, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { orgErrorText, patchOrgMember } from "@/lib/org/org-api";
import { canDragNode, dropSuperior } from "@/lib/org/org-reparent";
import type { OrgNode, OrgTreeModel } from "@/lib/org/org-tree";
import type { NodeDragProps } from "./org-tree-view";

export const DRAG_MIME = "application/x-ppm-org-node";

export function useOrgReparent(model: OrgTreeModel | null): { dragPropsFor: (node: OrgNode) => NodeDragProps | undefined; dragging: string | null } {
  const held = useRef<string | null>(null);
  const [dragging, setDragging] = useState<string | null>(null);
  const [over, setOver] = useState<string | null>(null);

  const end = useCallback(() => {
    held.current = null;
    setDragging(null);
    setOver(null);
  }, []);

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
    const props: NodeDragProps = {
      onDragOver: (e) => {
        if (!held.current || !dropSuperior(model, held.current, node.id)) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = "move";
        setOver(node.id);
      },
      // Moving onto a child of the card also fires dragleave on it: only leaving the card counts.
      onDragLeave: (e) => {
        if (e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget)) return;
        setOver((cur) => (cur === node.id ? null : cur));
      },
      onDrop: (e) => {
        const id = held.current;
        if (!id || !dropSuperior(model, id, node.id)) return;
        e.preventDefault();
        end();
        void drop(id, node.id);
      },
    };
    if (canDragNode(node)) {
      props.draggable = true;
      props.onDragStart = (e) => {
        e.dataTransfer.setData(DRAG_MIME, node.id);
        e.dataTransfer.effectAllowed = "move";
        held.current = node.id;
        // After this event: changing the dragged element while it starts dragging can cancel the drag.
        setTimeout(() => { if (held.current === node.id) setDragging(node.id); }, 0);
      };
      props.onDragEnd = end;
    }
    if (dragging) {
      const valid = dropSuperior(model, dragging, node.id) !== null;
      props.className = valid
        ? (over === node.id ? "border-success ring-[3px] ring-success/40" : "border-success/60 ring-2 ring-success/20")
        : node.id === dragging ? "opacity-50" : "";
      props["data-org-drop"] = valid ? "valid" : "no";
    }
    return props;
  }, [model, dragging, over, drop, end]);

  return { dragPropsFor, dragging };
}
