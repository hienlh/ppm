/**
 * Messages a person sent while the AI was working, waiting to reach it (Claude Code's queue).
 *
 * The server holds the list per session and sends the whole of it as `queue_state` whenever it
 * changes and in every greeting, so every device shows the same stack. A message leaves the list
 * when the provider starts reading it (it then appears in the conversation), when it is taken
 * back, or when it is removed. Stop sends none of it: what was queued stays, held, until the
 * person sends or edits it.
 */

/**
 * Who sent a queued message, as the server read it from its own flags (never from the words): the person (`user`),
 * another chat or the PPM Assistant (`ai`), or PPM itself (`ppm`: a schedule, a note, a watch report). An older
 * server sends none.
 */
export type QueuedMessageSender = "user" | "ai" | "ppm";

export interface QueuedMessage {
  /** The id the provider knows it by (Claude's command uuid); stable for the message's life. */
  id: string;
  content: string;
  imageCount: number;
  /** The sending browser's id for it, so that browser can tie the echo to its own send. */
  clientMessageId?: string;
  queuedAt: string;
  /** Kept through a Stop: it goes out only when the person sends it (Send now) or edits it. */
  paused?: true;
  from?: QueuedMessageSender;
  /**
   * The person is editing it in a composer: it stays here, in its place, and is not sent until the edit is sent (which
   * replaces it), cancelled, its tab goes, or 15 minutes pass.
   */
  editing?: true;
}

/**
 * Whether Edit may take this message back into the composer: only the person's own. One PPM, another chat or the PPM
 * Assistant sent, taken out and never sent again, would be gone with no one knowing. The server refuses that edit
 * too. An entry from an older server, which names no sender, stays editable as it always was.
 */
export function canEditQueued(message: Pick<QueuedMessage, "from">): boolean {
  return message.from === undefined || message.from === "user";
}

/**
 * The frame that takes a queued message back. `discard` (X) says nothing should come back to the composer, which the
 * server needs to remove a message an AI sent; Edit sends the frame it always did.
 */
export function queueTakeBackFrame(id: string, discard: boolean): string {
  return JSON.stringify(discard ? { type: "queue_take_back", id, discard: true } : { type: "queue_take_back", id });
}

/** What a provider reports about one queued message: Claude's `command_lifecycle` states. */
export type QueueLifecycleState = "queued" | "started" | "completed" | "cancelled";

export const QUEUE_LIFECYCLE_STATES: readonly QueueLifecycleState[] = ["queued", "started", "completed", "cancelled"];

/** Server → browser: the session's queue, in the order it will be read. */
export interface QueueStateEvent {
  type: "queue_state";
  queue: QueuedMessage[];
}

/** Queued messages held by PPM go out as one message, the way Claude coalesces what it had queued. */
export function joinQueuedContent(contents: readonly string[]): string {
  return contents.map((c) => c.trim()).filter(Boolean).join("\n\n");
}

/** Edit: the message stays queued, marked `editing`; the server answers this tab alone with `queue_edit_started`. */
export function queueEditStartFrame(id: string): string {
  return JSON.stringify({ type: "queue_edit_start", id });
}

/** Cancel the edit: the message goes back to waiting as it was. */
export function queueEditCancelFrame(id: string): string {
  return JSON.stringify({ type: "queue_edit_cancel", id });
}

/** The server's answer to `queue_edit_start`: the message's text, or why it cannot be edited. */
export interface QueueEditStartedEvent {
  type: "queue_edit_started";
  id: string;
  content?: string;
  imageCount?: number;
  error?: string;
}

/**
 * Where a composer's edit of a queued message stands, from the server's queue:
 * - `editing`: still queued and held for the edit; Send replaces it.
 * - `sent`: no longer queued (the AI read it, or it was removed); Send adds a new message.
 * - `returned`: queued again as it was (another tab cancelled the edit); Send adds a new message.
 * - `paused`: the edit's 15 minutes ran out; the original waits paused, as after a Stop, for the person to resume, edit
 *   or remove it.
 */
export type QueuedEditStatus = "editing" | "sent" | "returned" | "paused";

export function queuedEditStatus(id: string | null, queue: readonly Pick<QueuedMessage, "id" | "editing" | "paused">[]): QueuedEditStatus | null {
  if (!id) return null;
  const entry = queue.find((m) => m.id === id);
  if (!entry) return "sent";
  if (entry.editing) return "editing";
  return entry.paused ? "paused" : "returned";
}
