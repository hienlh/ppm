/**
 * Editing the person's own queued message in place: it stays queued, held and marked while edited; Send replaces it
 * (`replacesQueued`); Cancel leaves it as it was and empties the composer. The link lives in the composer's draft, so
 * a reload takes the edit back within the time limit, and the banner says what Send does when the original already
 * went out or went back to waiting. The browser e2e drives the real server.
 */
import { afterAll, afterEach, expect, it } from "bun:test";
import { useEffect } from "react";
import { click, installDom, mount, uninstallDom, type Mounted } from "./helpers/react-dom";

installDom();
afterAll(uninstallDom);
const { queuedEditStatus, queueEditStartFrame, queueEditCancelFrame } = await import("../../src/shared/chat-queue");
const { splitQueuedEditLink, withQueuedEditLink, queuedEditBlocked, QUEUED_EDIT_BLOCKED } = await import("../../src/web/lib/queued-edit-draft");
const { QueuedMessagesStack } = await import("../../src/web/components/chat/queued-messages-stack");
const { QueuedEditBanner } = await import("../../src/web/components/chat/queued-edit-banner");
const { useQueuedEdit } = await import("../../src/web/hooks/use-queued-edit");
type QueuedEdit = ReturnType<typeof useQueuedEdit>;
type Queued = import("../../src/shared/chat-queue").QueuedMessage;

const q = (id: string, content: string, extra: Partial<Queued> = {}): Queued => ({ id, content, imageCount: 0, queuedAt: "2026-12-23T10:00:00Z", from: "user", ...extra });

let view: Mounted | null = null;
afterEach(async () => { await view?.unmount(); view = null; });

it("reads where an edit stands from the server's queue", () => {
  expect(queuedEditStatus(null, [])).toBeNull();
  expect(queuedEditStatus("a", [q("a", "x", { editing: true })])).toBe("editing");
  expect(queuedEditStatus("a", [q("a", "x")])).toBe("returned");
  expect(queuedEditStatus("a", [q("b", "x")])).toBe("sent");
  expect(queuedEditStatus("a", [q("a", "x", { paused: true })])).toBe("paused");
  expect(JSON.parse(queueEditStartFrame("a"))).toEqual({ type: "queue_edit_start", id: "a" });
  expect(JSON.parse(queueEditCancelFrame("a"))).toEqual({ type: "queue_edit_cancel", id: "a" });
});

it("keeps the link in front of the draft text and takes it off again", () => {
  const stored = withQueuedEditLink("edited text", { id: "a", since: 5 });
  expect(stored.endsWith("edited text")).toBe(true);
  expect(splitQueuedEditLink(stored)).toEqual({ content: "edited text", link: { id: "a", since: 5 } });
  expect(splitQueuedEditLink("plain")).toEqual({ content: "plain", link: null });
  expect(withQueuedEditLink("plain", null)).toBe("plain");
  expect(splitQueuedEditLink("<ppm-queued-edit-v1>{bad</ppm-queued-edit-v1>\ntext")).toEqual({ content: "text", link: null });
});

it("marks a message being edited on every device and offers no second Edit on it; X stays", async () => {
  view = await mount(<QueuedMessagesStack messages={[q("a", "being edited", { editing: true }), q("b", "waiting")]} onSendNow={() => {}} onEdit={() => {}} onRemove={() => {}} />);
  const rows = [...view.container.querySelectorAll("li")];
  expect(rows[0]!.querySelector('[data-testid="queued-being-edited"]')?.textContent).toBe("Being edited");
  expect(rows[0]!.querySelector('[aria-label="Edit queued message"]')).toBeNull();
  expect(rows[0]!.querySelector('[aria-label="Remove queued message"]')).not.toBeNull();
  expect(rows[1]!.querySelector('[aria-label="Edit queued message"]')).not.toBeNull();
});

it("says what Send does in each state", async () => {
  const calls: string[] = [];
  const banner = (status: "editing" | "sent" | "returned" | null) => (
    <QueuedEditBanner status={status} onCancel={() => calls.push("cancel")} onDismiss={() => calls.push("dismiss")} onEditAgain={() => calls.push("again")} />
  );
  view = await mount(banner("editing"));
  expect(view.container.textContent).toContain("Editing a queued message");
  await click([...view.container.querySelectorAll("button")].find((b) => b.textContent === "Cancel edit")!);
  await view.rerender(banner("sent"));
  expect(view.container.textContent).toContain("The original was already sent; Send adds this as a new message.");
  await view.rerender(banner("returned"));
  expect(view.container.textContent).toContain("The original went back to the queue as it was; Send adds this as a new message.");
  await click([...view.container.querySelectorAll("button")].find((b) => b.textContent === "Edit again")!);
  await view.rerender(banner(null));
  expect(view.container.textContent).toBe("");
  expect(calls).toEqual(["cancel", "again"]);
});

/** Runs the hook with the given props and hands its latest value out. */
function Probe(props: Parameters<typeof useQueuedEdit>[0] & { out: { current: QueuedEdit | null } }) {
  const { out, ...rest } = props;
  const edit = useQueuedEdit(rest);
  useEffect(() => { out.current = edit; });
  return null;
}

