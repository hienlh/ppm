/**
 * A chat's approval or question, mirrored: a manager chat's own, or one any other chat of a project
 * waits on (named, so the user knows which). Allow is offered only when the card shows
 * everything that would run (the same bar Telegram keeps); otherwise the user opens the chat.
 *
 * A question is answered with the very form the chat that asked shows (`chat/question-card.tsx`):
 * the same options, the same "Other" field, several choices where allowed, the same Submit and
 * Skip, sending the same answers by question id. Only the frame is the card's own: who asked, and
 * Open chat. A question asking for a secret is answered in the chat itself.
 *
 * Its "Other" field also takes a voice answer, through the chat composer's voice flow: the
 * transcript lands in the field (an answer to a question is words, as on Telegram), and with
 * "Read the transcript before sending" off it is submitted at once when nothing else is missing.
 */
import { Check, CircleHelp, ExternalLink, ShieldAlert, X } from "@/lib/icons";
import { answerAssistantCard } from "@/lib/assistant-cards-api";
import { escapeHiddenCharacters } from "../../../../shared/reveal-hidden-characters";
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { CardButton, CardShell, CardStickyActionsContext } from "./card-shell";
import { RememberApprovalControl } from "@/components/chat/remember-approval-control";
import { QuestionCard } from "@/components/chat/question-card";
import { questionsFromWire } from "../../../../shared/approval-questions";
import { openCardManagerChat, useCardAction } from "./use-card-action";
import { useContext, useMemo, type ReactNode } from "react";
import { cardVoiceTarget } from "@/hooks/use-card-voice-reply";
import { CardVoiceCapture } from "./card-voice-reply-parts";
import { useCardWindow } from "./card-window-context";
import { WaitingQuestionForm } from "../waiting/waiting-question-form";
import { sendQuestionAnswer } from "../waiting/waiting-answer-send";
import { ApprovalActionsStickyContext, CappedBlock } from "@/components/chat/approval-card-long-content";
import { ApprovalFactList } from "@/components/chat/approval-fact-list";
import { actCap } from "../waiting/waiting-inbox-model";
import { DbApprovalWaitingCard } from "./db-approval-waiting-card";

type Props = { card: AssistantCard; onCard?: (card: AssistantCard) => void };
type Question = NonNullable<AssistantCard["payload"]["questions"]>[number];

const OpenChat = ({ card, primary }: { card: AssistantCard; primary?: boolean }) => (
  <CardButton
    variant={primary ? "primary" : "ghost"}
    secondary={!primary}
    title={card.payload.design ? "Open the design" : card.payload.chat ? "Open the chat" : "Open manager chat"}
    onClick={() => openCardManagerChat(card)}
    disabled={!card.sessionId}
  >
    <ExternalLink className="size-3.5" />{primary ? "Open in PPM" : card.payload.design ? "Open design" : "Open chat"}
  </CardButton>
);

/** What a card answered only in PPM says it waits for, by why. */
const IN_PPM_LABELS: Record<NonNullable<AssistantCard["payload"]["answerInPpm"]>, string> = {
  db_execute: "Needs you in PPM",
  vault: "Needs you in PPM",
  design: "Needs you in the design",
  mcp_sign_in: "Needs a sign-in",
  review_in_ppm: "Allow it in the chat in PPM",
};

/** "21:09": a deadline as the person reads a clock. */
const clockTime = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/** Who is asking: a manager chat, or another chat of the project, named as PPM shows it. */
function Asker({ card }: { card: AssistantCard }) {
  const project = card.projectName ?? "project";
  const chat = card.payload.chat;
  if (!chat) return <>The {project} manager chat</>;
  return <>Chat <b className="font-semibold text-text-primary">“{escapeHiddenCharacters(chat.title)}”</b> in {project}</>;
}

/**
 * A card left unanswered long enough that its chat counts as stopped says since when, loudly, since
 * nothing else in the chat moves until it is answered. A schedule's turn is named: its schedule is
 * stuck behind the card too.
 */
export function WaitingSince({ card }: { card: AssistantCard }) {
  const since = card.payload.waitingSince;
  if (!since || card.status !== "open") return null;
  return (
    <p className="text-xs font-medium text-error" data-card-waiting-since="">
      {card.payload.scheduledTurn ? "A scheduled run of this chat has" : "This chat has"} stood still waiting since {clockTime(since)}.
    </p>
  );
}

/** Whether the card reached the phone; nothing is said while that is still being decided. */
export function OutboundNote({ card }: { card: AssistantCard }) {
  if (card.status !== "open" || card.payload.queued) return null;
  const text = card.outbound === "sent" ? "Sent to Telegram"
    : card.outbound === "held" ? "Held for the end of quiet hours"
    : card.outbound === "skipped" ? "Not sent to Telegram: no Telegram chat was reachable"
    : null;
  return text ? <p className="text-[11px] text-text-subtle" data-card-outbound={card.outbound}>{text}</p> : null;
}

