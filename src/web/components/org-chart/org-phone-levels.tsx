/**
 * The chart on a phone: one level at a time, so nothing scrolls sideways. The node in focus sits
 * on top with its actions, its reports are listed under it by department, a tap on a row goes down
 * a level (or opens the node's sheet when nothing is below it), and the breadcrumb climbs back.
 */
import { CalendarClock, ChevronRight, ExternalLink, Info, MessageSquare, UserPlus, ArrowLeft, FolderTree } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { ICON_BUTTON, PRIMARY_BUTTON, TEXT_BUTTON } from "@/components/schedules/schedules-ui";
import { ascend, descend, hasLevelBelow, levelAt } from "@/lib/org/org-levels";
import type { OrgNode, OrgTreeModel } from "@/lib/org/org-tree";
import type { OrgDialog } from "./org-dialog-types";
import { nodeNeeds } from "./org-node-card";
import { KindBadge, OrgAvatar, StateLine } from "./org-node-parts";
import type { OrgActions } from "./use-org-actions";

function Row({ node, showChats, onGo, onDetail }: { node: OrgNode; showChats: boolean; onGo: () => void; onDetail: () => void }) {
  const needs = nodeNeeds(node);
  const below = hasLevelBelow(node, showChats);
  const chatCount = node.chats.length + node.moreChats;
  return (
    <div data-org-row={node.id} className="flex min-w-0 items-center gap-1 rounded-xl border border-border bg-panel pr-1.5">
      <button type="button" onClick={below ? onGo : onDetail} data-org-row-open={below ? "level" : "detail"} className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 p-2.5 text-left">
        <OrgAvatar node={node} size={node.kind === "chat" ? "sm" : "md"} />
        <span className="min-w-0 flex-1">
          <b className="block truncate text-[13px] font-semibold">{node.name}</b>
          {node.subtitle && node.subtitle !== node.name && <i className="block truncate text-[11px] not-italic text-text-2">{node.subtitle}</i>}
          <span className="mt-1 flex min-w-0 items-center gap-2">
            <StateLine node={node} />
            {node.schedules > 0 && <span className="inline-flex items-center gap-0.5 text-[10.5px] text-text-3"><CalendarClock aria-hidden className="size-3" />{node.schedules}</span>}
            {node.kind !== "chat" && chatCount > 0 && <span className="inline-flex items-center gap-0.5 text-[10.5px] text-text-3"><MessageSquare aria-hidden className="size-3" />{chatCount}</span>}
          </span>
        </span>
        {needs > 0 && <span aria-label={`${needs} waiting on you`} className="grid h-[17px] min-w-[17px] place-items-center rounded-full bg-error px-1 text-[10px] font-bold text-white">{needs}</span>}
        {below && <ChevronRight aria-hidden className="size-4 shrink-0 text-text-3" />}
      </button>
      <button type="button" className={ICON_BUTTON} aria-label={`Details of ${node.name}`} data-org-row-details="" onClick={onDetail}><Info /></button>
    </div>
  );
}

