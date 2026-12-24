/**
 * The composer's JS resize fallback, used where the browser has no `field-sizing: content` (Safari
 * before 18.2, Chrome before 123): the phone textarea grows to the 128px its `max-h-32` allows, the
 * desktop one to 160px (TS 3c606f0b5).
 */
import { afterAll, afterEach, expect, it, spyOn } from "bun:test";
import { act } from "react";
import { installDom, uninstallDom, mount, type Mounted } from "./helpers/react-dom";

installDom();
// No `field-sizing` support, so the composer takes the JS fallback.
const realCss = (globalThis as { CSS?: unknown }).CSS;
(globalThis as { CSS?: unknown }).CSS = { supports: () => false };
afterAll(() => {
  (globalThis as { CSS?: unknown }).CSS = realCss;
  uninstallDom();
});
const { MessageInput } = await import("../../src/web/components/chat/message-input");
const { api } = await import("../../src/web/lib/api-client");

let view: Mounted | null = null;
const spies: Array<{ mockRestore(): void }> = [];
afterEach(async () => {
  await view?.unmount();
  view = null;
  for (const spy of spies.splice(0)) spy.mockRestore();
});

async function mountComposer() {
  spies.push(spyOn(api, "get").mockImplementation(((path: string) =>
    Promise.resolve(path.includes("/chat/slash-items") ? { items: [], recentNames: [] } : [])) as typeof api.get));
  view = await mount(<MessageInput projectName="ppm" onSend={() => {}} />);
  // The phone textarea comes first in the DOM, the desktop one second.
  const [phone, desktop] = view.container.querySelectorAll("textarea") as unknown as HTMLTextAreaElement[];
  return { phone: phone!, desktop: desktop! };
}

/** Types a long text into `el`, whose content is 400px tall, and lets the resize frame run. */
async function typeTall(el: HTMLTextAreaElement) {
  Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => 400 });
  const setValue = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), "value")!.set!;
  await act(async () => {
    setValue.call(el, "line\n".repeat(30));
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => {
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
  });
}

it("grows the phone textarea to 128px, as far as its max-h-32 allows", async () => {
  const { phone } = await mountComposer();
  expect(phone.className).toContain("max-h-32");
  await typeTall(phone);
  expect(phone.style.height).toBe("128px");
});

it("grows the desktop textarea to 160px", async () => {
  const { desktop } = await mountComposer();
  await typeTall(desktop);
  expect(desktop.style.height).toBe("160px");
});
