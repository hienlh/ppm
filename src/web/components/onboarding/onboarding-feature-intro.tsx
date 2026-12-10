/**
 * The "PPM has new features" screen: every feature this install has not decided, on one screen,
 * each with a switch that starts at its recommended answer. "Turn on recommended" (or "Save
 * choices", once a switch was moved) answers them all; "Later" puts them all off once. It sits in
 * the tour's own panel on desktop and in a bottom sheet below `md`. A new install never sees it:
 * the server gives it the recommended answers (`settleNewInstall`).
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { Sparkles, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { openSettings } from "@/components/settings/open-settings";
import { ICON_CONTROL_SIZE, TEXT_BUTTON } from "@/lib/control-size";
import { reloadDecidedUiPrefs, remainingFeatureIntros, showDecidedUiPref, useFeatureIntrosStore } from "@/stores/feature-intros-store";
import { featurePartAllowed } from "@/lib/onboarding/feature-intros-client";
import type { OnboardingStatus } from "@/lib/onboarding/onboarding-types";
import {
  FEATURE_INTROS_CHANGED_EVENT, type FeatureIntro, type FeatureIntroAnswers, type FeatureIntrosChangedEvent,
} from "../../../shared/feature-intros";
import { OnboardingHint } from "./onboarding-hint";
import { answersToSave, switchesStartAt } from "./feature-intro-answers";

/**
 * Loads the pending features once per app open, and again whenever any device changes them. A
 * screen put off on another tab or device is put off here too, with no skip of this one's own.
 */
export function useFeatureIntrosSync(enabled = true): void {
  useEffect(() => {
    if (!enabled) return;
    const store = useFeatureIntrosStore.getState;
    const changed = (event: Event) => {
      const detail = (event as CustomEvent<Partial<FeatureIntrosChangedEvent> | undefined>).detail;
      if (detail?.change === "skip") {
        const ids = Array.isArray(detail.ids) ? detail.ids : typeof detail.id === "string" ? [detail.id] : [];
        store().skippedElsewhere(ids.filter((id): id is string => typeof id === "string"));
      }
      if (detail?.change === "answer" && typeof detail.id === "string") showDecidedUiPref(detail.id, detail.answer);
      if (detail?.change === "answer" && Array.isArray(detail.ids)) void reloadDecidedUiPrefs(detail.ids);
      void store().load();
    };
    void store().load();
    window.addEventListener(FEATURE_INTROS_CHANGED_EVENT, changed);
    return () => window.removeEventListener(FEATURE_INTROS_CHANGED_EVENT, changed);
  }, [enabled]);
}

/**
 * Whether the basic tour's own "Get started with PPM" offer stays off screen while this browser
 * has never seen the tour: it does for an install already in use, which still opens the tour from
 * its usual entry (`OnboardingEntry`). Nothing is offered until the server has said which kind of
 * install this is, so the offer never flashes up for someone it is not meant for.
 */
export function useTourOfferHidden(): boolean {
  return useFeatureIntrosStore((s) => !s.settled || s.view?.isExistingUser === true);
}

/** Whether the screen shows now, given this browser's basic-tour status. */
export function useFeaturePartVisible(tourStatus: OnboardingStatus): boolean {
  const state = useFeatureIntrosStore();
  if (!state.view) return false;
  return featurePartAllowed({
    remaining: remainingFeatureIntros(state).length, isExistingUser: state.view.isExistingUser, tourStatus, closed: state.closed,
  });
}

