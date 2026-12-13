/**
 * The chart drawn vertically: one row per node, children under their parent and indented, read top
 * to bottom with no panning. Under each manager or agent, its agents come first ("Agents · N") and
 * the chats it started after ("Chats · N in use"): the ones in use (running, waiting on the user,
 * scheduled or active this week) listed, the older ones folded into one "+N older chats" line that
 * "Show all" opens. A chat row offers "Keep as agent", which opens the Add agent form for it.
 */
import { useState, type ReactNode } from "react";
import { CalendarClock, ChevronDown, ChevronRight, FolderTree, ListTodo, UserPlus } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { formatRelativeDate } from "@/lib/format-date";
import { cn } from "@/lib/utils";
import { groupReports, nodeCountsText, splitChats, type OrgNode, type OrgTreeModel } from "@/lib/org/org-tree";
import { ICON_BUTTON } from "@/components/schedules/schedules-ui";
import { nodeNeeds } from "./org-node-card";
import { OrgAvatar, StateLine } from "./org-node-parts";
import type { OrgDialog } from "./org-dialog-types";

interface OutlineProps {
  model: OrgTreeModel;
  expanded: ReadonlySet<string>;
  onToggleExpanded: (id: string) => void;
  selectedId: string | null;
  onSelect: (id: string) => void;
  onDialog: (d: OrgDialog) => void;
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

const SMALL_BUTTON = cn(
  TEXT_CONTROL_HEIGHT,
  "inline-flex shrink-0 cursor-pointer items-center gap-1 whitespace-nowrap rounded-full border px-2.5 text-[11.5px] [&_svg]:size-3.5",
);

function SectionHeader({ kind, children }: { kind: "agents" | "chats"; children: ReactNode }) {
  return (
    <div data-org-section={kind} className={cn(
      "flex items-center gap-2 pt-1 text-[10.5px] font-semibold uppercase tracking-wider",
      kind === "agents" ? "text-accent-2" : "text-text-3",
    )}>
      <span className="whitespace-nowrap">{children}</span>
      <span aria-hidden className="h-px flex-1 bg-border" />
    </div>
  );
}

function NodeRow({ node, open, hasKids, selected, onToggle, onSelect }: {
  node: OrgNode; open: boolean; hasKids: boolean; selected: boolean; onToggle: () => void; onSelect: () => void;
}) {
  const needs = nodeNeeds(node);
  const counts = nodeCountsText(node);
  return (
    <div data-org-row={node.id} data-org-kind={node.kind} data-selected={selected ? "" : undefined}
      className={cn("flex min-h-11 min-w-0 items-center gap-1.5 rounded-xl border bg-panel pr-2", selected ? "border-primary ring-[3px] ring-accent-wash" : "border-border", node.archived && "opacity-60")}>
      {hasKids ? (
        <button type="button" className={cn(ICON_BUTTON, "ml-1")} aria-expanded={open} aria-label={`${open ? "Fold" : "Unfold"} ${node.name}`}
          data-org-toggle-row={node.id} onClick={onToggle}>
          {open ? <ChevronDown /> : <ChevronRight />}
        </button>
      ) : <span aria-hidden className="ml-1 w-6 shrink-0" />}
      <button type="button" data-org-node={node.id} aria-pressed={selected} onClick={onSelect}
        aria-label={`${node.name}${node.subtitle ? `, ${node.subtitle}` : ""}`}
        className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 py-1.5 text-left">
        <OrgAvatar node={node} />
        <span className="flex min-w-0 flex-1 flex-col">
          <b className="truncate text-[12.5px] font-semibold">{node.name}</b>
          {node.subtitle && node.subtitle !== node.name && <i className="truncate text-[10.5px] not-italic text-text-2">{node.subtitle}</i>}
        </span>
        <span className="flex shrink-0 items-center gap-2.5">
          <StateLine node={node} />
          {node.schedules > 0 && (
            <span className="hidden items-center gap-0.5 text-[10.5px] text-text-3 @md:inline-flex" title={plural(node.schedules, "schedule")}>
              <CalendarClock aria-hidden className="size-3" />{node.schedules}
            </span>
          )}
          {node.currentTask && (
            <span className="hidden max-w-[110px] items-center gap-0.5 text-[10.5px] text-text-3 @md:inline-flex" title={node.currentTask.title}>
              <ListTodo aria-hidden className="size-3 shrink-0" /><span className="truncate">{node.currentTask.ref}</span>
            </span>
          )}
          {counts && (
            <span data-org-counts={node.id} title={counts} className="whitespace-nowrap text-[10.5px] text-text-3">
              <span className={cn(node.reports.length > 0 && "font-semibold text-accent-2")}>{plural(node.reports.length, "agent")}</span>
              <span className="max-md:hidden">{` · ${plural(node.activeChats, "chat")}`}</span>
            </span>
          )}
          {needs > 0 && (
            <span data-org-needs={needs} aria-label={`${needs} waiting on you`} className="grid h-[17px] min-w-[17px] place-items-center rounded-full bg-error px-1 text-[10px] font-bold text-white">{needs}</span>
          )}
        </span>
      </button>
    </div>
  );
}

function ChatRow({ node, selected, onSelect, onKeep }: { node: OrgNode; selected: boolean; onSelect: () => void; onKeep: () => void }) {
  const when = node.lastActiveAt ? formatRelativeDate(new Date(node.lastActiveAt).toISOString()) : "";
  return (
    <div data-org-row={node.id} data-org-kind="chat" data-org-in-use={node.inUse ? "" : undefined}
      className={cn("flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 rounded-[10px] border border-dashed px-2 py-1", selected ? "border-primary" : "border-border")}>
      <button type="button" data-org-node={node.id} aria-pressed={selected} onClick={onSelect} aria-label={node.name}
        className="flex min-w-0 flex-1 basis-[180px] cursor-pointer items-center gap-2 text-left">
        <OrgAvatar node={node} size="sm" />
        <span className="truncate text-xs text-foreground">{node.name}</span>
      </button>
      <span className="flex shrink-0 items-center gap-2.5">
        <StateLine node={node} />
        {node.schedules > 0 && <span className="inline-flex items-center gap-0.5 text-[10.5px] text-text-3"><CalendarClock aria-hidden className="size-3" />{node.schedules}</span>}
        {when && <span className="whitespace-nowrap text-[10.5px] text-text-3">{when}</span>}
        <button type="button" data-org-action="keep-as-agent" onClick={onKeep}
          className={cn(SMALL_BUTTON, "border-accent-2/45 bg-panel font-medium text-accent-2 hover:bg-accent-2/10")}>
          <UserPlus />Keep as agent
        </button>
      </span>
    </div>
  );
}

function Branch({ node, ...p }: OutlineProps & { node: OrgNode }) {
  const [showAll, setShowAll] = useState(false);
  const { inUse, older, total, notListed } = splitChats(node);
  const isRoot = node.kind === "assistant";
  const hasKids = node.reports.length > 0 || total > 0;
  const open = hasKids && p.expanded.has(node.id);
  const keep = (c: OrgNode) => p.onDialog({
    kind: "add", project: c.projectName ?? undefined, sessionId: c.id, superiorSessionId: node.id === p.model.root.id ? undefined : node.id,
    title: c.name, providerId: c.providerId ?? undefined,
  });
  const chatRow = (c: OrgNode) => (
    <ChatRow key={c.id} node={c} selected={p.selectedId === c.id} onSelect={() => p.onSelect(c.id)} onKeep={() => keep(c)} />
  );
  const groups = groupReports(node, p.model.departments);
  const olderCount = older.length + notListed;
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <NodeRow node={node} open={open} hasKids={hasKids} selected={p.selectedId === node.id}
        onToggle={() => p.onToggleExpanded(node.id)} onSelect={() => p.onSelect(node.id)} />
      {open && (
        <div data-org-children={node.id} className="ml-[22px] flex min-w-0 flex-col gap-1.5 border-l border-border pl-3.5 max-md:ml-3 max-md:pl-2.5">
          {!isRoot && <SectionHeader kind="agents">Agents · {node.reports.length}</SectionHeader>}
          {!isRoot && node.reports.length === 0 && (
            <p data-org-no-agents={node.id} className="rounded-[10px] border border-dashed border-accent-2/45 bg-accent-2/5 px-2.5 py-2 text-[11.5px] text-text-2">
              {node.name} has no agents yet. A chat that keeps doing one job can stay on as an agent: press <b className="font-semibold">Keep as agent</b> on it.
            </p>
          )}
          {groups.map((g) => g.department ? (
            <div key={g.department.id} data-org-dept={g.department.id} className="flex flex-col gap-1.5">
              <div className="flex items-center gap-1 text-[10.5px] font-semibold text-info"><FolderTree aria-hidden className="size-3" />{g.department.name}</div>
              {g.nodes.map((n) => <Branch key={n.id} node={n} {...p} />)}
            </div>
          ) : g.nodes.map((n) => <Branch key={n.id} node={n} {...p} />))}
          {total > 0 && (
            <>
              <SectionHeader kind="chats">Chats · {node.activeChats} in use</SectionHeader>
              {inUse.map(chatRow)}
              {inUse.length === 0 && olderCount > 0 && !showAll && (
                <p className="text-[11px] text-text-3">None of its chats is in use right now.</p>
              )}
              {showAll && older.map(chatRow)}
              {olderCount > 0 && (
                <div className="flex flex-wrap items-center gap-2 text-[11.5px] text-text-3" data-org-older={node.id}>
                  <span>{showAll ? `${plural(total, "chat")} in all` : `+${plural(olderCount, "older chat")}`}{showAll && notListed > 0 ? ` · ${notListed} not listed here` : ""}</span>
                  {older.length > 0 && (
                    <button type="button" data-org-action="show-all-chats" aria-expanded={showAll} onClick={() => setShowAll((v) => !v)}
                      className={cn(SMALL_BUTTON, "border-border bg-panel text-foreground hover:bg-surface-hover")}>
                      {showAll ? "Hide older" : "Show all"}
                    </button>
                  )}
                </div>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}

export function OrgTreeOutline(props: OutlineProps) {
  return (
    <div data-org-outline="" className="@container flex min-h-0 min-w-0 flex-1 flex-col gap-1.5 overflow-y-auto bg-bg px-3 pb-16 pt-2.5 max-md:px-2">
      <Branch node={props.model.root} {...props} />
    </div>
  );
}
