import { CheckCircle2, Loader2 } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { WaitingDismissReports } from "./waiting-dismiss-reports";
import { WaitingRow } from "./waiting-row";
import type { WaitingLayout } from "./waiting-layout";
import { WAITING_SORTS, type WaitingSort } from "./waiting-sort";
import { Kbd } from "./waiting-kbd";
import { WAITING_FILTERS, type WaitingKind } from "./window-model";
import { actCap, isExtraKind, keyCap, READ_KEY, REPLY_KEY, sendModifier, TYPE_FILTERS, type WaitingGroup } from "./waiting-inbox-model";

const CHIP = `${TEXT_CONTROL_HEIGHT} inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full border px-2.5 text-[11.5px] font-medium transition-colors`;
/** The keys the inbox answers to, as the foot of the list shows them (the mapping is `waitingShortcut`'s). */
export const WAITING_HINTS: ReadonlyArray<readonly [string[], string]> = [[["↑", "↓"], "move"], [["1", "9"], "choose"], [[actCap("approve")], "approve"], [[actCap("decline")], "deny"], [["↵"], "send it"], [["Esc"], "cancel"], [[keyCap(READ_KEY)], "read"], [[keyCap(REPLY_KEY)], "reply"], [[actCap("changes")], "changes"], [[actCap("dismiss")], "dismiss"], [[actCap("snooze")], "snooze"], [[actCap("chat")], "chat"], [[`${sendModifier()}`, "↵"], "send answers"]];
const COUNT = "text-[10.5px] font-medium tabular-nums text-text-secondary";

/**
 * The left pane: a segmented control (All / Needs answer / Reports), one chip per project, then the
 * requests in groups. On a phone it is a screen of its own; on a desktop it is 340px beside the
 * detail, with the keys it answers to written under the list.
 */
/**
 * The pane's box by the window's layout (waiting-layout.ts): the whole width in a narrow window (a screen of its own),
 * 340px beside the request in a wide one, and in a medium one the full list opens over the request from its rail.
 */
const PANE: Record<WaitingLayout, string> = {
  narrow: "w-full",
  wide: "w-[340px] shrink-0 border-r border-border-soft",
  medium: "absolute inset-y-0 left-0 z-30 w-[min(340px,100%)] border-r border-border-soft shadow-xl",
};