function FeatureRow({ intro, on, disabled, note, onChange }: {
  intro: FeatureIntro; on: boolean; disabled: boolean; note?: string; onChange: (on: boolean) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const titleId = `feature-intro-${intro.id}`;
  return <li data-feature-intro-row={intro.id} className="flex gap-3 py-3">
    <div className="min-w-0 flex-1">
      <p id={titleId} className="text-sm font-medium leading-snug">{intro.title}</p>
      <p className={`mt-1 text-xs leading-relaxed text-text-secondary ${expanded ? "" : "line-clamp-2"}`}>{intro.body}</p>
      {note && <p className="mt-1 text-xs text-text-secondary italic">{note}</p>}
      <button type="button" className="mt-1 text-xs text-primary hover:underline" aria-expanded={expanded}
        onClick={() => setExpanded((v) => !v)}>{expanded ? "Less" : "More"}</button>
    </div>
    <Switch className="mt-0.5" checked={on} disabled={disabled} aria-labelledby={titleId} onCheckedChange={onChange} />
  </li>;
}

function FeatureIntroList({ intros }: { intros: FeatureIntro[] }) {
  const { busy, error, save, later, hide, draft, setDraft } = useFeatureIntrosStore();
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => { panel.current?.focus(); }, []);
  // Every switch starts at its recommendation; the ones the user moved come from the store's draft,
  // so they survive the screen being hidden for a moment (palette, tunnel question).
  const current = useMemo<FeatureIntroAnswers>(() => ({ ...switchesStartAt(intros), ...draft }), [intros, draft]);
  const plan = answersToSave(intros, current);
  const touched = intros.some((intro) => current[intro.id] !== intro.recommended);
  const anyRecommendedOn = intros.some((intro) => intro.recommended === "on");
  return <div ref={panel} role="dialog" aria-labelledby="feature-intros-heading" tabIndex={-1} data-feature-intros-screen=""
    className="flex min-h-0 flex-1 flex-col outline-none"
    onKeyDown={(event) => { if (event.key === "Escape") { event.preventDefault(); void later(); } }}>
    <div className="px-4 pt-4">
      <div className="flex items-center gap-2">
        <p className="flex-1 min-w-0 flex items-center gap-2 text-[11px] uppercase tracking-widest text-primary font-medium">
          <Sparkles className="size-4 shrink-0" />PPM has new features
        </p>
        <Button variant="ghost" className={`${ICON_CONTROL_SIZE} p-0`} aria-label="Close, ask me later" onClick={() => void later()}><X className="size-3.5" /></Button>
      </div>
      <h2 id="feature-intros-heading" className="mt-1 text-base font-semibold">Choose what to turn on</h2>
      <p className="mt-1 text-xs leading-relaxed text-text-secondary">
        Each switch starts where we recommend. Anything that spends your account on its own, sends your data somewhere
        new, runs code or acts without asking starts off. You can change any of them later in Settings.
      </p>
    </div>
    <ul className="min-h-0 flex-1 divide-y divide-border overflow-y-auto px-4">
      {intros.map((intro) => <FeatureRow key={intro.id} intro={intro} on={current[intro.id] === "on"}
        disabled={busy || plan.blocked.has(intro.id)} note={plan.blocked.has(intro.id) ? "Needs voice messages on." : undefined}
        onChange={(on) => setDraft(intro.id, on ? "on" : "off")} />)}
    </ul>
    <div className="sticky bottom-0 border-t border-border bg-background px-4 pt-3 pb-3 max-md:bg-popover">
      {error && <p role="alert" className="mb-2 text-xs text-destructive">{error}</p>}
      <div className="flex items-center gap-2">
        <Button className={`${TEXT_BUTTON} flex-1`} disabled={busy} onClick={() => void save(plan.answers)}>
          {touched || !anyRecommendedOn ? "Save choices" : "Turn on recommended"}
        </Button>
        <Button variant="outline" className={TEXT_BUTTON} disabled={busy} onClick={() => void later()}>Later</Button>
      </div>
      {/* Deciding there is answering, so this hides the screen without counting a skip. */}
      <button type="button" className="mt-2 w-full text-center text-xs text-primary hover:underline"
        onClick={() => { hide(); openSettings("tools"); }}>
        Change single tools in Settings → Tools
      </button>
    </div>
  </div>;
}

/** The screen itself; render only while {@link useFeaturePartVisible} says so. */
export function OnboardingFeatureIntro({ mobile }: { mobile: boolean }) {
  const state = useFeatureIntrosStore();
  const intros = remainingFeatureIntros(state);
  const restoreFocus = useRef<Element | null>(typeof document === "undefined" ? null : document.activeElement);
  useEffect(() => () => { (restoreFocus.current as HTMLElement | null)?.focus?.(); }, []);
  if (intros.length === 0) return null;
  const list = <FeatureIntroList intros={intros} />;
  if (mobile) {
    return <BottomSheet open onClose={() => void state.later()} zIndex={60} className="flex max-h-[85dvh] flex-col">{list}</BottomSheet>;
  }
  return <OnboardingHint collapsed={false}>{list}</OnboardingHint>;
}