export function OrgPhoneLevels({ model, path, onPath, showChats, onShowChats, onDetail, onDialog, actions }: {
  model: OrgTreeModel;
  path: string[];
  onPath: (path: string[]) => void;
  showChats: boolean;
  onShowChats: (v: boolean) => void;
  onDetail: (id: string) => void;
  onDialog: (d: OrgDialog) => void;
  actions: OrgActions;
}) {
  const level = levelAt(model, path, showChats);
  const { current } = level;
  const total = current.reports.length + level.chats.length;
  const project = current.projectName ?? undefined;
  const needs = nodeNeeds(current);

  return (
    <div data-org-phone="" className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-3 pb-4 pt-2.5">
      <nav aria-label="Level" className="flex flex-wrap items-center gap-x-1 gap-y-0.5 text-xs text-text-2">
        {level.path.length > 0 && (
          <button type="button" className={cn(ICON_BUTTON, "mr-1")} aria-label="Up one level" data-org-up="" onClick={() => onPath(ascend(level.path))}><ArrowLeft /></button>
        )}
        {level.crumbs.map((c, i) => {
          const last = i === level.crumbs.length - 1;
          return (
            <span key={c.id} className="inline-flex min-w-0 max-w-[45%] items-center gap-1">
              {i > 0 && <ChevronRight aria-hidden className="size-3 shrink-0 text-text-3" />}
              {last ? <b className="truncate font-semibold text-foreground">{c.name}</b>
                : <button type="button" className={cn("inline-flex cursor-pointer items-center truncate rounded-full px-2 hover:bg-surface-hover", TEXT_CONTROL_HEIGHT)} onClick={() => onPath(level.path.slice(0, i))}>{c.name}</button>}
            </span>
          );
        })}
      </nav>

      <section data-org-focus={current.id} className="rounded-2xl border border-primary bg-panel p-3 ring-[3px] ring-accent-wash">
        <div className="flex items-center gap-2.5">
          <OrgAvatar node={current} size="lg" />
          <div className="min-w-0 flex-1">
            <b className="block truncate text-sm font-semibold">{current.name}</b>
            {current.subtitle && <span className="block truncate text-xs text-text-2">{current.subtitle}</span>}
          </div>
          <KindBadge kind={current.kind} />
        </div>
        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-text-3">
          <StateLine node={current} />
          {current.schedules > 0 && <span className="inline-flex items-center gap-0.5"><CalendarClock aria-hidden className="size-3" />{current.schedules}</span>}
          {needs > 0 && <span className="text-error-ink">{needs} waiting on you</span>}
        </div>
        <div className="mt-2.5 flex flex-wrap gap-1.5">
          <button type="button" className={PRIMARY_BUTTON} onClick={() => actions.openChat(current)}><ExternalLink />{current.kind === "assistant" ? "Open Assistant" : "Open chat"}</button>
          <button type="button" className={TEXT_BUTTON} data-org-action="add-subordinate"
            onClick={() => onDialog({ kind: "add", project, superiorSessionId: current.kind === "assistant" ? undefined : current.id })}><UserPlus />{current.kind === "assistant" ? "Add agent" : "Add"}</button>
          {current.kind !== "assistant" && <button type="button" className={TEXT_BUTTON} data-org-action="details" onClick={() => onDetail(current.id)}><Info />Details</button>}
        </div>
      </section>

      <div className="flex items-center gap-2">
        <h3 className="text-[10.5px] font-semibold uppercase tracking-wider text-text-3">Reports · {total}</h3>
        <span className="flex-1" />
        <span role="group" aria-label="What to list" className="inline-flex overflow-hidden rounded-full border border-border text-[11px]">
          {([false, true] as const).map((v) => (
            <button key={String(v)} type="button" aria-pressed={showChats === v} data-org-chats-toggle={v ? "with" : "agents"} onClick={() => onShowChats(v)}
              className={cn("h-[26px] cursor-pointer px-2.5", showChats === v ? "bg-accent-wash text-foreground" : "text-text-2")}>
              {v ? "With chats" : "Agents"}
            </button>
          ))}
        </span>
      </div>

      {total === 0 && <p className="py-6 text-center text-xs text-text-3">Nothing reports to {current.name} yet.</p>}
      <div className="flex flex-col gap-1.5">
        {level.groups.map((g) => (
          <div key={g.department?.id ?? "none"} className="flex flex-col gap-1.5" data-org-group={g.department?.id ?? "none"}>
            {g.department && <div className="mt-1 flex items-center gap-1 text-[10.5px] font-semibold text-info"><FolderTree aria-hidden className="size-3" />{g.department.name}</div>}
            {g.nodes.map((n) => <Row key={n.id} node={n} showChats={showChats} onGo={() => onPath(descend(level.path, n.id))} onDetail={() => onDetail(n.id)} />)}
          </div>
        ))}
        {level.chats.length > 0 && <div className="mt-1 text-[10.5px] font-semibold text-text-3">Chats</div>}
        {level.chats.map((n) => <Row key={n.id} node={n} showChats={false} onGo={() => onDetail(n.id)} onDetail={() => onDetail(n.id)} />)}
        {showChats && current.moreChats > 0 && <p className="text-[11px] text-text-3">+{current.moreChats} more chats</p>}
      </div>
    </div>
  );
}
