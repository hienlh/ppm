import { useCallback, useEffect, useRef, useState } from "react";
import { CheckCircle } from "@/lib/icons";

export interface InboxToast { id: number; text: string }

/** One line at a time, gone after five seconds: "Answered “Merge now”". */
export function useInboxToast(ms = 5000) {
  const [toast, setToast] = useState<InboxToast | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const idRef = useRef(0);
  const show = useCallback((text: string) => {
    if (timer.current) clearTimeout(timer.current);
    idRef.current += 1;
    setToast({ id: idRef.current, text });
    timer.current = setTimeout(() => setToast(null), ms);
  }, [ms]);
  useEffect(() => () => { if (timer.current) clearTimeout(timer.current); }, []);
  return { toast, show };
}

/** Drawn above the reply area: the shells put it in a `relative` box and this lifts itself over its top edge. */
export function WaitingToast({ toast }: { toast: InboxToast | null }) {
  if (!toast) return null;
  return (
    <div role="status" aria-live="polite" data-waiting-toast="" className="pointer-events-none absolute inset-x-0 bottom-full z-10 mb-3 flex justify-center px-4">
      <div className="flex max-w-full items-center gap-2 rounded-full border border-border bg-panel-2 px-3 py-1 text-xs shadow-lg">
        <CheckCircle className="size-3.5 shrink-0 text-success" />
        <span className="min-w-0 truncate">{toast.text}</span>
      </div>
    </div>
  );
}
