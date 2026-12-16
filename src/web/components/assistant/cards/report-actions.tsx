import { useEffect, useRef, useState } from "react";
import { Check, Reply } from "@/lib/icons";
import { Kbd } from "../waiting/waiting-kbd";
import { FieldWithHint, enterToSend } from "../waiting/waiting-field-hint";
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
  // The field appears only after Reply, and takes the focus so the words can be typed at once.
  useEffect(() => { if (reply) input.current?.focus(); }, [reply]);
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
  // In the inbox Enter sends, Shift+Enter is a new line and Esc (the window's) leaves the field; elsewhere Enter stays a new line.
  const field = <DecisionReplyField value={value} onChange={next => { setValue(next); setConfirmation(undefined); }} tone="decision" focused onFocus={() => {}} inputRef={input}
    onKeyDown={windowCard ? enterToSend(() => void send(value, !!confirmation), value.text.trim().length > 0 || value.images.length > 0) : () => {}}
    placeholder="Your words go to the manager chat as written…" disabled={busy} voiceTarget={cardVoiceTarget(card)} onSendNow={next => void send(next)} />;
  return <div className="w-full space-y-2" data-report-actions="">
    {reply && (windowCard ? <FieldWithHint>{field}</FieldWithHint> : field)}    {error && <p role="alert" className="text-xs text-error-ink">{error}</p>}
    {confirmation && <p role="alert" className="text-xs text-warning-ink">{confirmation}</p>}
    <div className="flex items-center gap-2 [&>button]:!w-auto">
      <CardButton act="read" variant="primary" disabled={busy} onClick={() => void read()}>
        {windowCard && <Check className="size-3.5" />}{windowCard ? "Mark as read" : "OK (read)"}{windowCard && <Kbd className="border-white/30 bg-white/15 text-inherit max-md:hidden">E</Kbd>}
      </CardButton>
      {reply
        ? <><CardButton act="send" disabled={busy || (!value.text.trim() && !value.images.length)} onClick={() => void send(value, !!confirmation)}>{confirmation ? "Send anyway" : "Send reply"}</CardButton><CardButton variant="ghost" disabled={busy} onClick={() => setReply(false)}>Cancel</CardButton></>
        : <CardButton act="reply" disabled={busy || !card.sessionId} onClick={() => setReply(true)}>{windowCard && <Reply className="size-3.5" />}Reply{windowCard && <Kbd className="max-md:hidden">R</Kbd>}</CardButton>}
    </div>
  </div>;
}
