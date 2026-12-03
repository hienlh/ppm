/**
 * A key typed with focus inside a remote desktop viewer belongs to the machine: PPM's own global
 * shortcuts stand aside (Ctrl+N there once also opened an "Untitled-1" editor tab), while the same
 * key anywhere else in the page is still PPM's.
 */
import { afterAll, describe, expect, it } from "bun:test";
import { mount, uninstallDom } from "../../helpers/react-dom.tsx";

afterAll(uninstallDom);

const { act } = await import("react");
const { useGlobalKeybindings } = await import("../../../src/web/hooks/use-global-keybindings");
const { useTabStore } = await import("../../../src/web/stores/tab-store");
const { insideKeyboardOwner, KEYBOARD_OWNER_ATTR } = await import("../../../src/web/lib/keyboard-owner");

function Shortcuts() {
  useGlobalKeybindings();
  return null;
}

const ctrlN = (target: EventTarget) => act(async () => {
  target.dispatchEvent(new KeyboardEvent("keydown", { key: "n", code: "KeyN", ctrlKey: true, bubbles: true, cancelable: true }));
  await new Promise((r) => setTimeout(r, 20));
});

describe("PPM's shortcuts and a remote desktop viewer", () => {
  it("knows what is inside a viewer", () => {
    const owner = document.createElement("div");
    owner.setAttribute(KEYBOARD_OWNER_ATTR, "remote-viewer");
    const canvas = document.createElement("canvas");
    owner.appendChild(canvas);
    expect(insideKeyboardOwner(canvas)).toBe(true);
    expect(insideKeyboardOwner(owner)).toBe(true);
    expect(insideKeyboardOwner(document.body)).toBe(false);
    expect(insideKeyboardOwner(null)).toBe(false);
  });

  it("Ctrl+N inside the viewer opens nothing in PPM; outside it is PPM's new file", async () => {
    let calls = 0;
    const real = useTabStore.getState().openNewFile;
    useTabStore.setState({ openNewFile: () => { calls++; return ""; } });
    const owner = document.createElement("div");
    owner.setAttribute(KEYBOARD_OWNER_ATTR, "remote-viewer");
    const canvas = document.createElement("canvas");
    const keyboardField = document.createElement("input");
    owner.append(canvas, keyboardField);
    document.body.appendChild(owner);
    const view = await mount(<Shortcuts />);
    try {
      await ctrlN(canvas);
      await ctrlN(keyboardField);
      expect(calls).toBe(0);
      await ctrlN(document.body);
      expect(calls).toBe(1);
    } finally {
      await view.unmount();
      owner.remove();
      useTabStore.setState({ openNewFile: real });
    }
  });
});
