/**
 * "PPM learned something" (ppm/154 phase B, ppm-rs only): one lesson the reviewer proposed after a
 * rough run. The person picks where to keep it (memory, or rules where this chat has them), may
 * edit the sentence, and presses Save or Not useful. A blocked lesson says why and offers only
 * Dismiss. Saving to rules opens a rules change card; nothing is in force until that is approved.
 */
import { useState } from "react";
import { Lightbulb, Pencil, Save, ShieldAlert, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { rejectLesson, saveLesson } from "@/lib/learn-api";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { LESSON_TARGET_LABEL, type LessonTarget } from "../../../../shared/learn-items";
import { RoomPicker, useLessonRoom } from "../../learning/lesson-room";
import { CardButton, CardShell } from "./card-shell";
import { useCardAction } from "./use-card-action";

type Props = { card: AssistantCard; onCard?: (card: AssistantCard) => void };

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <p className="text-sm leading-relaxed text-text-secondary">
      <span className="font-medium text-text-primary">{label}: </span>
      {children}
    </p>
  );
}

export function LessonCard({ card, onCard }: Props) {
  const learn = card.payload.learn;
  const itemId = card.payload.learnItem;
  const { busy, error, run } = useCardAction(onCard);
  const [target, setTarget] = useState<LessonTarget>(learn?.target ?? "memory");
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(learn?.lesson ?? "");
  const [retire, setRetire] = useState<string | null>(null);
  const open = card.status === "open";
  // A fix takes the place of the lesson it corrects (phase D), so it never needs room.
  // A patch to a skill's own sentence adds nothing to count either.
  const room = useLessonRoom(itemId, target, open && learn?.status === "proposed" && !learn?.replaces && !learn?.patchOld);
  if (!learn || !itemId) return null;
  const blocked = learn.status === "blocked";
  const edited = text.trim() !== learn.lesson.trim();
  // A full place needs one lesson in force ticked to retire before Save (phase C).
  const needsPick = !!room?.full && !retire;
  const save = () => run(() => saveLesson(itemId, target, edited ? text.trim() : undefined, room?.full ? retire ?? undefined : undefined));
  return (
    <CardShell
      card={card}
      look={blocked ? { label: "Lesson blocked", Icon: ShieldAlert, tone: "fail" } : { label: "PPM learned something", Icon: Lightbulb, tone: "need" }}
      error={error}
      actions={open && !blocked ? (
        <>
          <CardButton variant="primary" disabled={busy || !text.trim() || needsPick} onClick={() => void save()}>
            <Save className="size-3.5" />Save
          </CardButton>
          <CardButton disabled={busy} onClick={() => setEditing((e) => !e)}>
            <Pencil className="size-3.5" />{editing ? "Done editing" : "Edit"}
          </CardButton>
        </>
      ) : undefined}
      secondary={open ? (
        <CardButton variant="ghost" secondary disabled={busy} onClick={() => void run(() => rejectLesson(itemId))}>
          <X className="size-3.5" />{blocked ? "Dismiss" : "Not useful"}
        </CardButton>
      ) : undefined}
    >
      <h4 className="text-[15px] font-semibold leading-snug text-text-primary" data-card-title="">{card.title}</h4>
      <div className="flex flex-col gap-1" data-lesson="">
        <Field label="When">{learn.cue}</Field>
        {editing && open ? (
          <label className="flex flex-col gap-1 text-sm">
            <span className="font-medium text-text-primary">Lesson</span>
            <textarea
              aria-label="Lesson"
              className="min-h-16 rounded-md border border-border bg-panel-1 px-2 py-1.5 text-sm text-text-primary"
              value={text}
              onChange={(e) => setText(e.target.value)}
            />
          </label>
        ) : (
          <Field label="Lesson">{text}</Field>
        )}
        {learn.replacesLesson && <Field label="Replaces">{learn.replacesLesson}</Field>}
        {learn.skill && <Field label="Skill">{learn.skill}</Field>}
        {learn.patchOld && <Field label="In the skill, replaces">{learn.patchOld}</Field>}
        <Field label="Evidence">{learn.evidence}</Field>
        <Field label="Confidence">{learn.confidence}</Field>
        {blocked && (
          <p className="text-sm text-error" data-lesson-blocked="">
            Blocked: {(learn.lint ?? []).map((h) => h.reason).join("; ")}
          </p>
        )}
      </div>
      {open && !blocked && (
        <fieldset className="flex flex-wrap items-center gap-2 text-sm" aria-label="Keep it in">
          <legend className="sr-only">Keep it in</legend>
          <span className="text-text-subtle">Keep it in:</span>
          {learn.targets.map((t) => (
            <button
              key={t}
              type="button"
              role="radio"
              aria-checked={target === t}
              disabled={busy}
              onClick={() => { setTarget(t); setRetire(null); }}
              className={cn(
                "rounded-full border px-2.5 py-0.5 text-xs",
                target === t ? "border-primary bg-accent-wash text-primary" : "border-border text-text-secondary hover:bg-panel-2",
              )}
            >
              {t === "skill" && learn.skill ? "Skill: " + learn.skill : LESSON_TARGET_LABEL[t]}
            </button>
          ))}
        </fieldset>
      )}
      {open && !blocked && room && <RoomPicker room={room} value={retire} onChange={setRetire} disabled={busy} />}
      {open && !blocked && (target === "agent_rules" || target === "project_rules") && (
        <p className="text-xs text-text-subtle">Saving opens a rules change for you to approve; it is not in force until then.</p>
      )}
      {open && !blocked && target === "skill" && (
        <p className="text-xs text-text-subtle" data-lesson-skill-note="">
          {learn.patchOld ? "Saving changes that sentence in the skill's SKILL.md." : "Saving adds it to the skill's references/ppm-lessons.md."} Remove in Learning undoes it.
        </p>
      )}
    </CardShell>
  );
}
