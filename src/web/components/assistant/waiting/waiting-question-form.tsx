/**
 * A chat's question, answered in the inbox's pinned reply area: numbered tiles for the options and
 * "Or answer in your own words…" (with a mic where voice is on). One question with one choice: a tile only
 * selects, and Send (or Enter) answers with it; sending the words answers too. Several questions, or one that takes several
 * choices, tick first and go with one "Send answer". There is no Skip: the chat itself still takes one.
 */
import { useRef, useState } from "react";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import type { AnswersById, NormalizedQuestion } from "../../../../shared/approval-questions";
import type { CardVoiceTarget } from "@/hooks/use-card-voice-reply";
import { DecisionReplyField } from "../cards/decision-set/decision-reply-field";
import { WaitingChoiceTile } from "./waiting-choice-tile";
import { FieldWithHint, enterToSend } from "./waiting-field-hint";
import { Kbd } from "./waiting-kbd";
import { setKeySelection, useKeySelection } from "./waiting-key-selection";
import { SendSelectedButton } from "./waiting-send-selected-button";
import { keyCap, REPLY_KEY, sendModifier } from "./waiting-inbox-model";
import {
  EMPTY_ANSWERS, answeredCount, answersAtOnce, finalAnswer, isAnswered, nextUnanswered, pickOption, toAnswersById, typeAnswer,
} from "./waiting-question-model";

export function WaitingQuestionForm({ questions, busy, voiceTarget, onSubmit }: {
  questions: NormalizedQuestion[]; busy: boolean; voiceTarget: CardVoiceTarget | null; onSubmit: (answers: AnswersById) => void;
}) {
  const [state, setState] = useState(EMPTY_ANSWERS);
  const [active, setActive] = useState(0);
  const input = useRef<HTMLTextAreaElement>(null);
  const sendRef = useRef<HTMLButtonElement>(null);
  const keySelection = useKeySelection();
  const q = questions[active]!;
  const many = questions.length > 1;
  const atOnce = answersAtOnce(questions);
  const typed = state.typed[active] ?? "";
  const ready = toAnswersById(questions, state) !== null;
  // One question: how many options are ticked. Several: how many questions have an answer (and the ticks here).
  const ticked = typed.trim() ? 1 : (state.picks[active] ?? []).length;
  const countText = many
    ? `${answeredCount(state, questions.length)} of ${questions.length} answered${q.multiSelect ? ` · ${ticked} selected here` : ""}`
    : `${ticked} selected`;

  /** The words of the field (or a spoken transcript) become this question's answer. */
  function commitWords(text: string) {
    const next = typeAnswer(state, active, text);
    setState(next);
    if (!text.trim()) return;
    const all = toAnswersById(questions, next);
    if (all) onSubmit(all); else setActive(nextUnanswered(next, active, questions.length));
  }
  function press(oi: number, send = false) {
    const label = q.options[oi]?.label;
    if (!label || busy) return;
    if (atOnce && send) { onSubmit({ [q.id]: [label] }); return; }
    // One question, one choice: the press selects it; the Send button (or Enter) answers.
    if (atOnce) { setKeySelection({ kind: "choice", index: oi }); requestAnimationFrame(() => sendRef.current?.focus({ preventScroll: true })); return; }
    const next = pickOption(state, active, label, q.multiSelect === true);
    setState(next);
    if (!q.multiSelect && many) setActive(nextUnanswered(next, active, questions.length));
  }

  return (
    <div className="w-full space-y-2" data-waiting-question-form="">
      {many && (
        <div className="flex flex-wrap gap-1.5" role="tablist" aria-label="Questions">
          {questions.map((item, i) => (
            <button key={item.id} type="button" role="tab" aria-selected={i === active} onClick={() => setActive(i)}
              className={cn(TEXT_CONTROL_HEIGHT, "inline-flex items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] font-medium",
                i === active ? "border-accent-wash-border bg-accent-wash text-text" : "border-border-soft text-text-secondary")}>
              {i + 1}{item.header ? ` · ${item.header}` : ""}{isAnswered(state, i) && <span aria-label="answered">✓</span>}
            </button>
          ))}
        </div>
      )}
      {many && <p className="text-[13px] font-medium text-text" data-waiting-active-question="">{q.question}</p>}
      {q.options.length > 0 && (
        <p className="text-[10.5px] font-semibold uppercase tracking-[0.06em] text-text-secondary">{q.multiSelect ? "Choose any that apply" : "Choose one"}</p>
      )}
      {q.options.length > 0 && (
        <div className="grid grid-cols-1 gap-2 @[34rem]/set:grid-cols-[repeat(auto-fit,minmax(14rem,1fr))]" role="group" aria-label="Answers">
          {q.options.map((o, oi) => (
            <WaitingChoiceTile key={oi} index={oi} label={o.label} description={o.description} disabled={busy}
              multi={q.multiSelect === true} sends={atOnce} selected={(state.picks[active] ?? []).includes(o.label) && !typed.trim()} onSelect={() => press(oi)} />
          ))}
        </div>
      )}
      {atOnce && keySelection?.kind === "choice" && q.options[keySelection.index] && (
        <SendSelectedButton ref={sendRef} label={q.options[keySelection.index]!.label} busy={busy} onSend={() => press(keySelection.index, true)} />
      )}
      {q.allowsFreeText && !q.secret && (
        <FieldWithHint>
        <DecisionReplyField
          key={active}
          cap={keyCap(REPLY_KEY)}
          voiceTarget={voiceTarget}
          onSendNow={next => commitWords(next.text)}
          tone="decision"
          value={{ text: typed, images: [] }}
          disabled={busy}
          focused={false}
          onFocus={() => {}}
          inputRef={input}
          onKeyDown={enterToSend(() => commitWords(typed), typed.trim().length > 0)}
          placeholder={q.options.length ? "Or answer in your own words…" : "Type your answer…"}
          onChange={next => setState(typeAnswer(state, active, next.text))}
          onSend={() => commitWords(typed)}
          sendDisabled={!typed.trim()}
          attach={false}
        />
        </FieldWithHint>
      )}
      {!atOnce && (
        <div className="flex items-center gap-2">
          <button type="button" disabled={busy || !ready} onClick={() => { const all = toAnswersById(questions, state); if (all) onSubmit(all); }} data-waiting-question-send="" data-waiting-act="send-answers" aria-keyshortcuts={`${sendModifier() === "⌘" ? "Meta" : "Control"}+Enter`}
            className={cn(TEXT_BUTTON, "inline-flex items-center bg-primary font-medium text-primary-foreground shadow-sm disabled:opacity-50")}>
            Send answer<Kbd onPrimary className="@max-[40rem]/win:hidden">{`${sendModifier()}+↵`}</Kbd>
          </button>
          <span className="text-[11.5px] tabular-nums text-text-secondary" data-waiting-question-count="">{countText}</span>
        </div>
      )}
    </div>
  );
}
