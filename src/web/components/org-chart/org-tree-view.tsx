/**
 * The tree itself, as nested lists that `org-chart-tree.css` joins with connector lines: the
 * Assistant, then each node's reports (grouped into labelled department zones). The chats a node
 * started are always folded into one "N chats" pill: the chart shows agents, and a node's chats
 * appear only once the reader taps its pill (and fold again with "Hide chats").
 */
import type { HTMLAttributes } from "react";
import { ChevronUp, FolderTree, MessageSquare } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { groupReports, type OrgNode, type OrgTreeModel } from "@/lib/org/org-tree";
import { OrgNodeCard } from "./org-node-card";
import "./org-chart-tree.css";

/** Drag-and-drop handlers for a node, and the highlight a drop target takes (`className`, `data-org-drop`). */
export type NodeDragProps = HTMLAttributes<HTMLElement> & { draggable?: boolean; "data-org-drop"?: "valid" | "no" };

interface TreeProps {
  model: OrgTreeModel;
  /** Nodes whose chats the reader unfolded; every other node shows one pill. */
  openChats: ReadonlySet<string>;
  onToggleChats: (id: string) => void;
  selectedId: string | null;
  onSelect: (id: string) => void;
  dragPropsFor?: (node: OrgNode) => NodeDragProps | undefined;
}

const PILL = cn(
  TEXT_CONTROL_HEIGHT,
  "inline-flex cursor-pointer items-center gap-1 whitespace-nowrap rounded-full border border-dashed border-border bg-panel px-2.5 text-[11px] text-text-3 hover:bg-surface-hover hover:text-text-2",
);

function ChatsPill({ owner, count, needs, open, onToggle }: { owner: string; count: number; needs: boolean; open: boolean; onToggle: () => void }) {
  return (
    <li>
      <button type="button" data-org-chats-pill={owner} aria-expanded={open} onClick={onToggle} className={PILL}>
        {open ? <ChevronUp aria-hidden className="size-3" /> : <MessageSquare aria-hidden className="size-3" />}
        {open ? "Hide chats" : `${count} chat${count === 1 ? "" : "s"}`}
        {needs && !open && <span className="size-[7px] rounded-full bg-error" />}
      </button>
    </li>
  );
}

function Item({ node, ...p }: TreeProps & { node: OrgNode }) {
  const groups = groupReports(node, p.model.departments);
  const chatCount = node.chats.length + node.moreChats;
  const open = chatCount > 0 && p.openChats.has(node.id);
  const hasKids = node.reports.length > 0 || chatCount > 0;
  const card = (n: OrgNode) => (
    <OrgNodeCard node={n} selected={p.selectedId === n.id} onSelect={() => p.onSelect(n.id)} dragProps={p.dragPropsFor?.(n)} />
  );
  return (
    <li>
      {card(node)}
      {hasKids && (
        <ul>
          {groups.map((g) => g.department ? (
            <li key={g.department.id} className="org-dept" data-org-dept={g.department.id}>
              <div className="org-dept-box">
                <span className="org-dept-label"><FolderTree aria-hidden className="size-3" />{g.department.name}</span>
                <ul>{g.nodes.map((n) => <Item key={n.id} node={n} {...p} />)}</ul>
              </div>
            </li>
          ) : g.nodes.map((n) => <Item key={n.id} node={n} {...p} />))}
          {open && node.chats.map((c) => <li key={c.id}>{card(c)}</li>)}
          {open && node.moreChats > 0 && (
            <li><span data-org-more-chats="" className="inline-flex h-[22px] items-center whitespace-nowrap rounded-full border border-dashed border-border px-2 text-[10.5px] text-text-3">+{node.moreChats} more</span></li>
          )}
          {chatCount > 0 && (
            <ChatsPill owner={node.id} count={chatCount} needs={node.chats.some((c) => c.state === "needs")} open={open} onToggle={() => p.onToggleChats(node.id)} />
          )}
        </ul>
      )}
    </li>
  );
}

export function OrgTreeView(props: TreeProps) {
  return (
    <div className="org-tree" data-org-tree="">
      <ul><Item node={props.model.root} {...props} /></ul>
    </div>
  );
}
