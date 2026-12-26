/**
 * One light line under a chat while it is idle (ppm/154 phase D3): "PPM suggested 1 lesson · Review"
 * when the reviewer proposed lessons from this chat that wait, or "PPM learned: … · Undo" when PPM's
 * auto-save kept one from it today. Read from what PPM already stores: no tokens. Review opens Learning.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { Lightbulb } from "@/lib/icons";
import { toast } from "sonner";
import { fetchSessionLessons, undoChange } from "@/lib/learn-api";
import { openLearning } from "@/components/learning/open-learning";
import { asSessionLessons, sessionLessonsText, type SessionLessons } from "../../../shared/learn-items";

const LEARN_CHANGED_EVENT = "learn:changed";
/** Events that arrive together (several chats grading at once) become one read, this long after the first. */
export const LESSONS_COALESCE_MS = 1_000;

/**
 * Whether a `learn:changed` can change what this chat's line shows. Every graded turn on the machine sends one, naming
 * its project and its chat, and the line shows only its own chat's lessons; an event that names neither (a lesson
 * saved or undone, from any chat) is read as "maybe".
 */
export function concernsChat(detail: unknown, sessionId: string | null, projectName: string): boolean {
  const d = detail as { projects?: unknown; sessions?: unknown } | null | undefined;
  if (Array.isArray(d?.projects) && projectName && !d.projects.includes(projectName)) return false;
  if (Array.isArray(d?.sessions) && sessionId && !d.sessions.includes(sessionId)) return false;
  return true;
}

export function LessonsLine({ sessionId, projectName, idle }: { sessionId: string | null; projectName: string; idle: boolean }) {
  const [data, setData] = useState<SessionLessons | null>(null);
  const [busy, setBusy] = useState(false);
  /** What is shown may be behind the server; it is read again once the line can be seen (idle, page visible). */
  const stale = useRef(true);
  const idleNow = useRef(idle);
  idleNow.current = idle;
  const load = useCallback(() => {
    if (!sessionId) { setData(null); return; }
    stale.current = false;
    fetchSessionLessons(sessionId).then((v) => setData(asSessionLessons(v))).catch(() => setData(null));
  }, [sessionId]);
  // Another chat: nothing is known about it yet.
  useEffect(() => { stale.current = true; }, [sessionId]);
  // The line shows only while the chat is idle, so that is when it reads: once on opening, and again after a change.
  useEffect(() => { if (idle && stale.current) load(); }, [idle, sessionId, load]);
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null;
    const readIfSeen = () => {
      if (stale.current && idleNow.current && document.visibilityState === "visible") load();
    };
    const onChanged = (e: Event) => {
      if (!concernsChat((e as CustomEvent).detail, sessionId, projectName)) return;
      stale.current = true;
      if (timer == null) timer = setTimeout(() => { timer = null; readIfSeen(); }, LESSONS_COALESCE_MS);
    };
    window.addEventListener(LEARN_CHANGED_EVENT, onChanged);
    document.addEventListener("visibilitychange", readIfSeen);
    return () => {
      if (timer != null) clearTimeout(timer);
      window.removeEventListener(LEARN_CHANGED_EVENT, onChanged);
      document.removeEventListener("visibilitychange", readIfSeen);
    };
  }, [load, sessionId, projectName]);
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