/** A card behind another of its chat: shown so the user knows, answered once it is in front. */
function QueuedNote({ card }: { card: AssistantCard }) {
  if (!card.payload.queued || card.status !== "open") return null;
  return <p className="text-xs text-warning" data-card-queued="">Waits behind another card of this chat: answer that one first.</p>;
}

/** A card that gives up by itself says when, while it still waits. */
function Deadline({ card }: { card: AssistantCard }) {
  const at = card.payload.expiresAt;
  if (!at || card.status !== "open") return null;
  return <p className="text-xs text-warning">Expires at {clockTime(at)}: if nobody answers by then, nothing is done.</p>;
}

export function ApprovalMirrorCard({ card, onCard }: Props) {
  const { busy, error, run } = useCardAction(onCard);
  const windowCard = useCardWindow();
  const d = card.payload.deciding;
  const complete = d?.complete === true;
  // A vault unlock takes a password typed in the chat, and a design's chat is answered beside its canvas: nothing to press here.
  if (card.payload.answerInPpm) {
    const pointer = (extra?: ReactNode) => (
      <CardShell card={card} look={{ label: IN_PPM_LABELS[card.payload.answerInPpm!], Icon: ShieldAlert, tone: "need" }} error={error} actions={<OpenChat card={card} primary />}>
        <p className="text-[13px] text-text-secondary"><Asker card={card} /> waits: <b className="font-semibold text-text-primary">{card.title}</b>.</p>
        {card.payload.answerInPpm === "design"
          ? <p className="text-xs text-text-subtle">Answer it in the design: a Design chat is answered beside its canvas.</p>
          : d?.incompleteReason && <p className="text-xs text-text-subtle">{d.incompleteReason}</p>}
        {extra}
        <WaitingSince card={card} />
        <OutboundNote card={card} />
      </CardShell>
    );
    // A database change is answered right here, wherever it is shown, when its chat is not a design's.
    if (card.payload.answerInPpm === "db_execute" && !card.payload.design && card.status === "open" && card.payload.requestId) {
      return (
        <DbApprovalWaitingCard
          card={card}
          asker={<Asker card={card} />}
          notes={<><WaitingSince card={card} /><OutboundNote card={card} /></>}
          open={<OpenChat card={card} />}
          pointer={pointer}
        />
      );
    }
    return pointer();
  }
  const queued = card.payload.queued === true;
  return (
    <CardShell
      card={card}
      look={{ label: queued ? "Waiting behind another card" : "Needs your approval", Icon: ShieldAlert, tone: "need" }}
      error={error}
      actions={queued ? undefined : (
        <>
          {complete && (
            <CardButton act="approve" keyHint={actCap("approve")} variant="primary" disabled={busy} onClick={() => void run(() => answerAssistantCard(card.id, { decision: "allow" }))}>
              <Check className="size-3.5" />Allow
            </CardButton>
          )}
          <CardButton act="decline" keyHint={actCap("decline")} variant="danger" disabled={busy} onClick={() => void run(() => answerAssistantCard(card.id, { decision: "deny" }))}>
            <X className="size-3.5" />Deny
          </CardButton>
        </>
      )}
      // The inbox's top bar has the one Open chat.
      secondary={windowCard ? undefined : <OpenChat card={card} />}
    >
      <p className="text-[13px] text-text-secondary"><Asker card={card} /> wants to use <b className="font-semibold text-text-primary">{d?.title ?? card.title}</b>:</p>
      {d && d.facts.length > 0 && (
        <ApprovalFactList labelClassName="text-text-subtle" valueClassName="" rows={d.facts.map((f) => ({ key: `${f.label}:${f.value}`, label: f.label, value: f.value }))} />
      )}
      {d?.text && (
        <CappedBlock
          text={d.text}
          className="whitespace-pre-wrap break-words rounded-lg border border-border bg-panel-2 px-3 py-2 font-mono text-xs"
          capClassName="max-h-48 overflow-auto"
        >
          <span data-card-command="">{d.text}</span>
        </CappedBlock>
      )}
      {!complete && !queued && <p className="text-xs text-warning">{d?.incompleteReason ?? `Open the ${card.payload.chat ? "chat" : "manager chat"} to see all of it before allowing.`}</p>}
      {complete && !queued && card.status === "open" && card.payload.remember && (
        <RememberApprovalControl
          offer={card.payload.remember}
          disabled={busy}
          onRemember={() => void run(() => answerAssistantCard(card.id, { decision: "allow", remember: true }))}
        />
      )}
      <QueuedNote card={card} />
      <WaitingSince card={card} />
      <Deadline card={card} />
      <OutboundNote card={card} />
    </CardShell>
  );
}

/**
 * Whether every question can be answered on the card: each has options or takes typed text, and
 * none asks for a secret (a secret is typed in the chat, never on a card other screens show).
 */
