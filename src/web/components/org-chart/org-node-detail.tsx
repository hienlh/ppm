/**
 * The detail of one node, the same body in the desktop side panel and the phone's bottom sheet:
 * role, who it reports to, department, state, the task it is on, schedules, who created it and
 * the chats it started, with the actions a node allows. Every write goes to `/api/org`; the server
 * checks the rules again, so the buttons only hide what is certain to be refused.
 */
import type { ReactNode } from "react";
import { Archive, CalendarClock, ExternalLink, ListTodo, Pencil, ScrollText, Trash2, Undo2, UserPlus } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_BUTTON, PRIMARY_BUTTON, TEXT_BUTTON } from "@/components/schedules/schedules-ui";
import type { OrgNode, OrgTreeModel } from "@/lib/org/org-tree";
import type { OrgDialog } from "./org-dialog-types";
import { KindBadge, OrgAvatar, StateLine } from "./org-node-parts";
import type { OrgActions } from "./use-org-actions";

const LABEL = "text-[10.5px] font-semibold uppercase tracking-wider text-text-3";

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid grid-cols-[88px_minmax(0,1fr)] items-start gap-2 py-1.5 text-xs">
      <dt className="text-text-3">{label}</dt>
      <dd className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-foreground">{children}</dd>
    </div>
  );
}

/** A small icon button (24px, 22px on a phone) that opens the form changing one field. */
const ChangeButton = ({ onClick, label }: { onClick: () => void; label: string }) => (
  <button type="button" aria-label={label} title={label} onClick={onClick} className={ICON_BUTTON}><Pencil /></button>
);

/** Who made the node: the user, the Assistant or a chat; for a plain chat, who started it. */
function createdBy(node: OrgNode, model: OrgTreeModel): string {
  if (node.kind === "chat") return model.nodes.get(node.parentId ?? "")?.name ?? "A chat";
  const m = node.member;
  if (!m) return node.kind === "assistant" ? "PPM" : "You";
  if (m.createdByKind === "assistant") return "PPM Assistant";
  if (m.createdByKind === "session") return (m.createdBySession && model.nodes.get(m.createdBySession)?.name) || "Another chat";
  return "You";
}

