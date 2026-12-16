/** Shared count display. Long-press exposes the desktop explanation on touch screens. */
import { useEffect, useRef } from "react";
import { BellRing, FileText, MessageSquare } from "@/lib/icons";
import { toast } from "sonner";
import { useAssistantWaitingParts } from "@/stores/assistant-waiting-store";

export function waitingCountLabel(decisions: number, reports: number, replies = 0): string {
  return `Needs decision: ${decisions} · Unread reports: ${reports} (done or failed, not expired)${replies ? ` \u00b7 Reply requests: ${replies}` : ""}`;
}

export function WaitingCounts({ decisions, reports, replies = 0, compact: _compact = false, totalBadge = false }: { decisions: number; reports: number; replies?: number; compact?: boolean; totalBadge?: boolean }) {
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const explained = useRef(false);
  const cancel = () => { clearTimeout(timer.current); };
  useEffect(() => cancel, []);
  const label = waitingCountLabel(decisions, reports, replies);
  return (
    <span className="inline-flex items-center gap-1 whitespace-nowrap tabular-nums" data-waiting-split=""
      title={label} aria-label={label}
      onTouchStart={() => { cancel(); explained.current = false; timer.current = setTimeout(() => { explained.current = true; toast.info(label); }, 500); }}
      onClickCapture={(event) => { if (explained.current) { event.preventDefault(); event.stopPropagation(); explained.current = false; } }}
      onTouchEnd={cancel} onTouchCancel={cancel} onTouchMove={cancel}>
      {totalBadge && <span className="rounded bg-accent-wash px-1 text-[10px] font-semibold">{decisions + reports + replies}</span>}
      {!totalBadge && decisions > 0 && <span className="inline-flex shrink-0 items-center gap-0.5 rounded bg-accent-wash px-1 text-[10px] font-semibold text-primary"><BellRing className="size-3" aria-hidden /><span data-waiting-decisions={decisions}>{decisions}</span></span>}
      {!totalBadge && replies > 0 && <span className="inline-flex items-center gap-0.5 text-primary"><MessageSquare className="size-3" /><span data-waiting-replies={replies}>{replies}</span></span>}
      {!totalBadge && reports > 0 && <span className="inline-flex shrink-0 items-center gap-0.5 rounded px-1 text-[10px] text-text-secondary"><FileText className="size-3" aria-hidden /><span data-waiting-reports={reports}>{reports}</span></span>}
    </span>
  );
}

export function AssistantWaitingCounts({ project }: { project?: string | null }) {
  return <WaitingCounts {...useAssistantWaitingParts(project)} />;
}
