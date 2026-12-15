/**
 * The Learning window's lesson tabs (ppm/154 phase B): Proposals (what waits on the person: a
 * lesson to Save or mark Not useful, a blocked one to Dismiss, one saved to rules waiting for that
 * change's approval) and Learned (lessons in force, with Lock and Remove; removed ones with
 * Restore). The settings for the reviewer sit under them. Phase C adds each lesson's effect line,
 * Measure now, and the pick of a lesson to retire when the place it would go is full.
 */
import { useCallback, useEffect, useState } from "react";
import { Lightbulb, Lock, ShieldAlert } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { Switch } from "@/components/ui/switch";
import { toast } from "sonner";
import { api } from "@/lib/api-client";
import { fetchLearnItems, lockLesson, measureEffects, rejectLesson, restoreLesson, retireLesson, saveLesson } from "@/lib/learn-api";
import { RoomPicker, useLessonRoom } from "./lesson-room";
import { isHeld, LESSON_TARGET_LABEL, lessonTargetLabel, proposalTargets, splitItems, type LearnItem, type LearnItemsView, type LessonTarget } from "../../../shared/learn-items";

const LEARN_CHANGED_EVENT = "learn:changed";

const BUTTON = "rounded border border-border px-2 py-0.5 text-xs text-text-secondary hover:bg-panel-2 disabled:opacity-50 max-md:min-h-9 max-md:px-3";
const PRIMARY = "rounded border border-primary bg-primary/10 px-2 py-0.5 text-xs text-text-primary hover:bg-primary/20 disabled:opacity-50 max-md:min-h-9 max-md:px-3";

export function useLearnItems(project: string | null) {
  const [view, setView] = useState<LearnItemsView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(() => {
    fetchLearnItems(project)
      .then((v) => { setView(v); setError(null); })
      .catch((e: unknown) => setError(e instanceof Error ? e.message : "Could not load the lessons."));
  }, [project]);
  useEffect(() => { load(); }, [load]);
  useEffect(() => {
    window.addEventListener(LEARN_CHANGED_EVENT, load);
    window.addEventListener("focus", load);
    return () => {
      window.removeEventListener(LEARN_CHANGED_EVENT, load);
      window.removeEventListener("focus", load);
    };
  }, [load]);
  return { view, error, load };
}

function useAct(load: () => void) {
  const [busy, setBusy] = useState<string | null>(null);
  const act = (id: string, call: () => Promise<unknown>) => {
    setBusy(id);
    call()
      .then(load)
      .catch((e: unknown) => toast.error(e instanceof Error ? e.message : "That did not work."))
      .finally(() => setBusy(null));
  };
  return { busy, act };
}

function LessonText({ item, showProject }: { item: LearnItem; showProject: boolean }) {
  return (
    <span className="min-w-0 flex-1">
      <span className="block text-[13px] text-text-primary" data-lesson-text="">{item.lesson ?? "(text forgotten)"}</span>
      <span className="block text-xs text-text-secondary">When: {item.cue ?? "—"}</span>
      {item.replacesLesson && <span className="block text-xs text-text-secondary" data-lesson-replaces="">Replaces: {item.replacesLesson}</span>}
      {item.patchOld && <span className="block text-xs text-text-secondary" data-lesson-patch="">In the {item.skill} skill, replaces: {item.patchOld}</span>}
      {item.evidence && <span className="block text-xs text-text-3">Evidence: {item.evidence}</span>}
      {showProject && <span className="block text-[11px] text-text-3">{item.project}</span>}
    </span>
  );
}

export function ProposalsList({ items, load, showProject, phone }: { items: LearnItem[]; load: () => void; showProject: boolean; phone: boolean }) {
  const { busy, act } = useAct(load);
  const [targets, setTargets] = useState<Record<string, LessonTarget>>({});
  if (!items.length) {
    return (
      <div className="flex flex-col items-center gap-2 p-10 text-center text-xs text-text-3">
        <Lightbulb className="size-8 opacity-50" />
        No lessons waiting. With Learn from rough runs on, PPM proposes one after a run goes badly.
      </div>
    );
  }
  return (
    <>
      {items.map((it) => {
        const held = isHeld(it);
        const blocked = it.status === "blocked";
        const target = targets[it.id] ?? it.target;
        return (
          <div key={it.id} data-testid="learning-proposal" data-status={held ? "held" : it.status} className={cn("flex flex-col gap-1.5 border-b border-border-soft px-3 py-2.5", phone && "py-3")}>
            <div className="flex items-start gap-2">
              {blocked ? <ShieldAlert className="mt-0.5 size-3.5 shrink-0 text-error" /> : <Lightbulb className="mt-0.5 size-3.5 shrink-0 text-warning" />}
              <LessonText item={it} showProject={showProject} />
            </div>
            {blocked && <p className="pl-6 text-xs text-error">Blocked: {(it.lint ?? []).map((h) => h.reason).join("; ")}</p>}
            {held && <p className="pl-6 text-xs text-text-3">Saved to {LESSON_TARGET_LABEL[it.target].toLowerCase()}: waiting for you to approve the rules change.</p>}
            {!held && (
              <div className="flex flex-wrap items-center gap-1.5 pl-6">
                {!blocked && (
                  <>
                    <select
                      aria-label="Keep it in"
                      value={target}
                      onChange={(e) => setTargets((t) => ({ ...t, [it.id]: e.target.value as LessonTarget }))}
                      className="h-6 rounded border border-border bg-background px-1 text-xs max-md:h-9"
                    >
                      {/* A fix is kept where the lesson it corrects is, a skill patch in its skill (phase D). */}
                      {proposalTargets(it).map((t) => <option key={t} value={t}>{lessonTargetLabel(t, it.skill)}</option>)}
                    </select>
                    <ProposalSave item={it} target={target} busy={busy === it.id} act={act} />
                  </>
                )}
                <button type="button" className={BUTTON} disabled={busy === it.id} onClick={() => act(it.id, () => rejectLesson(it.id))}>
                  {blocked ? "Dismiss" : "Not useful"}
                </button>
              </div>
            )}
          </div>
        );
      })}
    </>
  );
}