export function answerableOnCard(questions: readonly Question[]): boolean {
  return questions.length > 0
    && questions.every((q) => (q.options.length > 0 || q.allowsFreeText === true) && !(q as { secret?: boolean }).secret);
}

export function QuestionMirrorCard({ card, onCard }: Props) {
  const { busy, error, run } = useCardAction(onCard);
  const questions = card.payload.questions ?? [];
  const asked = questionsFromWire(questions) ?? [];
  const open = card.status === "open";
  const queued = card.payload.queued === true;
  const answerHere = open && !queued && answerableOnCard(questions) && asked.length === questions.length;
  const many = questions.length > 1;
  const voiceTarget = useMemo(() => (card.sessionId ? cardVoiceTarget(card) : null), [card.projectName, card.sessionId, card.payload.chat?.providerId]);
  // Where the card's own row (Open chat) sticks to the slot's bottom, the form's Submit row stays in
  // the flow rather than stick under it; anywhere else the form's row is the one that sticks.
  const shellSticks = useContext(CardStickyActionsContext);
  const windowCard = useCardWindow();
  // In the inbox the question is answered in the pinned reply area (tiles + own words) and Open chat
  // is the top bar's; the old form (its own header, Skip and Submit) stays for every other surface.
  const inInbox = windowCard !== null && answerHere;

  return (
    <CardShell
      card={card}
      look={{ label: many ? `${questions.length} questions` : "Needs your answer", Icon: CircleHelp, tone: "need" }}
      error={error}
      secondary={windowCard ? undefined : <OpenChat card={card} />}
      actions={inInbox ? <WaitingQuestionForm questions={asked} busy={busy} voiceTarget={voiceTarget} onSubmit={answersById => { if (!busy) void sendQuestionAnswer(card, answersById); }} /> : undefined}
    >
      {inInbox ? (
        <div className="space-y-3" data-card-question-form="">
          {questions.map((q, i) => (
            <section key={q.id} data-card-question={q.id}>
              {(q.header || many) && <p className="mb-1 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wide text-text-secondary">{many && <span className="tabular-nums">{i + 1}/{questions.length}</span>}{q.header && <span className="min-w-0 truncate">{escapeHiddenCharacters(q.header)}</span>}</p>}
              <p className="font-medium leading-relaxed text-text-primary">{escapeHiddenCharacters(q.question)}</p>
            </section>
          ))}
        </div>
      ) : answerHere ? (
        <div data-card-question-form="">
          <ApprovalActionsStickyContext.Provider value={!shellSticks}>
            <QuestionCard
              questions={asked}
              autoFocus={false}
              onSubmit={(answersById) => { if (!busy) void run(() => answerAssistantCard(card.id, { answersById })); }}
              onSkip={() => { if (!busy) void run(() => answerAssistantCard(card.id, { decision: "deny" })); }}
              otherField={voiceTarget ? ({ input, typed, setTyped, submitWith }) => (
                <CardVoiceCapture
                  target={voiceTarget}
                  typed={typed}
                  disabled={busy}
                  discardAfter
                  onReady={({ text }, autoSend) => (autoSend ? submitWith(text) : setTyped(text))}
                >
                  {({ mic, area, on }) => (!on ? input : (
                    <div className="flex min-w-0 flex-1 flex-col gap-1">
                      <div className="flex min-w-0 items-center gap-1.5">{input}{mic}</div>
                      {area}
                    </div>
                  ))}
                </CardVoiceCapture>
              ) : undefined}
            />
          </ApprovalActionsStickyContext.Provider>
        </div>
      ) : (
        // No longer waiting, or answered in the chat: what was asked, as text.
        questions.map((q, i) => (
          <section key={q.id} data-card-question={q.id}>
            {(q.header || many) && (
              <p className="mb-1 flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wide text-text-subtle">
                {many && <span className="tabular-nums">{i + 1}/{questions.length}</span>}
                {q.header && <span className="min-w-0 truncate">{escapeHiddenCharacters(q.header)}</span>}
              </p>
            )}
            <p className="font-medium leading-relaxed text-text-primary">{escapeHiddenCharacters(q.question)}</p>
            {q.options.length > 0 && (
              <ul className="mt-1 list-disc pl-5 text-[13px] text-text-secondary">
                {q.options.map((o, oi) => <li key={oi}>{escapeHiddenCharacters(o.label)}</li>)}
              </ul>
            )}
          </section>
        ))
      )}
      {open && !answerHere && !queued && <p className="text-xs text-text-subtle">Answer it in the {card.payload.chat ? "chat" : "manager chat"}.</p>}
      {card.payload.chat && <p className="text-xs text-text-subtle">Asked by <Asker card={card} />.</p>}
      <QueuedNote card={card} />
      <WaitingSince card={card} />
      <OutboundNote card={card} />
    </CardShell>
  );
}