export function WaitingListPane({ layout = "wide", loaded, error, groups, sort, onSort, total, project, kind, projects, projectCounts, typeCounts, currentId, unread, now, hidden, onType, onProject, onKind, onSelect, onReset, onRetry, footer }: {
  /** Drawn under the requests, inside the scrolling list: the "Snoozed" section. */
  footer?: React.ReactNode;
  layout?: WaitingLayout;
  loaded: boolean; error?: string | null; groups: WaitingGroup[]; sort: WaitingSort; onSort: (sort: WaitingSort) => void; total: number;
  project: string | null; kind: WaitingKind | null; projects: string[];
  projectCounts: Record<string, number>; typeCounts: Record<(typeof TYPE_FILTERS)[number]["id"], number>;
  currentId: string | undefined; unread: ReadonlySet<string>; now: number; hidden: boolean;
  onType: (kind: WaitingKind | null) => void; onProject: (project: string | null) => void; onKind: (kind: WaitingKind | null) => void;
  onSelect: (card: AssistantCard) => void; onReset: () => void; onRetry: () => void;
}) {
  const filtered = project !== null || kind !== null;
  return (
    <aside className={cn("flex min-h-0 flex-col bg-bg", PANE[layout], layout === "narrow" && hidden && "hidden")} aria-label="Requests" data-waiting-pane={layout}>
      <div className="flex shrink-0 flex-col gap-2 px-3 pb-1.5 pt-2.5" data-waiting-filters="">
        <div role="tablist" aria-label="Kind filters" className="flex gap-0.5 rounded-[9px] border border-border-soft p-0.5">
          {TYPE_FILTERS.map(t => {
            const on = isExtraKind(kind) ? false : kind === t.kind;
            return <button key={t.id} type="button" role="tab" aria-selected={on} onClick={() => onType(t.kind)}
              className={cn(TEXT_CONTROL_HEIGHT, "inline-flex flex-1 items-center justify-center gap-1.5 rounded-[7px] text-xs font-medium transition-colors", on ? "bg-panel text-text shadow-[0_0_0_1px_var(--border),0_1px_2px_rgb(0_0_0/0.06)]" : "text-text-secondary can-hover:hover:text-text")}>
              {t.label}<span className={COUNT}>{typeCounts[t.id]}</span>
            </button>;
          })}
        </div>
        <nav aria-label="Project filters" className="-mx-3 flex gap-1.5 overflow-x-auto px-3 [scrollbar-width:none]">
          {[null, ...projects].map(p => {
            const on = project === p;
            return <button key={p ?? "all"} type="button" aria-pressed={on} onClick={() => onProject(on ? null : p)}
              className={cn(CHIP, on ? "border-border bg-panel text-text" : "border-border-soft text-text-secondary can-hover:hover:border-border can-hover:hover:text-text")}>
              {p ?? "All projects"}{p !== null && <span className={COUNT}>{projectCounts[p] ?? 0}</span>}
            </button>;
          })}
          {kind !== null && isExtraKind(kind) && (
            <button type="button" aria-pressed onClick={() => onKind(null)} className={cn(CHIP, "border-border bg-panel text-text")} title="Show every kind again">
              {WAITING_FILTERS[kind]}<span aria-hidden className="text-text-secondary">×</span>
            </button>
          )}
        </nav>
        <div className="flex items-center justify-between gap-2">
          <label className="inline-flex items-center gap-1.5 text-[11.5px] text-text-secondary">
            Sort
            <select aria-label="Sort requests" value={sort} onChange={e => onSort(e.target.value as WaitingSort)} data-waiting-sort=""
              className={cn(TEXT_CONTROL_HEIGHT, "rounded-full border border-border-soft bg-panel px-2 text-[11.5px] font-medium text-text")}>
              {WAITING_SORTS.map(s => <option key={s.id} value={s.id}>{s.label}</option>)}
            </select>
          </label>
          {kind === "reports" && <WaitingDismissReports project={project} disabled={!total} />}
        </div>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-2 [scrollbar-width:thin]" data-waiting-list="">
        {error && <p role="alert" className="flex items-center gap-2 p-3 text-xs text-error-ink">{error}<button type="button" className={`${TEXT_BUTTON} border border-border`} onClick={onRetry}>Retry</button></p>}
        {!loaded && !error && <p className="flex items-center gap-2 p-3 text-xs text-text-secondary"><Loader2 className="size-3 animate-spin" />Loading…</p>}
        {groups.map(g => (
          <section key={g.id} aria-label={g.label} data-waiting-group={g.id}>
            {g.id !== "all" && <h3 className="mx-1.5 mb-1 mt-2.5 flex items-center gap-1.5 text-[10.5px] font-semibold uppercase tracking-[0.06em] text-text-secondary">{g.label}<span className="tracking-normal tabular-nums">{g.rows.length}</span></h3>}
            {g.rows.map(c => <WaitingRow key={c.id} card={c} selected={c.id === currentId} unread={unread.has(c.id)} now={now} onSelect={() => onSelect(c)} />)}
          </section>
        ))}
        {loaded && !groups.length && (
          <div className="flex flex-col items-center gap-2 px-4 py-12 text-[12.5px] text-text-secondary">
            <CheckCircle2 className="size-6 text-success" />
            <p>{filtered ? "Nothing matches these filters." : "Nothing waiting."}</p>
            {filtered && <button type="button" className={`${TEXT_BUTTON} border border-border bg-panel text-text`} onClick={onReset}>Show everything</button>}
          </div>
        )}
        {footer}
      </div>
      <p className="hidden shrink-0 flex-wrap items-center gap-x-2.5 gap-y-1.5 border-t border-border-soft px-3.5 py-2 text-[11px] text-text-secondary @[40rem]/win:flex" data-waiting-hint="">
        {WAITING_HINTS.map(([keys, label]) => <span key={label} className="inline-flex items-center gap-1 whitespace-nowrap">{keys.map((k, i) => <span key={k} className="inline-flex items-center gap-1">{i > 0 && keys[0] === "1" && "–"}<Kbd readable>{k}</Kbd></span>)}{label}</span>)}
      </p>
    </aside>
  );
}
