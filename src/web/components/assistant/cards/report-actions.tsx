import { useRef, useState } from "react";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { dismissAssistantCard, cardRefusal } from "@/lib/assistant-cards-api";
import { sendDecision } from "@/lib/decision-set/decision-set-send";
import { cardVoiceTarget } from "@/hooks/use-card-voice-reply";
import { DecisionReplyField, type ReplyValue } from "./decision-set/decision-reply-field";
import { decisionSendApi } from "./decision-set/decision-send-api";
import { CardButton } from "./card-shell";
import { useCardWindow } from "./card-window-context";

/** Report replies use the same user-word forwarding and stale-card confirmation as decisions. */
export function ReportActions({ card, onCard = applyAssistantCard }: { card: AssistantCard; onCard?: (card: AssistantCard) => void }) {
  const windowCard = useCardWindow();
  const [reply, setReply] = useState(false);
  const [value, setValue] = useState<ReplyValue>({ text: "", images: [] });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [confirmation, setConfirmation] = useState<string>();
  const input = useRef<HTMLTextAreaElement>(null);
  async function read() {
    setBusy(true); setError(undefined);
    try { const result = await dismissAssistantCard(card.id); onCard?.(result.card); windowCard?.onReportDismissed?.(result.card); }
    catch (e) { const refusal = cardRefusal(e); setError(refusal.question ?? refusal.error); if (refusal.card) onCard(refusal.card); }
    finally { setBusy(false); }
  }
  async function send(next = value, confirmed = false) {
    if (busy || (!next.text.trim() && !next.images.length)) return;
    setBusy(true); setError(undefined);
    const outcome = await sendDecision(card, { kind: "reply", ...next }, decisionSendApi, { confirmAge: confirmed });
    setBusy(false);
    if (outcome.status === "confirm") { setValue(next); setConfirmation(outcome.question); return; }
    setConfirmation(undefined);
    if (outcome.card) onCard?.(outcome.card);
    if (outcome.status !== "sent") setError(outcome.message);
  }
  return <div className="w-full space-y-2" data-report-actions="">
    {reply && <DecisionReplyField value={value} onChange={next => { setValue(next); setConfirmation(undefined); }} tone="decision" focused onFocus={() => {}} inputRef={input} onKeyDown={() => {}}
      placeholder="Your words go to the manager chat as written…" disabled={busy} voiceTarget={cardVoiceTarget(card)} onSendNow={next => void send(next)} />}
    {error && <p role="alert" className="text-xs text-error-ink">{error}</p>}
    {confirmation && <p role="alert" className="text-xs text-warning-ink">{confirmation}</p>}
    <div className="flex items-center gap-2 [&>button]:!w-auto">
      <CardButton variant="primary" disabled={busy} onClick={() => void read()}>OK (read)</CardButton>
      {reply ? <><CardButton disabled={busy || (!value.text.trim() && !value.images.length)} onClick={() => void send(value, !!confirmation)}>{confirmation ? "Send anyway" : "Send reply"}</CardButton><CardButton variant="ghost" disabled={busy} onClick={() => setReply(false)}>Cancel</CardButton></> : <CardButton disabled={busy || !card.sessionId} onClick={() => setReply(true)}>Reply</CardButton>}
    </div>
  </div>;
}
