/**
 * Escape stops the running turn (ppm/152, from Claude Code 2.1.346's `escapeStopsClaude`):
 * only for the chat that owns the keyboard, only from the page or the composer, and never
 * while something open over the chat or a picker took the press first.
 */
import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(() => uninstallDom());

const { escapeStopsTurnNow, useEscapeStopsTurn, CHAT_COMPOSER_ATTR } = await import("../../src/web/lib/chat-escape-stop");
const { useSettingsStore } = await import("../../src/web/stores/settings-store");
const { usePanelStore } = await import("../../src/web/stores/panel-store");
const { useRef } = await import("react");

const base = {
  key: "Escape", defaultPrevented: false, isComposing: false, modifiers: false,
  enabled: true, isStreaming: true, owns: true, focusFree: true, overlayOpen: false,
};

describe("escapeStopsTurnNow", () => {
  it("stops a running turn on a bare Escape", () => {
    expect(escapeStopsTurnNow(base)).toBe(true);
  });
  it.each([
    ["another key", { key: "Enter" }],
    ["a press something already used", { defaultPrevented: true }],
    ["an IME composition", { isComposing: true }],
    ["a modifier held", { modifiers: true }],
    ["the setting off", { enabled: false }],
    ["no turn running", { isStreaming: false }],
    ["another tab owning the keyboard", { owns: false }],
    ["focus in another text field", { focusFree: false }],
    ["a menu or dialog open", { overlayOpen: true }],
  ])("does nothing for %s", (_label, patch) => {
    expect(escapeStopsTurnNow({ ...base, ...patch })).toBe(false);
  });
});

let stops = 0;
let streaming = true;
function Chat() {
  const root = useRef<HTMLDivElement>(null);
  useEscapeStopsTurn(root, streaming, () => { stops += 1; });
  return (
    <div data-tab-pool-id="t1">
      <div ref={root}>
        <textarea aria-label="Message" {...{ [CHAT_COMPOSER_ATTR]: "" }} />
        <input aria-label="Rename" />
      </div>
    </div>
  );
}

let view: Mounted | null = null;
beforeEach(async () => {
  stops = 0;
  streaming = true;
  useSettingsStore.setState({ escapeStopsTurn: true });
  usePanelStore.setState({ panels: { p1: { activeTabId: "t1", tabs: [] } } as never, focusedPanelId: "p1" } as never);
  view = await mount(<Chat />);
});
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const el of document.querySelectorAll("[data-test-overlay]")) el.remove();
});

function press(target: Element | Document, init: KeyboardEventInit = {}) {
  const e = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true, ...init });
  act(() => { target.dispatchEvent(e); });
  return e;
}

describe("useEscapeStopsTurn", () => {
  it("stops from the composer and from the page", () => {
    const composer = document.querySelector<HTMLTextAreaElement>("textarea")!;
    composer.focus();
    const e = press(composer);
    expect(stops).toBe(1);
    expect(e.defaultPrevented).toBe(true);
    composer.blur();
    press(document.body);
    expect(stops).toBe(2);
  });

  it("leaves Escape to another text field", () => {
    const rename = document.querySelector<HTMLInputElement>("input")!;
    rename.focus();
    press(rename);
    expect(stops).toBe(0);
  });

  it("lets a picker that took the press in the capture phase keep it", () => {
    const picker = (e: KeyboardEvent) => e.preventDefault();
    document.addEventListener("keydown", picker, true);
    try {
      press(document.body);
    } finally {
      document.removeEventListener("keydown", picker, true);
    }
    expect(stops).toBe(0);
  });

  it("closes a menu first: an open listbox keeps the turn running", () => {
    const menu = document.createElement("div");
    menu.setAttribute("role", "listbox");
    menu.setAttribute("data-test-overlay", "");
    document.body.appendChild(menu);
    press(document.body);
    expect(stops).toBe(0);
  });

  it("does nothing when the setting is off or no turn runs", () => {
    useSettingsStore.setState({ escapeStopsTurn: false });
    press(document.body);
    expect(stops).toBe(0);
  });

  it("does nothing for a chat in a tab that is not the focused panel's", () => {
    usePanelStore.setState({ panels: { p1: { activeTabId: "other", tabs: [] } } as never, focusedPanelId: "p1" } as never);
    press(document.body);
    expect(stops).toBe(0);
  });
});
