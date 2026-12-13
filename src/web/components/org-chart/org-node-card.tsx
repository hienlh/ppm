/**
 * One node of the desktop tree: avatar, name and title, state, schedule count and the task it is
 * working on. A chat is a smaller dashed card. The red badge counts the chats in the node's
 * subtree that wait on the user, so a collapsed branch still says where attention is needed.
 */
import { CalendarClock, ListTodo } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { nodeCountsText, type OrgNode } from "@/lib/org/org-tree";
import { OrgAvatar, StateLine } from "./org-node-parts";
import type { NodeDragProps } from "./org-tree-view";

export function nodeNeeds(node: OrgNode): number {
  return node.kind === "chat" ? (node.state === "needs" ? 1 : 0) : node.needs;
}

export function OrgNodeCard({ node, selected, onSelect, dragProps, className }: {
  node: OrgNode;
  selected: boolean;
  onSelect: () => void;
  /** Drag-and-drop handlers and the highlight a drop target takes (desktop re-parenting). */
  dragProps?: NodeDragProps;
  className?: string;
}) {
  const chat = node.kind === "chat";
  const needs = nodeNeeds(node);
  const counts = nodeCountsText(node);
  // `draggable` sits on a wrapper, not on the button: Firefox does not start a drag from a button.
  const { className: dropClass, ...wrapper } = dragProps ?? {};
  return (
    <div {...wrapper} className="relative">
    <button
      type="button"
      data-org-node={node.id}
      data-org-kind={node.kind}
      data-selected={selected ? "" : undefined}
      aria-pressed={selected}
      aria-label={`${node.name}${node.subtitle ? `, ${node.subtitle}` : ""}`}
      onClick={onSelect}
      className={cn(
        "relative flex flex-col gap-1.5 rounded-xl border bg-panel p-2 text-left transition-colors cursor-pointer hover:bg-surface-hover",
        chat ? "w-[136px] gap-1 border-dashed bg-transparent px-2 py-1.5" : node.kind === "assistant" ? "w-[196px]" : "w-[150px]",
        selected ? "border-primary ring-[3px] ring-accent-wash" : "border-border",
        node.archived && "opacity-60",
        className,
        dropClass,
      )}
    >
      <span className="flex min-w-0 items-center gap-[7px]">
        <OrgAvatar node={node} size={chat ? "sm" : "md"} />
        <span className="flex min-w-0 flex-col">
          <b className={cn("truncate text-xs font-semibold", chat && "text-[11.5px] font-medium text-text-2")}>{node.name}</b>
          {!chat && node.subtitle && node.subtitle !== node.name && <i className="truncate text-[10.5px] not-italic text-text-2">{node.subtitle}</i>}
        </span>
      </span>
      <span className="flex min-w-0 items-center gap-1.5">
        <StateLine node={node} />
        {node.schedules > 0 && (
          <span className="ml-auto inline-flex items-center gap-0.5 text-[10.5px] text-text-3" title={`${node.schedules} schedule${node.schedules === 1 ? "" : "s"}`}>
            <CalendarClock aria-hidden className="size-3" />{node.schedules}
          </span>
        )}
        {node.currentTask && (
          <span className={cn("inline-flex min-w-0 items-center gap-0.5 text-[10.5px] text-text-3", node.schedules === 0 && "ml-auto")} title={node.currentTask.title}>
            <ListTodo aria-hidden className="size-3 shrink-0" /><span className="truncate">{node.currentTask.ref}</span>
          </span>
        )}
      </span>
      {counts && (
        <span data-org-counts={node.id} className="flex items-center gap-1 border-t border-dashed border-border pt-1.5 text-[10.5px] text-text-3">
          <span className={cn(node.reports.length > 0 && "font-semibold text-accent-2")}>{counts.split(" · ")[0]}</span>
          <span aria-hidden>·</span>
          <span>{counts.split(" · ")[1]}</span>
        </span>
      )}
      {needs > 0 && (
        <span
          data-org-needs={needs}
          aria-label={`${needs} waiting on you`}
          className="absolute -right-[7px] -top-[7px] grid h-[17px] min-w-[17px] place-items-center rounded-full bg-error px-1 text-[10px] font-bold text-white ring-2 ring-background"
        >
          {needs}
        </span>
      )}
    </button>
    </div>
  );
}
