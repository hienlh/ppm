/**
 * The answers to a question card, as data: which options are ticked, what was typed, and what
 * would be sent. A question with one choice to make is answered by the press itself; several
 * questions, or one that takes several choices, are answered by ticking and then one send.
 */
import type { AnswersById, NormalizedQuestion } from "../../../../shared/approval-questions";

export interface QuestionAnswers {
  /** Ticked option labels per question index. */
  picks: Record<number, string[]>;
  /** What was typed per question index; typing replaces the ticks. */
  typed: Record<number, string>;
}

export const EMPTY_ANSWERS: QuestionAnswers = { picks: {}, typed: {} };

/** One question that takes one choice: pressing a tile (or sending the words) answers it at once. */
export const answersAtOnce = (questions: readonly NormalizedQuestion[]): boolean => questions.length === 1 && !questions[0]!.multiSelect;

export function finalAnswer(s: QuestionAnswers, i: number): string[] {
  const text = s.typed[i]?.trim();
  return text ? [text] : s.picks[i] ?? [];
}

export const isAnswered = (s: QuestionAnswers, i: number): boolean => finalAnswer(s, i).length > 0;
export const answeredCount = (s: QuestionAnswers, n: number): number => Array.from({ length: n }, (_, i) => isAnswered(s, i)).filter(Boolean).length;

/** A tile pressed: ticked or unticked for a multi-select question, else the one choice. */
export function pickOption(s: QuestionAnswers, i: number, label: string, multi: boolean): QuestionAnswers {
  const now = s.picks[i] ?? [];
  const next = multi ? (now.includes(label) ? now.filter(l => l !== label) : [...now, label]) : [label];
  return { picks: { ...s.picks, [i]: next }, typed: { ...s.typed, [i]: "" } };
}

/** Words typed: they are the answer, so the ticks are taken back. */
export const typeAnswer = (s: QuestionAnswers, i: number, text: string): QuestionAnswers =>
  ({ picks: text ? { ...s.picks, [i]: [] } : s.picks, typed: { ...s.typed, [i]: text } });

/** The next question after `from` with no answer yet, wrapping round; `from` when every one has one. */
export function nextUnanswered(s: QuestionAnswers, from: number, n: number): number {
  for (let step = 1; step <= n; step++) {
    const i = (from + step) % n;
    if (!isAnswered(s, i)) return i;
  }
  return from;
}

/** What goes to the server, by question id; null until every question has an answer. */
export function toAnswersById(questions: readonly NormalizedQuestion[], s: QuestionAnswers): AnswersById | null {
  if (!questions.every((_, i) => isAnswered(s, i))) return null;
  return Object.fromEntries(questions.map((q, i) => [q.id, finalAnswer(s, i)]));
}
