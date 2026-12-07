/**
 * The composer with a next-message suggestion: drawn as ghost text in the empty desktop box, put
 * in the box (never sent) by Tab, left alone by Enter, and turned down by typing.
 */
import { afterAll, afterEach, expect, it, spyOn } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "../../helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { MessageInput } = await import("../../../src/web/components/chat/message-input");
const { api } = await import("../../../src/web/lib/api-client");

const suggestion = { id: "sug-1", turnId: "t-1", text: "Now run the unit tests" };

let view: Mounted | null = null;
const spies: Array<{ mockRestore(): void }> = [];
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const spy of spies.splice(0)) spy.mockRestore();
});

function stubGet() {
  spies.push(spyOn(api, "get").mockImplementation(((path: string) =>
    Promise.resolve(path.includes("/chat/slash-items") ? { items: [], recentNames: [] } : [])) as typeof api.get));
}

/** Mounts the composer with the suggestion shown; returns the desktop textarea and the calls seen. */
async function mountWithSuggestion() {
  stubGet();
  const calls = { sent: [] as string[], used: [] as string[], dismissed: [] as string[] };
  view = await mount(
    <MessageInput
      projectName="ppm"
      onSend={(content) => { calls.sent.push(content); }}
      suggestion={suggestion}
      onSuggestionUsed={(id) => calls.used.push(id)}
      onSuggestionDismissed={(id) => calls.dismissed.push(id)}
    />,
  );
  // The phone textarea comes first in the DOM; the desktop one sits in the grid with the ghost.
  const desktop = view.container.querySelectorAll("textarea")[1] as HTMLTextAreaElement;
  return { desktop, calls };
}

async function key(el: HTMLTextAreaElement, init: KeyboardEventInit) {
  await act(async () => {
    el.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  });
}

it("draws the suggestion as ghost text in place of the placeholder, described for screen readers", async () => {
  const { desktop } = await mountWithSuggestion();
  const ghost = view!.container.querySelector("[data-composer-suggestion]");
  expect(ghost?.textContent).toContain(suggestion.text);
  expect(ghost?.getAttribute("aria-hidden")).toBe("true");
  expect(desktop.placeholder).toBe("");
  const describedBy = desktop.getAttribute("aria-describedby");
  expect(describedBy).toBeTruthy();
  expect(document.getElementById(describedBy!)?.textContent).toBe(`Suggestion: ${suggestion.text}, press Tab to use it`);
});

it("puts the suggestion in the box on Tab without sending it", async () => {
  const { desktop, calls } = await mountWithSuggestion();
  await key(desktop, { key: "Tab" });
  expect(desktop.value).toBe(suggestion.text);
  expect(calls.used).toEqual([suggestion.id]);
  expect(calls.sent).toEqual([]);
  expect(calls.dismissed).toEqual([]);
});

it("leaves Shift+Tab to the permission mode", async () => {
  const { desktop, calls } = await mountWithSuggestion();
  await key(desktop, { key: "Tab", shiftKey: true });
  expect(desktop.value).toBe("");
  expect(calls.used).toEqual([]);
});

it("does not send the suggestion on Enter in the empty box", async () => {
  const { desktop, calls } = await mountWithSuggestion();
  await key(desktop, { key: "Enter" });
  expect(calls.sent).toEqual([]);
  expect(calls.used).toEqual([]);
  expect(desktop.value).toBe("");
});

it("dismisses the suggestion when a character is typed", async () => {
  const { desktop, calls } = await mountWithSuggestion();
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!.call(desktop, "a");
    desktop.setSelectionRange(1, 1);
    desktop.dispatchEvent(new Event("input", { bubbles: true }));
  });
  expect(calls.dismissed).toEqual([suggestion.id]);
  expect(calls.used).toEqual([]);
});
