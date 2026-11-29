/**
 * The chart's controls: the project filter (chips on a desktop, a select on a phone), the toggles
 * for chats and archived agents, Departments and Add agent, and one line saying how big the team is.
 */
import { Archive, FolderTree, MessageSquare, UserPlus } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { CHIP, PRIMARY_BUTTON, TEXT_BUTTON } from "@/components/schedules/schedules-ui";
import type { OrgTreeCounts } from "@/lib/org/org-tree";
import { cn } from "@/lib/utils";

export interface OrgToolbarProps {
  phone: boolean;
  projects: Array<{ name: string; count: number }>;
  project: string | null;
  onProject: (name: string | null) => void;
  showChats: boolean;
  onShowChats: (v: boolean) => void;
  showArchived: boolean;
  onShowArchived: (v: boolean) => void;
  counts: OrgTreeCounts;
  onAdd: () => void;
  onDepartments: () => void;
}

export function OrgChartToolbar(p: OrgToolbarProps) {
  const total = p.projects.reduce((n, x) => n + x.count, 0);
  const picker = p.phone ? (
    <select aria-label="Project" data-org-project-select="" value={p.project ?? ""} onChange={(e) => p.onProject(e.target.value || null)}
      className={cn("min-w-0 max-w-[160px] cursor-pointer rounded-md border border-border bg-bg px-2 text-xs text-foreground", TEXT_CONTROL_HEIGHT)}>
      <option value="">All projects</option>
      {p.projects.map((x) => <option key={x.name} value={x.name}>{x.name}</option>)}
    </select>
  ) : (
    <>
      <button type="button" className={CHIP} aria-pressed={p.project === null} data-org-project="" onClick={() => p.onProject(null)}>All <span className="text-[10.5px] text-text-3">{total}</span></button>
      {p.projects.map((x) => (
        <button key={x.name} type="button" className={CHIP} aria-pressed={p.project === x.name} data-org-project={x.name} onClick={() => p.onProject(x.name)}>
          {x.name} <span className="text-[10.5px] text-text-3">{x.count}</span>
        </button>
      ))}
    </>
  );
  const toggles = (
    <>
      {!p.phone && <button type="button" className={CHIP} aria-pressed={p.showChats} data-org-toggle="chats" onClick={() => p.onShowChats(!p.showChats)}><MessageSquare className="size-3" />Chats</button>}
      <button type="button" className={CHIP} aria-pressed={p.showArchived} data-org-toggle="archived" onClick={() => p.onShowArchived(!p.showArchived)}><Archive className="size-3" />Archived</button>
    </>
  );
  return (
    <div data-org-toolbar="" className={cn("flex flex-wrap items-center gap-1.5 px-3 pb-2 pt-2.5", p.phone && "px-2.5")}>
      {picker}
      {toggles}
      <span className="flex-1" />
      <button type="button" className={TEXT_BUTTON} data-org-action="departments" onClick={p.onDepartments}><FolderTree />Departments</button>
      <button type="button" className={PRIMARY_BUTTON} data-org-action="add-agent" onClick={p.onAdd}><UserPlus />Add agent</button>
      <p data-org-summary="" className="basis-full text-[11.5px] text-text-2">
        <b className="font-semibold text-foreground">{p.counts.members}</b> member{p.counts.members === 1 ? "" : "s"}
        {" · "}<b className="font-semibold text-foreground">{p.counts.working}</b> working
        {p.counts.needs > 0 && <span className="text-error-ink">{" · "}<b className="font-semibold">{p.counts.needs}</b> waiting on you</span>}
      </p>
    </div>
  );
}
