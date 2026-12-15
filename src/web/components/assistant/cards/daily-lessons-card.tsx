/**
 * "Lessons today" (ppm/154 phase D3, ppm-rs only): one card a day for the lessons PPM's reviewer
 * proposed on its own, instead of a card each. Save all keeps every one where the reviewer picked
 * (a rules lesson as a held change with its own card); Review each raises their own cards. What
 * PPM's auto-save kept today is listed with Undo, and lessons nobody used for 30 days with Archive.
 */
import { useState } from "react";
import { Archive, CheckCircle2, Lightbulb, ListChecks, Save, Undo2 } from "@/lib/icons";
import { archiveLesson, dailyReviewEach, dailySaveAll, undoChange } from "@/lib/learn-api";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { lessonTargetLabel } from "../../../../shared/learn-items";
import { CardButton, CardShell } from "./card-shell";
import { useCardAction } from "./use-card-action";
import { toast } from "sonner";

type Props = { card: AssistantCard; onCard?: (card: AssistantCard) => void };

const ROW_BUTTON = "shrink-0 rounded border border-border px-2 py-0.5 text-xs text-text-secondary hover:bg-panel-2 disabled:opacity-50 max-md:min-h-9 max-md:px-3";

export function DailyLessonsCard({ card, onCard }: Props) {
  const daily = card.payload.daily;
  const { busy, error, run } = useCardAction(onCard);
  const [rowBusy, setRowBusy] = useState<string | null>(null);
  if (!daily) return null;
  const open = card.status === "open";
  const say = (call: () => Promise<{ said: string }>) => run(async () => { const r = await call(); toast.success(r.said); return r; });
  const row = (key: string, call: () => Promise<unknown>, done: string) => {
    setRowBusy(key);
    call().then(() => toast.success(done)).catch((e: unknown) => toast.error(e instanceof Error ? e.message : "That did not work.")).finally(() => setRowBusy(null));
  };
  return (
    <CardShell
      card={card}
      look={{ label: "Lessons today", Icon: Lightbulb, tone: daily.waitingCount ? "need" : "info" }}
      error={error}
      actions={open && daily.waitingCount > 0 ? (
        <>
          {daily.saveable > 0 && (
            <CardButton variant="primary" disabled={busy} onClick={() => void say(dailySaveAll)}>
              <Save className="size-3.5" />Save all
            </CardButton>
          )}
          <CardButton disabled={busy} onClick={() => void say(dailyReviewEach)}>
            <ListChecks className="size-3.5" />Review each
          </CardButton>
        </>
      ) : undefined}
    >
      <h4 className="text-[15px] font-semibold leading-snug text-text-primary" data-card-title="">{card.title}</h4>
      {daily.waiting.length > 0 && (
        <ul className="flex flex-col gap-1.5" data-daily-waiting="">
          {daily.waiting.map((w) => (
            <li key={w.id} className="text-sm leading-relaxed">
              <span className="text-text-primary">{w.lesson}</span>
              <span className="block text-xs text-text-subtle">
                {w.project} · {w.status === "blocked" ? "blocked: only Review each can dismiss it" : "to " + lessonTargetLabel(w.target, w.skill).toLowerCase()}
                {w.cue ? " · when " + w.cue : ""}
              </span>
            </li>
          ))}
          {daily.waitingCount > daily.waiting.length && <li className="text-xs text-text-subtle">…and {daily.waitingCount - daily.waiting.length} more</li>}
        </ul>
      )}
      {daily.autoSaved.length > 0 && (
        <div className="flex flex-col gap-1" data-daily-auto="">
          <p className="text-xs font-medium text-text-secondary">PPM saved on its own today</p>
          {daily.autoSaved.map((a) => (
            <div key={a.ledgerId} className="flex items-start gap-2 text-sm">
              <CheckCircle2 className="mt-0.5 size-3.5 shrink-0 text-success" />
              <span className="min-w-0 flex-1 text-text-primary">{a.lesson}<span className="block text-xs text-text-subtle">{a.project} · {lessonTargetLabel(a.place)}</span></span>
              {a.canUndo && (
                <button type="button" className={ROW_BUTTON} disabled={rowBusy === "u" + a.ledgerId} onClick={() => row("u" + a.ledgerId, () => undoChange(a.ledgerId), "Undone.")} data-testid="daily-undo">
                  <Undo2 className="mr-1 inline size-3" />Undo
                </button>
              )}
            </div>
          ))}
        </div>
      )}
      {daily.unused.length > 0 && (
        <div className="flex flex-col gap-1" data-daily-unused="">
          <p className="text-xs font-medium text-text-secondary">Nobody used these for 30 days</p>
          {daily.unused.map((u) => (
            <div key={u.id} className="flex items-start gap-2 text-sm">
              <span className="min-w-0 flex-1 text-text-primary">{u.lesson}<span className="block text-xs text-text-subtle">{u.project} · {lessonTargetLabel(u.target, u.skill)}</span></span>
              <button type="button" className={ROW_BUTTON} disabled={rowBusy === "a" + u.id} onClick={() => row("a" + u.id, () => archiveLesson(u.id), "Archived. Undo in Learning → Changes.")} data-testid="daily-archive">
                <Archive className="mr-1 inline size-3" />Archive
              </button>
            </div>
          ))}
          {daily.unusedCount > daily.unused.length && <p className="text-xs text-text-subtle">…and {daily.unusedCount - daily.unused.length} more in Learning</p>}
        </div>
      )}
    </CardShell>
  );
}