it("Edit, Send and Cancel: only an edit that holds its message replaces it", async () => {
  const starts: [string, boolean | undefined][] = [], stops: string[] = [];
  const out = { current: null as QueuedEdit | null };
  const props = (queue: Queued[]) => ({ queue, draftReady: true, draftLink: null, refused: null,
    start: (id: string, reclaim?: boolean) => starts.push([id, reclaim]), stop: (id: string) => stops.push(id), out });
  view = await mount(<Probe {...props([q("a", "x")])} />);
  const { act } = await import("react");
  await act(async () => out.current!.begin("a"));
  expect(starts).toEqual([["a", undefined]]);
  expect(out.current!.status).toBe("editing");
  await view.rerender(<Probe {...props([q("a", "x", { editing: true })])} />);
  let replaces: string | undefined;
  await act(async () => { replaces = out.current!.consumeForSend(); });
  expect(replaces).toBe("a");
  expect(out.current!.status).toBeNull();

  // Cancel gives the edit up on the server and says there was one to give up.
  await act(async () => out.current!.begin("a"));
  let cancelled = false;
  await act(async () => { cancelled = out.current!.cancel(); });
  expect(cancelled).toBe(true);
  expect(stops).toEqual(["a"]);

  // The original went out meanwhile: Send adds a new message.
  await act(async () => out.current!.begin("a"));
  await view.rerender(<Probe {...props([])} />);
  expect(out.current!.status).toBe("sent");
  await act(async () => { replaces = out.current!.consumeForSend(); });
  expect(replaces).toBeUndefined();
});

it("never takes an edit back by itself: a draft whose message went back to waiting shows it and offers Edit again", async () => {
  const starts: [string, boolean | undefined][] = [];
  const out = { current: null as QueuedEdit | null };
  // Connected, as a tab that reloads or reconnects is: an older hook took the edit back then.
  const props = (since: number) => ({ queue: [q("a", "x")], isConnected: true, draftReady: true, draftLink: { id: "a", since }, refused: null,
    start: (id: string, reclaim?: boolean) => starts.push([id, reclaim]), stop: () => {}, out });
  view = await mount(<Probe {...props(Date.now() - 60_000)} />);
  expect(starts).toEqual([]);
  expect(out.current!.status).toBe("returned");
  const { act } = await import("react");
  await act(async () => out.current!.editAgain());
  expect(starts).toEqual([["a", true]]);
  expect(out.current!.status).toBe("editing");
});

it("an edit the server refused keeps its link, reads as already being read, and never replaces", async () => {
  const out = { current: null as QueuedEdit | null };
  const props = (refused: { id: string } | null) => ({ queue: [q("a", "x")], draftReady: true, draftLink: null, refused,
    start: () => {}, stop: () => {}, out });
  view = await mount(<Probe {...props(null)} />);
  const { act } = await import("react");
  await act(async () => out.current!.begin("a"));
  await view.rerender(<Probe {...props({ id: "a" })} />);
  // The composer takes untouched text out and dismisses; changed text stays, and Send must not replace.
  expect(out.current!.link?.id).toBe("a");
  expect(out.current!.status).toBe("reading");
  let replaces: string | undefined = "x";
  await act(async () => { replaces = out.current!.consumeForSend(); });
  expect(replaces).toBeUndefined();
  expect(out.current!.status).toBeNull();
});

it("says a refused edit's original is already being read", async () => {
  view = await mount(<QueuedEditBanner status="reading" onCancel={() => {}} onDismiss={() => {}} onEditAgain={() => {}} />);
  expect(view.container.textContent).toContain("The original is already being read; Send adds this as a new message.");
  expect([...view.container.querySelectorAll("button")].some((b) => b.textContent === "Cancel edit")).toBe(false);
});

it("Edit begins only in an empty composer", () => {
  expect(queuedEditBlocked("")).toBe(false);
  expect(queuedEditBlocked("  	 ")).toBe(false);
  expect(queuedEditBlocked("half a thought")).toBe(true);
  expect(QUEUED_EDIT_BLOCKED).toBe("Send or clear what you are typing first");
});

it("says how many images stay with the message being edited", async () => {
  view = await mount(<QueuedEditBanner status="editing" imagesKept={1} onCancel={() => {}} onDismiss={() => {}} onEditAgain={() => {}} />);
  expect(view.container.textContent).toContain("Editing a queued message · 1 image kept");
  await view.rerender(<QueuedEditBanner status="editing" imagesKept={3} onCancel={() => {}} onDismiss={() => {}} onEditAgain={() => {}} />);
  expect(view.container.textContent).toContain("3 images kept");
  await view.rerender(<QueuedEditBanner status="sent" imagesKept={3} onCancel={() => {}} onDismiss={() => {}} onEditAgain={() => {}} />);
  expect(view.container.textContent).not.toContain("kept");
});

it("says the edit time ran out and offers to edit again", async () => {
  const calls: string[] = [];
  view = await mount(<QueuedEditBanner status="paused" onCancel={() => {}} onDismiss={() => {}} onEditAgain={() => calls.push("again")} />);
  expect(view.container.textContent).toContain("The edit time ran out; the original is paused in the queue");
  await click([...view.container.querySelectorAll("button")].find((b) => b.textContent === "Edit again")!);
  expect(calls).toEqual(["again"]);
});

it("a Send right after Edit, before the server confirmed it, still replaces", async () => {
  const out = { current: null as QueuedEdit | null };
  const props = { queue: [q("a", "x")], draftReady: true, draftLink: null, refused: null, start: () => {}, stop: () => {}, out };
  view = await mount(<Probe {...props} />);
  const { act } = await import("react");
  await act(async () => out.current!.begin("a"));
  let replaces: string | undefined;
  await act(async () => { replaces = out.current!.consumeForSend(); });
  expect(replaces).toBe("a");
});