/** Save on a proposal; when the place is full it first asks which lesson in force to retire (phase C). */
function ProposalSave({ item, target, busy, act }: { item: LearnItem; target: LessonTarget; busy: boolean; act: (id: string, call: () => Promise<unknown>) => void }) {
  // A fix takes the place of the lesson it corrects, so it never needs room.
  const room = useLessonRoom(item.id, target, !item.replaces && !item.patchOld);
  const [retire, setRetire] = useState<string | null>(null);
  useEffect(() => setRetire(null), [target]);
  const needsPick = !!room?.full && !retire;
  return (
    <>
      <button
        type="button"
        className={PRIMARY}
        disabled={busy || needsPick}
        title={needsPick ? "Tick a lesson to remove first" : undefined}
        onClick={() => act(item.id, () => saveLesson(item.id, target, undefined, room?.full ? retire ?? undefined : undefined))}
      >
        Save
      </button>
      {room?.full && <div className="basis-full"><RoomPicker room={room} value={retire} onChange={setRetire} disabled={busy} /></div>}
    </>
  );
}

export function LearnedList({ items, removed, load, showProject, phone }: { items: LearnItem[]; removed: LearnItem[]; load: () => void; showProject: boolean; phone: boolean }) {
  const { busy, act } = useAct(load);
  const [measuring, setMeasuring] = useState(false);
  if (!items.length && !removed.length) {
    return <p className="p-10 text-center text-xs text-text-3">Nothing learned yet. A lesson you Save shows here, with Remove.</p>;
  }
  const measure = () => {
    setMeasuring(true);
    measureEffects()
      .then((r) => { toast.success(r.retireCards ? `Measured ${r.measured} lessons; ${r.retireCards} to check.` : `Measured ${r.measured} lessons.`); load(); })
      .catch((e: unknown) => toast.error(e instanceof Error ? e.message : "Could not measure the lessons."))
      .finally(() => setMeasuring(false));
  };
  const row = (it: LearnItem, inForce: boolean) => (
    <div key={it.id} data-testid={inForce ? "learning-learned" : "learning-removed"} className={cn("flex items-start gap-2 border-b border-border-soft px-3 py-2.5", !inForce && "opacity-70", phone && "py-3")}>
      <span className="mt-0.5 shrink-0 rounded-full bg-panel-2 px-1.5 py-0.5 text-[10.5px] text-text-secondary">{lessonTargetLabel(it.target, it.skill)}</span>
      <span className="flex min-w-0 flex-1 flex-col">
        <LessonText item={it} showProject={showProject} />
        {inForce && (
          <span
            data-effect-line=""
            data-verdict={it.effect?.verdict ?? "none"}
            className={cn("mt-0.5 block text-[11.5px]", it.effect?.verdict === "hurt" ? "text-error" : it.effect?.verdict === "helped" ? "text-success" : "text-text-3")}
          >
            {it.effect?.line ?? "Not measured yet: PPM measures lessons once a day."}
          </span>
        )}
      </span>
      <span className="flex shrink-0 flex-col items-end gap-1.5">
        {inForce ? (
          <>
            <label className="flex items-center gap-1 text-[11px] text-text-3" title="A locked lesson is never retired">
              <Lock className="size-3" />Lock
              <Switch checked={it.locked} disabled={busy === it.id} onCheckedChange={(on) => act(it.id, () => lockLesson(it.id, on))} aria-label="Lock" />
            </label>
            <button type="button" className={BUTTON} disabled={busy === it.id || it.locked} onClick={() => act(it.id, () => retireLesson(it.id))}>Remove</button>
          </>
        ) : (
          <button type="button" className={BUTTON} disabled={busy === it.id || !it.lesson} onClick={() => act(it.id, () => restoreLesson(it.id))}>Restore</button>
        )}
      </span>
    </div>
  );
  return (
    <>
      {items.length > 0 && (
        <div className="flex items-center justify-between gap-2 border-b border-border-soft px-3 py-1.5 text-[11px] text-text-3">
          <span>Each lesson is compared with the runs before it, once a day. No tokens.</span>
          <button type="button" className={BUTTON} disabled={measuring} onClick={measure} data-testid="learning-measure">Measure now</button>
        </div>
      )}
      {items.map((it) => row(it, true))}
      {removed.length > 0 && <h3 className="px-3 pb-1 pt-3 text-[10.5px] font-semibold uppercase tracking-wider text-text-3">Removed · {removed.length}</h3>}
      {removed.map((it) => row(it, false))}
    </>
  );
}

