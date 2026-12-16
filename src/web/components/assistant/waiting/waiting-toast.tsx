import { useCallback, useEffect, useRef, useState } from "react";
import { CheckCircle } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON } from "@/lib/control-size";

export interface InboxToast { id: number; text: string; undo?: () => void }

/** One line at a time, gone after five seconds: "Answered “Merge now”" with Undo where Undo is real. */
export function useInboxToast(ms = 5000) {
  const [toast, setToast] = useState<InboxToast | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const idRef = useRef(0);
  const hide = useCallback(() => { if (timer.current) clearTimeout(timer.current); timer.current = null; setToast(null); }, []);
  const show = useCallback((text: string, undo?: () => void) => {
    if (timer.current) clearTimeout(timer.current);
    idRef.current += 1;
    setToast({ id: idRef.current, text, ...(undo ? { undo } : {}) });
    timer.current = setTimeout(() => setToast(null), ms);
  }, [ms]);
  useEffect(() => () => { if (timer.current) clearTimeout(timer.current); }, []);
  return { toast, show, hide };
}

/** Drawn above the reply area: the shells put it in a `relative` box and this lifts itself over its top edge. */
export function WaitingToast({ toast, onUndone }: { toast: InboxToast | null; onUndone: () => void }) {
  if (!toast) return null;
  return (
    <div role="status" aria-live="polite" data-waiting-toast="" className="pointer-events-none absolute inset-x-0 bottom-full z-10 mb-3 flex justify-center px-4">
      <div className="pointer-events-auto flex max-w-full items-center gap-2 rounded-full border border-border bg-panel-2 py-1 pl-3 pr-1 text-xs shadow-lg">
        <CheckCircle className="size-3.5 shrink-0 text-success" />
        <span className="min-w-0 truncate">{toast.text}</span>
        {toast.undo && <button type="button" onClick={() => { toast.undo?.(); onUndone(); }} className={cn(TEXT_BUTTON, "inline-flex items-center bg-accent-wash font-semibold text-[color-mix(in_srgb,var(--accent)_55%,var(--text))]")}>Undo</button>}
      </div>
    </div>
  );
}
