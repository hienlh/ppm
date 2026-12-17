import { useEffect, useRef, useState } from "react";
import { Check, Reply } from "@/lib/icons";
import { FieldWithHint, enterToSend } from "../waiting/waiting-field-hint";
import { cardWithdrawal, type AssistantCard } from "../../../../shared/assistant-cards";
import { applyAssistantCard } from "@/stores/assistant-cards-store";
import { dismissAssistantCard, cardRefusal } from "@/lib/assistant-cards-api";
import { sendDecision } from "@/lib/decision-set/decision-set-send";
import { cardVoiceTarget } from "@/hooks/use-card-voice-reply";
import { DecisionReplyField, type ReplyValue } from "./decision-set/decision-reply-field";
import { decisionSendApi } from "./decision-set/decision-send-api";
import { CardButton } from "./card-shell";
import { useCardWindow } from "./card-window-context";
import { keyCap, READ_KEY, REPLY_KEY } from "../waiting/waiting-inbox-model";

/** What a report reply asks before it goes: the server's question, and whether "Send anyway" forces the words through. */
interface Confirmation { question: string; force: boolean }

/**
 * Report replies use the same user-word forwarding as decisions. A reply to a report that was already answered (the
 * user wrote once, or marked it read) is the ordinary way to carry on, so it goes at once with no question: the
 * server is told to send it whatever the card's state (`force`), also when this screen only learns from the server's
 * refusal that the card closed meanwhile. A report its manager withdrew, and a day-old one that still waits, are
 * asked about first, and then "Send anyway" is a real button that sends.
 */
export function ReportActions({ card, onCard = applyAssistantCard }: { card: AssistantCard; onCard?: (card: AssistantCard) => void }) {
  const windowCard = useCardWindow();
  const [reply, setReply] = useState(false);
  const [value, setValue] = useState<ReplyValue>({ text: "", images: [] });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [confirmation, setConfirmation] = useState<Confirmation>();
  const input = useRef<HTMLTextAreaElement>(null);
  // The field appears only after Reply, and takes the focus so the words can be typed at once.
  useEffect(() => { if (reply) input.current?.focus(); }, [reply]);
  async function read() {
    setBusy(true); setError(undefined);
    try { const result = await dismissAssistantCard(card.id, card.payload.rev ?? 0); onCard?.(result.card); }
    catch (e) { const refusal = cardRefusal(e); setError(refusal.question ?? refusal.error); if (refusal.card) onCard(refusal.card); }
    finally { setBusy(false); }
  }
  /** `confirmed`: the user pressed Send anyway on the question the server asked. */
  async function send(next = value, confirmed?: Confirmation, forced = false) {
    if (busy || (!next.text.trim() && !next.images.length)) return;
    setBusy(true); setError(undefined);
    const withdrawn = !!cardWithdrawal(card);
    const outcome = await sendDecision(card, { kind: "reply", ...next }, decisionSendApi, {
      // A report answered before (or marked read) is replied to as a matter of course: it goes at once, whatever the card's state.
      // A withdrawn one is asked about first, and a day-old report that still waits asks to confirm its age.
      force: confirmed ? confirmed.force : forced || (!withdrawn && card.status !== "open"),
      confirmAge: !!confirmed && !confirmed.force,
    });
    setBusy(false);
    // This screen thought the report still waited, but it was answered meanwhile: the same ordinary reply, sent again forced, with no question.
    if (outcome.status === "confirm" && outcome.force && !withdrawn && !confirmed && !forced) { await send(next, undefined, true); return; }
    if (outcome.status === "confirm") { setValue(next); setConfirmation({ question: outcome.question, force: outcome.force === true }); return; }
    setConfirmation(undefined);
    if (outcome.card) onCard?.(outcome.card);
    if (outcome.status !== "sent") setError(outcome.message);
  }
  // In the inbox Enter sends, Shift+Enter is a new line and Esc (the window's) leaves the field; elsewhere Enter stays a new line.
  const field = <DecisionReplyField cap={windowCard ? keyCap(REPLY_KEY) : undefined} value={value} onChange={next => { setValue(next); setConfirmation(undefined); }} tone="decision" focused onFocus={() => {}} inputRef={input}
    onKeyDown={windowCard ? enterToSend(() => void send(value, confirmation), value.text.trim().length > 0 || value.images.length > 0) : () => {}}
    placeholder="Your words go to the manager chat as written…" disabled={busy} voiceTarget={cardVoiceTarget(card)} onSendNow={next => void send(next)} />;
  return <div className="w-full space-y-2" data-report-actions="">
    {reply && (windowCard ? <FieldWithHint>{field}</FieldWithHint> : field)}    {error && <p role="alert" className="text-xs text-error-ink">{error}</p>}
    {confirmation && <p role="alert" className="text-xs text-warning-ink" data-report-confirm="">{confirmation.question}</p>}
    <div className="flex items-center gap-2 [&>button]:!w-auto">
      <CardButton act="read" keyHint={keyCap(READ_KEY)} variant="primary" disabled={busy} onClick={() => void read()}>
        {windowCard && <Check className="size-3.5" />}{windowCard ? "Mark as read" : "OK (read)"}
      </CardButton>
      {reply
        ? <><CardButton act="send" disabled={busy || (!value.text.trim() && !value.images.length)} onClick={() => void send(value, confirmation)}>{confirmation ? "Send anyway" : "Send reply"}</CardButton><CardButton variant="ghost" disabled={busy} onClick={() => setReply(false)}>Cancel</CardButton></>
        : <CardButton act="reply" keyHint={keyCap(REPLY_KEY)} disabled={busy || !card.sessionId} onClick={() => setReply(true)}>{windowCard && <Reply className="size-3.5" />}Reply</CardButton>}
    </div>
  </div>;
}
