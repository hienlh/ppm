import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, Check, Loader2 } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { applyOpenCardResult, useOpenCards, waitingSplit, resyncOpenCards } from "@/stores/assistant-open-cards-store";
import { useAssistantWaitingParts } from "@/stores/assistant-waiting-store";
import { cardReplyTarget } from "@/stores/assistant-card-reply-store";
import type { AssistantCard as Card } from "../../../../shared/assistant-cards";
import { AssistantCard } from "../cards/assistant-card";
import { CardReplyHostContext } from "../cards/card-reply-host";
import { CardReplyBar } from "../cards/card-reply-bar";
import { CardWindowContext } from "../cards/card-window-context";
import { WaitingCounts } from "../waiting-counts";
import { WAITING_FILTERS, waitingKind, waitingView, type WaitingKind } from "./window-model";
import { WaitingDismissReports } from "./waiting-dismiss-reports";
import { toast } from "sonner";
import { restoreAssistantCard } from "@/lib/assistant-cards-api";
import { isReportCard, useOpenCardsStore } from "@/stores/assistant-open-cards-store";
import { resyncAssistantWaiting } from "@/stores/assistant-waiting-store";

export function WaitingWindow({ metadata }: { metadata?: Record<string, unknown> }) {
  const all = useOpenCards();
  const loadError = useOpenCardsStore(s => s.error);
  const totals = useAssistantWaitingParts();
  const [project, setProject] = useState<string | null>(null);
  const [kind, setKind] = useState<WaitingKind | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [showCard, setShowCard] = useState(false);
  const [reply, setReply] = useState<string | null>(null);
  const lastIndex = useRef(0);
  const closeReply = useCallback(() => setReply(null), []);
  const host = useMemo(() => ({ replyTo: (card: Card) => setReply(id => id === card.id ? null : card.id), inManagerChat: true }), []);
  useEffect(() => {
    setProject(typeof metadata?.waitingProject === "string" ? metadata.waitingProject : null);
    setKind(waitingKind(metadata?.waitingKind));
    setSelected(typeof metadata?.waitingCard === "string" ? metadata.waitingCard : null);
    setShowCard(Boolean(metadata?.waitingCard));
    setReply(null); lastIndex.current = 0;
  }, [metadata?.waitingRequest]);
  const scoped = waitingView(all ?? [], project, null);
  const rows = waitingView(all ?? [], project, kind);
  let index = rows.findIndex(c => c.id === selected);
  if (index < 0) index = Math.min(lastIndex.current, rows.length - 1);
  lastIndex.current = Math.max(index, 0);
  const current = rows[index];
  useEffect(() => setReply(null), [current?.id]);
  const projects = [...new Set((all ?? []).map(c => c.projectName).filter((p): p is string => p !== null))].sort();
  const changed = useCallback((card: Card) => {
    applyAssistantCard(card); applyOpenCardResult(card);
  }, []);
  const reportDismissed = useCallback((card: Card) => {
    if (card.status === "dismissed" && isReportCard(card)) toast.success("Report dismissed", { action: {
      label: "Undo", onClick: () => {
        void restoreAssistantCard(card.id).then(({ card: restored }) => {
          applyAssistantCard(restored); applyOpenCardResult(restored); resyncAssistantWaiting();
        }).catch(error => toast.error("Could not restore report", { description: String(error) }));
      },
    } });
  }, []);
  const resetSelection = () => { setSelected(null); lastIndex.current = 0; setReply(null); setShowCard(false); };
  const chip = (active: boolean) => cn(TEXT_BUTTON, "inline-flex items-center transition-colors can-hover:hover:bg-panel-2", active ? "bg-accent-wash text-text" : "text-text-secondary");
  return <section className="flex h-full min-h-0 flex-col bg-bg" data-waiting-window="">
    <header className="flex h-12 shrink-0 items-center gap-3 border-b border-border-soft px-4"><h1 className="text-sm font-semibold">Waiting on you</h1><WaitingCounts {...totals} compact /></header>
    <div className="flex min-h-0 flex-1">
      <aside className={cn("flex min-h-0 w-full flex-col bg-panel md:w-[360px] md:shrink-0 md:border-r md:border-border-soft", showCard && current && "max-md:hidden")}>
        <div className="space-y-2 px-3 pb-2 pt-3">
          <nav className="flex flex-wrap gap-1" aria-label="Project filters">
            {[null, ...projects].map(p => <button key={p ?? "all"} className={chip(project === p)} aria-pressed={project === p} onClick={() => { setProject(project === p ? null : p); resetSelection(); }}>
              {p ?? "All projects"}<WaitingCounts {...waitingSplit(waitingView(all ?? [], p, null))} compact />
            </button>)}
          </nav>
          <nav className="flex flex-wrap gap-1" aria-label="Kind filters">
            {(Object.entries(WAITING_FILTERS) as [WaitingKind, string][]).map(([k, label]) => <button key={k} className={chip(kind === k)} aria-pressed={kind === k} onClick={() => { setKind(kind === k ? null : k); resetSelection(); }}>
              {label}<WaitingCounts {...waitingSplit(waitingView(scoped, null, k))} compact />
            </button>)}
          </nav>
        </div>
        <div className="flex min-h-8 shrink-0 items-center justify-between px-5 text-[11px] text-text-secondary">
          <span>{kind === "reports" ? project ?? "All projects" : `${rows.length} waiting`}</span>
          {kind === "reports" && <WaitingDismissReports project={project} disabled={!rows.length} />}
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-3" data-waiting-list="">
          {loadError && <p role="alert" className="p-3 text-xs text-error">{loadError}<button className={chip(false)} onClick={resyncOpenCards}>Retry</button></p>}
          {all === null ? <p className="flex items-center gap-2 p-3 text-xs text-text-secondary"><Loader2 className="size-3 animate-spin" />Loading…</p> : rows.map(c => <button key={c.id} className={cn("my-px block w-full rounded-md px-3 py-3 text-left can-hover:hover:bg-panel-2", current?.id === c.id && "bg-accent-wash")} aria-current={current?.id === c.id} onClick={() => { setSelected(c.id); setShowCard(true); setReply(null); }} data-waiting-item={c.id}>
            <span className="block truncate text-[13px] font-medium">{c.title}</span><span className="mt-1 block truncate text-[11px] text-text-secondary">{c.projectName ?? "PPM"} · {c.kind.replaceAll("_", " ")} · {new Date(c.createdAt).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}</span>
          </button>)}
          {all !== null && !rows.length && <div className="p-6 text-center"><Check className="mx-auto mb-3 size-5 text-success" /><p>Nothing waiting</p><button className={chip(false)} onClick={() => { setProject(null); setKind(null); resyncOpenCards(); }}>View all waiting</button></div>}
        </div>
      </aside>
      <main className={cn("flex min-h-0 min-w-0 flex-1 flex-col", (!showCard || !current) && "max-md:hidden")}>
        {current ? <><div className="flex h-10 shrink-0 items-center justify-between px-4 text-[11px] text-text-secondary"><button className={cn(TEXT_BUTTON, "inline-flex items-center md:hidden")} onClick={() => setShowCard(false)}><ArrowLeft className="size-3.5" />Back</button><span className="max-md:hidden">{kind ? WAITING_FILTERS[kind] : "Waiting on you"}</span><span>{index + 1} of {rows.length}</span></div>
          <div className="min-h-0 flex-1" key={current.id} data-waiting-detail={current.id}><CardReplyHostContext.Provider value={host}><CardWindowContext.Provider value={{ onReportDismissed: reportDismissed, reply: reply === current.id ? <CardReplyBar target={cardReplyTarget(current)} onClose={closeReply} onCard={changed} compact /> : null }}><AssistantCard card={current} onCard={changed} /></CardWindowContext.Provider></CardReplyHostContext.Provider></div></> : <div className="grid flex-1 place-content-center text-center"><Check className="mx-auto mb-4 size-5 text-success" /><h2 className="text-lg font-semibold">{loadError ? "Could not load cards" : all === null ? "Loading..." : "Nothing waiting"}</h2>{!loadError && all !== null && <p className="mt-2 text-xs text-text-secondary">You’re all caught up.</p>}</div>}
      </main>
    </div>
  </section>;
}
