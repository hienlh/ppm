/**
 * Only the person's own queued message has an Edit button: Edit takes a message out of the queue into the composer,
 * and one PPM, another chat or the PPM Assistant sent, never sent again, would be gone with no one knowing. X still
 * removes any message, and says so to the server (`discard`), which refuses a take-back without it for those.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { QueuedMessagesStack } = await import("../../src/web/components/chat/queued-messages-stack");
const { canEditQueued, queueTakeBackFrame } = await import("../../src/shared/chat-queue");

const queued = (id: string, content: string, from?: "user" | "ai" | "ppm") => ({
  id, content, imageCount: 0, queuedAt: "2026-12-23T10:00:00Z", ...(from ? { from } : {}),
});

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

const rowOf = (text: string) =>
  [...view!.container.querySelectorAll("li")].find((li) => li.textContent?.includes(text)) ?? null;
const editIn = (row: Element | null) => row?.querySelector('[aria-label="Edit queued message"]') ?? null;
const removeIn = (row: Element | null) => row?.querySelector('[aria-label="Remove queued message"]') ?? null;

it("shows Edit on the person's message only, never on an AI's or PPM's own; X on every one", async () => {
  const messages = [
    queued("q1", "my follow-up", "user"),
    queued("q2", "report from the worker", "ai"),
    queued("q3", "every morning", "ppm"),
    queued("q4", "from an older server"),
  ];
  view = await mount(<QueuedMessagesStack messages={messages} onSendNow={() => {}} onEdit={() => {}} onRemove={() => {}} />);
  expect(editIn(rowOf("my follow-up"))).not.toBeNull();
  expect(editIn(rowOf("report from the worker"))).toBeNull();
  expect(editIn(rowOf("every morning"))).toBeNull();
  expect(editIn(rowOf("from an older server"))).not.toBeNull();
  for (const text of ["my follow-up", "report from the worker", "every morning", "from an older server"]) {
    expect(removeIn(rowOf(text))).not.toBeNull();
  }
});

it("X on an AI's message removes it", async () => {
  const removed: string[] = [];
  view = await mount(
    <QueuedMessagesStack messages={[queued("q2", "report from the worker", "ai")]} onSendNow={() => {}} onEdit={() => {}} onRemove={(id) => removed.push(id)} />,
  );
  await click(removeIn(rowOf("report from the worker")));
  expect(removed).toEqual(["q2"]);
});

it("only the person's own message is editable; an entry with no sender stays editable", () => {
  expect(canEditQueued(queued("a", "x", "ai"))).toBe(false);
  expect(canEditQueued(queued("b", "x", "user"))).toBe(true);
  expect(canEditQueued(queued("c", "x", "ppm"))).toBe(false);
  expect(canEditQueued(queued("d", "x"))).toBe(true);
});

it("X tells the server it discards; Edit sends the frame it always did", () => {
  expect(JSON.parse(queueTakeBackFrame("q2", true))).toEqual({ type: "queue_take_back", id: "q2", discard: true });
  expect(JSON.parse(queueTakeBackFrame("q1", false))).toEqual({ type: "queue_take_back", id: "q1" });
});
