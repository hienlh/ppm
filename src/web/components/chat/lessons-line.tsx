/**
 * One light line under a chat while it is idle (ppm/154 phase D3): "PPM suggested 1 lesson · Review"
 * when the reviewer proposed lessons from this chat that wait, or "PPM learned: … · Undo" when PPM's
 * auto-save kept one from it today. Read from what PPM already stores: no tokens. Review opens Learning.
 */
import { useCallback, useEffect, useState } from "react";
import { Lightbulb } from "@/lib/icons";
import { toast } from "sonner";
import { fetchSessionLessons, undoChange } from "@/lib/learn-api";
import { openLearning } from "@/components/learning/open-learning";
import { asSessionLessons, sessionLessonsText, type SessionLessons } from "../../../shared/learn-items";

const LEARN_CHANGED_EVENT = "learn:changed";

export function LessonsLine({ sessionId, projectName, idle }: { sessionId: string | null; projectName: string; idle: boolean }) {
  const [data, setData] = useState<SessionLessons | null>(null);
  const [busy, setBusy] = useState(false);
  const load = useCallback(() => {
    if (!sessionId) { setData(null); return; }
    fetchSessionLessons(sessionId).then((v) => setData(asSessionLessons(v))).catch(() => setData(null));
  }, [sessionId]);
  useEffect(() => { load(); }, [load]);
  useEffect(() => {
    window.addEventListener(LEARN_CHANGED_EVENT, load);
    return () => window.removeEventListener(LEARN_CHANGED_EVENT, load);
  }, [load]);
  const text = sessionLessonsText(data);
  if (!idle || !text || !data) return null;
  const learned = data.learned[0];
  const undo = () => {
    if (!learned) return;
    setBusy(true);
    undoChange(learned.ledgerId)
      .then(() => { toast.success("Undone."); load(); })
      .catch((e: unknown) => toast.error(e instanceof Error ? e.message : "Could not undo that."))
      .finally(() => setBusy(false));
  };
  return (
    <div role="status" data-testid="lessons-line" data-kind={learned ? "learned" : "suggested"} className="flex shrink-0 items-center gap-1.5 px-4 pb-1 pt-0.5 text-xs text-text-subtle max-md:text-[13px]">
      <Lightbulb className="size-3.5 shrink-0 text-warning" />
      <span className="min-w-0 flex-1 truncate" title={text}>{text}</span>
      {learned?.canUndo ? (
        <button type="button" disabled={busy} className="shrink-0 text-text-secondary transition-colors hover:text-text-primary max-md:min-h-11 max-md:px-2" onClick={undo}>Undo</button>
      ) : (
        <button type="button" className="shrink-0 text-text-secondary transition-colors hover:text-text-primary max-md:min-h-11 max-md:px-2" onClick={() => openLearning({ project: projectName || null })}>Review</button>
      )}
    </div>
  );
}