export function OrgNodeDetail({ node, model, actions, onDialog, onSelect, onViewMergedRules }: {
  node: OrgNode;
  model: OrgTreeModel;
  actions: OrgActions;
  onDialog: (d: OrgDialog) => void;
  onSelect: (id: string) => void;
  /** Opens the merged rules of the node; the rules screen provides it. Without one the button is off. */
  onViewMergedRules?: (node: OrgNode) => void;
}) {
  const member = node.member;
  const parent = node.parentId ? model.nodes.get(node.parentId) : undefined;
  const dept = node.departmentId ? model.departments.get(node.departmentId) : undefined;
  const isAgent = node.kind === "agent";
  const canAddUnder = node.kind !== "chat" && !node.archived;
  const project = node.projectName;

  return (
    <div data-org-detail={node.id} className="flex flex-col gap-3">
      <div className="flex items-center gap-2.5">
        <OrgAvatar node={node} size="lg" />
        <div className="min-w-0 flex-1">
          <b className="block truncate text-[15px] font-semibold">{node.name}</b>
          {node.subtitle && <span className="block truncate text-xs text-text-2">{node.subtitle}</span>}
          <span className="mt-1.5 flex flex-wrap gap-1">
            <KindBadge kind={node.kind} />
            {project && <span className="inline-flex h-[17px] items-center rounded-[5px] bg-surface-hover px-[5px] text-[10px] text-text-2">{project}</span>}
            {dept && <span className="inline-flex h-[17px] items-center rounded-[5px] bg-info/12 px-[5px] text-[10px] text-info">{dept.name}</span>}
          </span>
        </div>
      </div>

      <dl className="divide-y divide-border-soft">
        <Row label="State"><StateLine node={node} className="text-xs" /></Row>
        {node.kind !== "assistant" && (
          <Row label={node.kind === "chat" ? "Started by" : "Reports to"}>
            <span className="truncate">{parent?.name ?? "PPM Assistant"}</span>
            {(isAgent || (node.kind === "manager" && member)) && !node.archived && <ChangeButton label="Change superior" onClick={() => onDialog({ kind: "superior", id: node.id })} />}
          </Row>
        )}
        {(isAgent || member) && (
          <Row label="Department">
            <span className="truncate">{dept?.name ?? "None"}</span>
            {isAgent && !node.archived && <ChangeButton label="Change department" onClick={() => onDialog({ kind: "department", id: node.id })} />}
          </Row>
        )}
        <Row label="Current task">
          {node.currentTask ? (
            <button type="button" data-tap-area="" onClick={() => actions.openTask(node)} className="inline-flex min-w-0 cursor-pointer items-center gap-1 text-left hover:underline">
              <ListTodo aria-hidden className="size-3.5 shrink-0 text-text-3" />
              <span className="shrink-0 text-primary">{node.currentTask.ref}</span>
              <span className="truncate">{node.currentTask.title}</span>
            </button>
          ) : <span className="text-text-3">None</span>}
        </Row>
        <Row label="Schedules">
          <span className="inline-flex items-center gap-1"><CalendarClock aria-hidden className="size-3.5 text-text-3" />{node.schedules === 0 ? "None" : `${node.schedules} schedule${node.schedules === 1 ? "" : "s"}`}</span>
        </Row>
        <Row label="Created by"><span className="truncate">{createdBy(node, model)}</span></Row>
      </dl>

      {(node.chats.length > 0 || node.moreChats > 0) && (
        <section>
          <h4 className={cn(LABEL, "mb-1")}>Chats it started · {node.chats.length + node.moreChats}</h4>
          <div className="flex flex-col gap-0.5">
            {node.chats.map((c) => (
              <button key={c.id} type="button" data-tap-area="" onClick={() => onSelect(c.id)} className="flex min-w-0 cursor-pointer items-center gap-2 rounded-md px-1.5 py-1 text-left text-xs hover:bg-surface-hover">
                <OrgAvatar node={c} size="sm" /><span className="min-w-0 flex-1 truncate">{c.name}</span><StateLine node={c} />
              </button>
            ))}
            {node.moreChats > 0 && <span className="px-1.5 text-[11px] text-text-3">+{node.moreChats} more</span>}
          </div>
        </section>
      )}

      <div className="flex flex-wrap gap-1.5">
        <button type="button" className={PRIMARY_BUTTON} data-org-action="open-chat" onClick={() => actions.openChat(node)}>
          <ExternalLink />{node.kind === "assistant" ? "Open Assistant" : "Open chat"}
        </button>
        {canAddUnder && (
          <button type="button" className={TEXT_BUTTON} data-org-action="add-subordinate"
            onClick={() => onDialog({ kind: "add", project: project ?? undefined, superiorSessionId: node.kind === "assistant" ? undefined : node.id })}>
            <UserPlus />{node.kind === "assistant" ? "Add agent" : "Add subordinate"}
          </button>
        )}
        {node.kind === "chat" && project && (
          <button type="button" className={TEXT_BUTTON} data-org-action="turn-into-agent"
            onClick={() => onDialog({ kind: "add", project, sessionId: node.id, superiorSessionId: node.parentId ?? undefined, title: node.name, providerId: node.providerId ?? undefined })}>
            <UserPlus />Turn into agent
          </button>
        )}
      </div>

      {(isAgent || (node.kind === "manager" && member)) && (
        <div className="flex flex-wrap gap-1.5 border-t border-border-soft pt-3">
          <button type="button" className={TEXT_BUTTON} data-org-action="edit-profile" onClick={() => onDialog({ kind: "profile", id: node.id })}><Pencil />Edit title and icon</button>
          {isAgent && (node.archived
            ? <button type="button" className={TEXT_BUTTON} data-org-action="restore" onClick={() => void actions.restore(node)}><Undo2 />Restore</button>
            : <button type="button" className={TEXT_BUTTON} data-org-action="archive" onClick={() => void actions.archive(node)}><Archive />Archive</button>)}
          <button type="button" className={cn(TEXT_BUTTON, "text-error-ink")} data-org-action="remove-role" onClick={() => onDialog({ kind: "remove", id: node.id })}><Trash2 />Remove role</button>
          <button type="button" disabled={!onViewMergedRules} className={TEXT_BUTTON} data-org-action="merged-rules" onClick={() => onViewMergedRules?.(node)}><ScrollText />View merged rules</button>
          {!onViewMergedRules && <p className="basis-full text-[11px] text-text-3" data-org-merged-rules-note="">The merged rules view arrives with the rules screen.</p>}
        </div>
      )}
    </div>
  );
}
