/** Shared count display. Long-press exposes the desktop explanation on touch screens. */
import { useEffect, useRef } from "react";
import { toast } from "sonner";
import { useAssistantWaitingParts } from "@/stores/assistant-waiting-store";

export function waitingCountLabel(decisions: number, reports: number): string {
  return `Needs decision: ${decisions} · Unread reports: ${reports} (done or failed, not expired)`;
}

export function WaitingCounts({ decisions, reports }: { decisions: number; reports: number }) {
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
      <span className="font-semibold text-primary" data-waiting-decisions={decisions}>{decisions}</span>
      <span aria-hidden className="text-text-subtle">·</span>
      <span className="text-text-secondary" data-waiting-reports={reports}>{reports}</span>
    </span>
  );
}

export function AssistantWaitingCounts({ project }: { project?: string | null }) {
  return <WaitingCounts {...useAssistantWaitingParts(project)} />;
}
