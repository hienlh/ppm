/**
 * The queue's buttons take the design rule's sizes (src/web/lib/control-size.ts): no 44px minimum on a phone. A row's
 * icon buttons are 22px there and "Send now" is a 26px text button. The browser e2e measures the drawn heights.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { QueuedMessagesStack } = await import("../../src/web/components/chat/queued-messages-stack");
const { PHONE_ICON_CONTROL_SIZE, TEXT_CONTROL_HEIGHT } = await import("../../src/web/lib/control-size");

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

it("sizes the row buttons and Send now by the design rule, with no 44px minimum", async () => {
  const messages = [{ id: "q1", content: "my follow-up", imageCount: 0, queuedAt: "2026-12-23T10:00:00Z", from: "user" as const }];
  view = await mount(<QueuedMessagesStack messages={messages} onSendNow={() => {}} onEdit={() => {}} onRemove={() => {}} />);
  const buttons = [...view.container.querySelectorAll("button")];
  const sendNow = buttons.find((b) => b.textContent?.includes("Send now"))!;
  const rowButtons = [...view.container.querySelectorAll("li button")];
  expect(rowButtons.length).toBe(2);
  for (const b of rowButtons) expect(b.className).toContain(PHONE_ICON_CONTROL_SIZE);
  expect(sendNow.className).toContain(TEXT_CONTROL_HEIGHT);
  for (const b of buttons) expect(b.className).not.toMatch(/(^|\s)(min-h-11|size-11)(\s|$)/);
});
