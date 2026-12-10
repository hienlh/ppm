/**
 * The small "AI-approved" mark under a tool card: Smart's judge let this call run without asking
 * the user. Tapping it shows the judge's reason. Nothing else (no rule to review) — the judge's
 * verdicts are not rules the user made.
 */
import { useState } from "react";
import { Sparkles } from "@/lib/icons";
import { cn } from "@/lib/utils";
import type { AutoApprovedEvent } from "../../../shared/remembered-approvals";

export function AiApprovedMark({ event }: { event: AutoApprovedEvent }) {
  const [open, setOpen] = useState(false);
  const reason = event.reason || event.label;
  return (
    <div className="flex flex-col items-start gap-1 pl-1 pt-0.5" data-ai-approved={event.requestId}>
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
        title={reason}
        className={cn(
          "inline-flex h-6 items-center gap-1 rounded-full border border-accent-2/30 bg-accent-2/10 px-2 text-[11px] font-medium text-accent-2",
          "max-md:h-[22px] can-hover:hover:bg-accent-2/15",
        )}
      >
        <Sparkles className="size-3" />
        AI-approved
      </button>
      {open && <p className="max-w-full break-words text-xs text-text-secondary">{reason}</p>}
    </div>
  );
}
