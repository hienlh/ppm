/**
 * The tree itself, as nested lists that `org-chart-tree.css` joins with connector lines: the
 * Assistant, then each node's reports (grouped into labelled department zones), then the chats it
 * started — or one "N chats" pill when the reader has them folded away.
 */
import type { HTMLAttributes } from "react";
import { FolderTree, MessageSquare } from "@/lib/icons";
import { groupReports, type OrgNode, type OrgTreeModel } from "@/lib/org/org-tree";
import { OrgNodeCard } from "./org-node-card";
import "./org-chart-tree.css";

/** Drag-and-drop handlers for a node, and the highlight a drop target takes (`className`, `data-org-drop`). */
export type NodeDragProps = HTMLAttributes<HTMLElement> & { draggable?: boolean; "data-org-drop"?: "valid" | "no" };

interface TreeProps {
  model: OrgTreeModel;
  showChats: boolean;
  selectedId: string | null;
  onSelect: (id: string) => void;
  dragPropsFor?: (node: OrgNode) => NodeDragProps | undefined;
}

function ChatsPill({ count, needs }: { count: number; needs: boolean }) {
  return (
    <li>
      <span data-org-chats-pill="" className="inline-flex h-[22px] items-center gap-1 whitespace-nowrap rounded-full border border-dashed border-border bg-panel px-2 text-[10.5px] text-text-3">
        <MessageSquare aria-hidden className="size-3" />{count} chat{count === 1 ? "" : "s"}
        {needs && <span className="size-[7px] rounded-full bg-error" />}
      </span>
    </li>
  );
}

function Item({ node, ...p }: TreeProps & { node: OrgNode }) {
  const groups = groupReports(node, p.model.departments);
  const chatCount = node.chats.length + node.moreChats;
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
          {p.showChats ? node.chats.map((c) => <li key={c.id}>{card(c)}</li>) : chatCount > 0 && (
            <ChatsPill count={chatCount} needs={node.chats.some((c) => c.state === "needs")} />
          )}
          {p.showChats && node.moreChats > 0 && (
            <li><span data-org-more-chats="" className="inline-flex h-[22px] items-center whitespace-nowrap rounded-full border border-dashed border-border px-2 text-[10.5px] text-text-3">+{node.moreChats} more</span></li>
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
