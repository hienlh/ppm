/**
 * A database change an AI chat waits on (`db_execute`), answered right on its Waiting-on-you card
 * when no screen has that chat open. The card in the card store only names the request; what it
 * asks (the connection, the exact SQL, the reason) is read live from the server's broker, so the SQL
 * is never kept in the card store. The answer goes to the one route the chat's own card uses, where
 * the server checks PPM's password: it is typed here, never stored, and never reaches the chat.
 * Whichever card is pressed first settles the change; the other finds nothing waiting.
 */
import { useEffect, useState } from "react";
import { Check, ShieldAlert, X } from "@/lib/icons";
import { Input } from "@/components/ui/input";
import { api, ApiError } from "@/lib/api-client";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { clockTime } from "@/lib/clock-time";
import { cn } from "@/lib/utils";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import type { DbApprovalLive } from "../../../../shared/db-ai-tools";
import { DbChangeSummary, useDbApprovalAnswer } from "@/components/chat/db-approval-parts";
import { CardButton, CardShell } from "./card-shell";
import { useCardWindow } from "./card-window-context";

type Live = { state: "loading" } | { state: "waiting"; live: DbApprovalLive } | { state: "gone" } | { state: "failed"; message: string };

/** The change this card names, read from the broker (again on `retry`); "gone" once nothing waits on it. */
function useLiveDbApproval(requestId: string): { live: Live; retry: () => void } {
  const [live, setLive] = useState<Live>({ state: "loading" });
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let cancelled = false;
    setLive({ state: "loading" });
    api.get<DbApprovalLive>(`/api/db/ai-approvals/${encodeURIComponent(requestId)}`)
      .then((value) => { if (!cancelled) setLive({ state: "waiting", live: value }); })
      .catch((e) => {
        if (cancelled) return;
        setLive(e instanceof ApiError && e.status === 404 ? { state: "gone" } : { state: "failed", message: e instanceof Error ? e.message : String(e) });
      });
    return () => { cancelled = true; };
  }, [requestId, attempt]);
  return { live, retry: () => setAttempt((n) => n + 1) };
}

type Props = {
  card: AssistantCard;
  /** Who is asking, drawn by the card around it. */
  asker: React.ReactNode;
  /** The card's own lines under the change (waiting since, how it reached Telegram). */
  notes: React.ReactNode;
  /** The card's "Open in PPM" button. */
  open: React.ReactNode;
  /** The card as it reads when the change cannot be answered here (a pointer to the chat), with a line added. */
  pointer: (extra: React.ReactNode) => React.ReactNode;
};

export function DbApprovalWaitingCard({ card, asker, notes, open, pointer }: Props) {
  const requestId = card.payload.requestId ?? "";
  const { live: loaded, retry } = useLiveDbApproval(requestId);
  if (loaded.state === "gone" || loaded.state === "failed") {
    return <>{pointer(
      <p className="text-xs text-text-subtle" data-db-approval-state={loaded.state}>
        {loaded.state === "gone"
          ? "This change is no longer waiting: it was answered, cancelled or timed out."
          : <>Could not read the change: {loaded.message}. <button type="button" className="font-medium text-primary underline" onClick={retry} data-db-approval-retry="">Try again</button> or open it in PPM to answer.</>}
      </p>,
    )}</>;
  }
  return <Form card={card} loaded={loaded} requestId={requestId} asker={asker} notes={notes} open={open} />;
}

function Form({ card, loaded, requestId, asker, notes, open }: Omit<Props, "pointer"> & { loaded: Live; requestId: string }) {
  const windowCard = useCardWindow();
  const live = loaded.state === "waiting" ? loaded.live : null;
  const { password, setPassword, busy, sent, error, canApprove, answer } = useDbApprovalAnswer(requestId, { passwordRequired: live?.input.passwordRequired ?? true }, "waiting");
  const ready = live !== null && !busy;
  const passwordField = live?.input.passwordRequired ? (
    <Input
      type="password"
      autoComplete="current-password"
      placeholder="PPM password"
      aria-label="PPM password"
      value={password}
      onChange={(e) => setPassword(e.target.value)}
      onKeyDown={(e) => { if (e.key === "Enter" && canApprove && ready) { e.preventDefault(); void answer(true); } }}
      aria-invalid={!!error}
      disabled={busy}
      data-db-approval-password=""
      className={cn(TEXT_CONTROL_HEIGHT, "w-full py-0 md:max-w-56", windowCard && "min-w-40 flex-1")}
    />
  ) : null;
  return (
    <CardShell
      card={card}
      look={{ label: "Approve a database change", Icon: ShieldAlert, tone: "need" }}
      error={error}
      actions={(
        <form
          className="contents"
          onSubmit={(e) => { e.preventDefault(); if (canApprove && ready) void answer(true); }}
        >
          {windowCard && passwordField}
          <CardButton act="approve" variant="primary" disabled={!ready || !canApprove} onClick={() => void answer(true)}>
            <Check className="size-3.5" />Run once
          </CardButton>
          <CardButton act="decline" variant="danger" disabled={!ready} onClick={() => void answer(false)}>
            <X className="size-3.5" />Decline
          </CardButton>
        </form>
      )}
      secondary={windowCard ? undefined : open}
    >
      <p className="text-[13px] text-text-secondary">{asker} wants to run a change:</p>
      {live ? <DbChangeSummary input={live.input} /> : <p className="text-xs text-text-subtle" data-db-approval-state="loading">Reading the change…</p>}
      {!windowCard && passwordField}
      {sent && <p className="text-xs text-text-subtle" data-db-approval-state="sent">Sent. Waiting for PPM to confirm.</p>}
      {live && <p className="text-xs text-warning">Expires at {clockTime(live.expiresAt)}: if nobody answers by then, nothing is done.</p>}
      {notes}
    </CardShell>
  );
}
