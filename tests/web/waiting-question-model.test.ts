import { describe, expect, it } from "bun:test";
import {
  EMPTY_ANSWERS, answeredCount, answersAtOnce, finalAnswer, nextUnanswered, pickOption, toAnswersById, typeAnswer,
} from "../../src/web/components/assistant/waiting/waiting-question-model";
import type { NormalizedQuestion } from "../../src/shared/approval-questions";

const q = (id: string, multiSelect = false): NormalizedQuestion => ({ id, question: id, options: [{ label: "A" }, { label: "B" }, { label: "C" }], multiSelect, allowsFreeText: true } as NormalizedQuestion);

describe("question answers", () => {
  it("one single-choice question is answered by the press; several, or a multi-select, by one send", () => {
    expect(answersAtOnce([q("1")])).toBe(true);
    expect(answersAtOnce([q("1", true)])).toBe(false);
    expect(answersAtOnce([q("1"), q("2")])).toBe(false);
  });
  it("single choice replaces, multi-select toggles", () => {
    let s = pickOption(EMPTY_ANSWERS, 0, "A", false);
    s = pickOption(s, 0, "B", false);
    expect(finalAnswer(s, 0)).toEqual(["B"]);
    let m = pickOption(EMPTY_ANSWERS, 0, "A", true);
    m = pickOption(m, 0, "C", true);
    expect(finalAnswer(m, 0)).toEqual(["A", "C"]);
    m = pickOption(m, 0, "A", true);
    expect(finalAnswer(m, 0)).toEqual(["C"]);
  });
  it("typed words replace the ticks, and ticking again replaces the words", () => {
    const ticked = pickOption(EMPTY_ANSWERS, 0, "A", true);
    const typed = typeAnswer(ticked, 0, "  something else ");
    expect(finalAnswer(typed, 0)).toEqual(["something else"]);
    expect(typed.picks[0]).toEqual([]);
    expect(finalAnswer(pickOption(typed, 0, "B", true), 0)).toEqual(["B"]);
  });
  it("nothing is sent until every question has an answer, and then by question id", () => {
    const qs = [q("first"), q("second", true)];
    let s = pickOption(EMPTY_ANSWERS, 0, "B", false);
    expect(toAnswersById(qs, s)).toBeNull();
    expect(answeredCount(s, 2)).toBe(1);
    s = pickOption(pickOption(s, 1, "A", true), 1, "C", true);
    expect(toAnswersById(qs, s)).toEqual({ first: ["B"], second: ["A", "C"] });
  });
  it("moves to the next question without an answer, wrapping round", () => {
    const s = pickOption(EMPTY_ANSWERS, 1, "A", false);
    expect(nextUnanswered(s, 0, 3)).toBe(2);
    expect(nextUnanswered(s, 2, 3)).toBe(0);
    expect(nextUnanswered(pickOption(pickOption(s, 0, "A", false), 2, "A", false), 1, 3)).toBe(1);
  });
});