export function LearningSettings({ view, load }: { view: LearnItemsView; load: () => void }) {
  const [cap, setCap] = useState(String(view.settings.daily_usd));
  useEffect(() => setCap(String(view.settings.daily_usd)), [view.settings.daily_usd]);
  const put = (body: Record<string, unknown>) =>
    api.put("/api/settings/learn", body).then(load).catch((e: unknown) => toast.error(e instanceof Error ? e.message : "Could not save the setting."));
  return (
    <div className="flex flex-col gap-3 p-3 text-xs text-text-secondary" data-testid="learning-settings">
      <label className="flex items-center justify-between gap-3">
        <span>
          <span className="block text-[13px] text-text-primary">Learn from rough runs</span>
          Once a chat is quiet after a run went badly, one Claude Haiku call proposes a lesson. Nothing is kept until you Save it.
        </span>
        <Switch checked={view.settings.reflector} onCheckedChange={(on) => void put({ reflector: on })} aria-label="Learn from rough runs" data-testid="learning-reflector-switch" />
      </label>
      <label className="flex items-center justify-between gap-3">
        <span>
          <span className="block text-[13px] text-text-primary">Effect lines and retire cards</span>
          Once a day each saved lesson is compared with the runs before it (no tokens). A lesson that seems to hurt, or is never used, gets a card asking you to remove it.
        </span>
        <Switch checked={view.settings.effects} onCheckedChange={(on) => void put({ effects: on })} aria-label="Effect lines and retire cards" data-testid="learning-effects-switch" />
      </label>
      <label className="flex items-center justify-between gap-3">
        <span>
          <span className="block text-[13px] text-text-primary">One "Lessons today" card</span>
          Lessons the reviewer proposes on its own wait on one card a day, with Save all and Review each, instead of a card each. No tokens.
        </span>
        <Switch checked={view.settings.daily_card !== false} onCheckedChange={(on) => void put({ daily_card: on })} aria-label="One Lessons today card" data-testid="learning-daily-card-switch" />
      </label>
      <label className="flex items-center justify-between gap-3">
        <span>
          <span className="block text-[13px] text-text-primary">Save sure lessons without asking</span>
          Only a new lesson with high confidence, after you corrected a run or a spec check judged it, kept in project memory (every chat of the project reads it), an agent's own rules or a skill's lessons file (a file in your repository, usually tracked by git) — never the project's rules. Each shows on the day's card with Undo.
        </span>
        <Switch checked={view.settings.auto_save === true} onCheckedChange={(on) => void put({ auto_save: on })} aria-label="Save sure lessons without asking" data-testid="learning-auto-save-switch" />
      </label>
      <label className="flex items-center justify-between gap-3">
        <span>
          <span className="block text-[13px] text-text-primary">Offer unused lessons for archive</span>
          A memory or skill lesson no run used for 30 days is listed on Learned with Archive. No tokens.
        </span>
        <Switch checked={view.settings.archive_offers !== false} onCheckedChange={(on) => void put({ archive_offers: on })} aria-label="Offer unused lessons for archive" data-testid="learning-archive-offers-switch" />
      </label>
      <label className="flex items-center justify-between gap-3">
        <span>
          <span className="block text-[13px] text-text-primary">Archive unused lessons automatically</span>
          Once a day, archive them without asking (never on the first start after an update). Each one can be undone in Changes.
        </span>
        <Switch checked={view.settings.auto_archive === true} onCheckedChange={(on) => void put({ auto_archive: on })} aria-label="Archive unused lessons automatically" data-testid="learning-auto-archive-switch" />
      </label>
      <label className="flex items-center justify-between gap-3">
        <span className="text-[13px] text-text-primary">Daily cap (USD)</span>
        <input
          aria-label="Daily cap"
          inputMode="decimal"
          value={cap}
          onChange={(e) => setCap(e.target.value)}
          onBlur={() => { const n = Number(cap); if (Number.isFinite(n) && n !== view.settings.daily_usd) void put({ daily_usd: n }); }}
          className="h-7 w-20 rounded border border-border bg-background px-1.5 text-right max-md:h-10"
        />
      </label>
      <p data-testid="learning-spend">
        Today: ${view.spend.usd.toFixed(2)} of ${view.spend.capUsd.toFixed(2)}, {view.spend.calls} of {view.spend.maxCalls} reviews. Model: {view.settings.model}.
      </p>
    </div>
  );
}

export function lessonLists(view: LearnItemsView | null) {
  const items = view?.items ?? [];
  const { proposals, learned } = splitItems(items);
  return { proposals, learned, removed: items.filter((i) => i.status === "retired") };
}
