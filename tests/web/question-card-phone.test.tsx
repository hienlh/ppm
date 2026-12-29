/**
 * The question card on a phone: the answer buttons go on two rows, 16px apart and at the app's
 * button height with one-line labels, and the typed row names no key on a touch device. happy-dom lays
 * nothing out, so this checks the switches; the gaps were measured in a browser.
 */
import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { QuestionCard } = await import("../../src/web/components/chat/question-card");

const realMatchMedia = window.matchMedia;
let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; window.matchMedia = realMatchMedia; });

const QUESTIONS = ["a", "b"].map((id) => ({
  id, question: `Question ${id}?`, allowsFreeText: true, multiSelect: false,
  options: [{ label: "Yes" }, { label: "No" }],
}));

async function card(coarse: boolean) {
  window.matchMedia = ((query: string) => ({
    ...realMatchMedia.call(window, query), matches: coarse && query === "(pointer: coarse) and (hover: none)",
  })) as typeof window.matchMedia;
  view = await mount(<QuestionCard questions={QUESTIONS} onSubmit={() => {}} onSkip={() => {}} />);
  return view.container;
}

describe("QuestionCard on a phone", () => {
  it("lays the answer buttons on a two-column grid 16px apart below md", async () => {
    const root = await card(true);
    const buttons = [...root.querySelectorAll<HTMLButtonElement>("[data-approval-actions] button")];
    expect(buttons.length).toBe(4);
    const row = buttons[0]!.parentElement!.className.split(" ");
    for (const c of ["grid", "grid-cols-2", "gap-4", "md:flex", "md:gap-2", "md:justify-end"]) expect(row).toContain(c);
    for (const b of buttons) {
      for (const c of ["whitespace-nowrap", "max-md:h-[26px]"]) expect(b.className.split(" ")).toContain(c);
    }
  });

  it("names no key in the typed row on a touch device", async () => {
    expect((await card(true)).querySelector("input")!.placeholder).toBe("Other...");
  });

  it("keeps the key hint with a mouse", async () => {
    expect((await card(false)).querySelector("input")!.placeholder).toBe("Other (press O to type)...");
  });
});
