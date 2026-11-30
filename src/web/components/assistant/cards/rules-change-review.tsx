/**
 * The whole of a held rules change, read fresh from its layer (`GET /cards/:id/rules-change`) for a
 * card whose stored copy is not the whole change (over 40 lines, a line cut, a hidden character).
 * The card shows it in place with Approve and Revert; the page a Telegram card links to
 * (`/rules-change/<id>`) shows the same card. When even this cannot be shown, the card's button
 * opens the screen where that change is decided: the project's manager rules dialog in Settings, or
 * the layer on the Rules screen.
 */
import { useCallback, useEffect, useState } from "react";
import { fetchRulesChangeReview } from "@/lib/assistant-cards-api";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import type { RulesChangeReview } from "../../../../shared/rules-change-review";
import type { OrgRuleScope } from "../../../../shared/org-rules";

export interface LoadedRulesChange {
  card: AssistantCard;
  change: RulesChangeReview;
}

const messageOf = (e: unknown): string => (e instanceof Error ? e.message : String(e));

/** Loads a card's held change while `cardId` is set; `initial` skips the first request (the page already has it). */
export function useRulesChangeReview(cardId: string | null, initial: LoadedRulesChange | null = null) {
  const [data, setData] = useState<LoadedRulesChange | null>(initial);
  const [error, setError] = useState<string | null>(null);
  const [round, setRound] = useState(0);

  // A new card id starts clean: the last card's error must not show on this one, even for a render.
  const [errorFor, setErrorFor] = useState<string | null>(null);
  useEffect(() => {
    if (!cardId) return;
    if (round === 0 && initial && initial.card.id === cardId) return;
    const abort = new AbortController();
    setError(null);
    setErrorFor(cardId);
    fetchRulesChangeReview(cardId, abort.signal)
      .then((loaded) => { if (!abort.signal.aborted) setData(loaded); })
      .catch((e) => { if (!abort.signal.aborted) setError(messageOf(e)); });
    return () => abort.abort();
  }, [cardId, round]); // eslint-disable-line react-hooks/exhaustive-deps

  const reload = useCallback(() => setRound((r) => r + 1), []);
  const shownError = errorFor === cardId ? error : null;
  const current = data && data.card.id === cardId ? data : null;
  const loading = cardId !== null && current === null && shownError === null;
  return { data: current, error: shownError, loading, reload };
}

const SCROLL_CLASS = "max-h-80 overflow-auto whitespace-pre-wrap break-words rounded-lg border border-border bg-panel-2 px-3 py-2 font-mono text-xs";

/** Every line the change adds and removes, in file order; or the whole proposed text when it cannot be compared. */
export function RulesChangeFull({ change }: { change: RulesChangeReview }) {
  const count = change.changes?.length ?? 0;
  return (
    <div className="space-y-1.5" data-rules-change-full="">
      {change.changes ? (
        <>
          <p className="text-xs text-text-secondary" data-rules-change-count="">
            The whole change: {count} line{count === 1 ? "" : "s"}, in file order.
          </p>
          <pre className={SCROLL_CLASS} data-card-diff="">
            {change.changes.map((c, i) => c.op === "remove"
              ? <span key={i} className="block text-error" data-diff-op="remove">- {c.line}</span>
              : <span key={i} className="block text-success" data-diff-op="add">+ {c.line}</span>)}
          </pre>
        </>
      ) : (
        <>
          <p className="text-xs text-text-secondary">Too large to compare line by line. Approve replaces the rules in force with this whole file:</p>
          <pre className={SCROLL_CLASS} data-rules-proposed="">{change.proposed}</pre>
        </>
      )}
      {change.hiddenCharacters && (
        <p className="text-xs text-warning-ink" data-rules-hidden-characters="">
          ⟨U+…⟩ marks a character that draws nothing. Approve puts the lines in force as they are written, with those characters.
        </p>
      )}
    </div>
  );
}

/**
 * Opens the screen where this card's change is decided. A managed project's own change: Settings →
 * PPM Assistant → Manager chats, with that project's rules dialog open on it. A layer of the agent
 * org chart: the Rules screen on that layer, with its held change open. Both are loaded on use: the
 * settings and window modules pull in the app's stores, which a card list has no other reason to load.
 */
export function openRulesChangeScreen(card: Pick<AssistantCard, "projectName" | "payload">): void {
  const scope = card.payload.rulesScope;
  if (scope) {
    void import("@/components/org-rules/open-org-rules").then(({ openOrgRules }) => openOrgRules({
      ...(scope.kind === "self" ? { sessionId: scope.id } : card.projectName ? { project: card.projectName } : {}),
      layer: { kind: scope.kind as OrgRuleScope["kind"], id: scope.id },
    })).catch(() => {});
    return;
  }
  const project = card.projectName;
  void Promise.all([
    import("@/components/settings/assistant-settings-tab-store"),
    import("@/components/settings/open-assistant-settings"),
  ]).then(([store, { openAssistantSettings }]) => {
    if (project) store.useAssistantSettingsTab.getState().setRulesProject(project);
    openAssistantSettings("managers");
  }).catch(() => {});
}
