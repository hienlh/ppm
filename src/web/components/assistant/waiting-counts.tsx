/** Shared count display. Long-press exposes the desktop explanation on touch screens. */
import { useEffect, useRef } from "react";
import { toast } from "sonner";
import { useAssistantWaitingParts } from "@/stores/assistant-waiting-store";

export function waitingCountLabel(decisions: number, reports: number): string {
  return `Needs decision: ${decisions} · Unread reports: ${reports} (done or failed, not expired)`;
}

export function WaitingCounts({ decisions, reports, compact = false }: { decisions: number; reports: number; compact?: boolean }) {
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const explained = useRef(false);
  const cancel = () => { clearTimeout(timer.current); };
  useEffect(() => cancel, []);
  const label = waitingCountLabel(decisions, reports);
  return (
    <span className="inline-flex items-center gap-1 whitespace-nowrap tabular-nums" data-waiting-split=""
      title={label} aria-label={label}
      onTouchStart={() => { cancel(); explained.current = false; timer.current = setTimeout(() => { explained.current = true; toast.info(label); }, 500); }}
      onClickCapture={(event) => { if (explained.current) { event.preventDefault(); event.stopPropagation(); explained.current = false; } }}
      onTouchEnd={cancel} onTouchCancel={cancel} onTouchMove={cancel}>
      {(!compact || decisions > 0) && <span className={compact ? "rounded bg-accent-wash px-1 text-[10px] font-semibold text-primary" : "font-semibold text-primary"} data-waiting-decisions={decisions}>{decisions}</span>}
      {!compact && <span aria-hidden className="text-text-subtle">·</span>}
      {(!compact || reports > 0) && <span className={compact ? "rounded bg-panel-2 px-1 text-[10px] text-text-secondary" : "text-text-secondary"} data-waiting-reports={reports}>{reports}</span>}
    </span>
  );
}

export function AssistantWaitingCounts({ project }: { project?: string | null }) {
  return <WaitingCounts {...useAssistantWaitingParts(project)} />;
}
