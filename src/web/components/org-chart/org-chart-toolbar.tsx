/**
 * The chart's controls: the project filter (chips on a desktop, a select on a phone), the toggle for
 * archived agents, the layout toggle (Horizontal / Vertical; on a phone Tree / Levels), Departments
 * and Add agent, one line saying how big the team is — managers and agents counted apart from the
 * chats they started, which are not members — and a legend telling an agent from a chat.
 */
import { Archive, Columns3, FolderTree, IndentIncrease, UserPlus } from "@/lib/icons";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { CHIP, PRIMARY_BUTTON, TEXT_BUTTON } from "@/components/schedules/schedules-ui";
import type { OrgTreeCounts } from "@/lib/org/org-tree";
import type { OrgLayoutPref, OrgLayoutView } from "@/lib/org/org-layout";
import { cn } from "@/lib/utils";
import { OrgAvatar } from "./org-node-parts";

export interface OrgToolbarProps {
  phone: boolean;
  projects: Array<{ name: string; count: number }>;
  project: string | null;
  onProject: (name: string | null) => void;
  showArchived: boolean;
  onShowArchived: (v: boolean) => void;
  counts: OrgTreeCounts;
  layoutPref: OrgLayoutPref;
  layoutView: OrgLayoutView;
  onLayout: (pref: OrgLayoutPref) => void;
  onAdd: () => void;
  onDepartments: () => void;
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

function LayoutToggle({ phone, pref, view, onLayout }: { phone: boolean; pref: OrgLayoutPref; view: OrgLayoutView; onLayout: (p: OrgLayoutPref) => void }) {
  // A phone cannot fit a horizontal tree: its other choice is the level-by-level list.
  const options: Array<{ pref: OrgLayoutPref; label: string; icon: typeof Columns3; on: boolean }> = phone
    ? [
        { pref: "vertical", label: "Tree", icon: IndentIncrease, on: view === "vertical" },
        { pref: "horizontal", label: "Levels", icon: Columns3, on: view === "levels" },
      ]
    : [
        { pref: "horizontal", label: "Horizontal", icon: Columns3, on: view === "horizontal" },
        { pref: "vertical", label: "Vertical", icon: IndentIncrease, on: view === "vertical" },
      ];
  return (
    <span className="inline-flex items-center gap-1.5">
      <span role="group" aria-label="Layout" data-org-layout={view} className={cn("inline-flex overflow-hidden rounded-full border border-border", TEXT_CONTROL_HEIGHT)}>
        {options.map((o) => (
          <button key={o.pref} type="button" aria-pressed={o.on} data-org-layout-option={o.pref}
            // Pressing the one already shown pins it, so a chart that grows does not switch under the reader.
            onClick={() => onLayout(o.pref)}
            className={cn(
              "inline-flex cursor-pointer items-center gap-1 border-l border-border px-2.5 text-xs first:border-l-0 [&_svg]:size-3.5",
              o.on ? "bg-accent-wash font-medium text-foreground" : "text-text-2 hover:bg-surface-hover",
            )}>
            <o.icon aria-hidden />{o.label}
          </button>
        ))}
      </span>
      {pref === "auto" && !phone && <span data-org-layout-auto="" className="text-[10.5px] text-text-3" title="Vertical once the chart is crowded; press a layout to keep it">auto</span>}
    </span>
  );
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
  return (
    <div data-org-toolbar="" className={cn("flex flex-wrap items-center gap-1.5 px-3 pb-2 pt-2.5", p.phone && "px-2.5")}>
      {picker}
      <button type="button" className={CHIP} aria-pressed={p.showArchived} data-org-toggle="archived" onClick={() => p.onShowArchived(!p.showArchived)}><Archive className="size-3" />Archived</button>
      <LayoutToggle phone={p.phone} pref={p.layoutPref} view={p.layoutView} onLayout={p.onLayout} />
      <span className="flex-1" />
      <button type="button" className={TEXT_BUTTON} data-org-action="departments" onClick={p.onDepartments}><FolderTree />Departments</button>
      <button type="button" className={PRIMARY_BUTTON} data-org-action="add-agent" onClick={p.onAdd}><UserPlus />Add agent</button>
      <p data-org-summary="" className="basis-full text-[11.5px] text-text-2">
        <b className="font-semibold text-foreground">{p.counts.managers}</b> {p.counts.managers === 1 ? "manager" : "managers"}
        {" · "}<b className="font-semibold text-foreground">{p.counts.agents}</b> {p.counts.agents === 1 ? "agent" : "agents"}
        {" · "}<b className="font-semibold text-foreground">{p.counts.working}</b> working
        {p.counts.needs > 0 && <span className="text-error-ink">{" · "}<b className="font-semibold">{p.counts.needs}</b> waiting on you</span>}
        {p.counts.chatsInUse > 0 && <span className="text-text-3">{` · ${plural(p.counts.chatsInUse, "chat")} in use`}</span>}
      </p>
      <p data-org-legend="" className="flex basis-full flex-wrap items-center gap-x-3.5 gap-y-1 text-[11px] text-text-2">
        <span className="inline-flex items-center gap-1.5"><span className="inline-flex scale-75"><OrgAvatar node={{ kind: "agent", icon: "bot" }} /></span>Agent: a lasting role</span>
        <span className="inline-flex items-center gap-1.5"><OrgAvatar node={{ kind: "chat", icon: null }} size="sm" />Chat: one-off work it started, not an agent</span>
      </p>
    </div>
  );
}
