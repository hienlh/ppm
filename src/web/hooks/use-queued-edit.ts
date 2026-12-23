/**
 * A composer's edit of the person's own queued message, kept in place on the server (`queue_edit_start`): the message
 * stays queued and held while it is edited, and the edit, once sent, replaces it in one step (`replacesQueued`).
 *
 * The link (which message, since when) lives here and in the composer's draft (`queued-edit-draft.ts`), so a reload, a
 * reconnect or another device keeps it. Where the edit stands is read from the server's queue (`queuedEditStatus`):
 * still held, already sent, or back to waiting as it was (the time limit, or the editing tab went). An edit within
 * the time limit is taken back by itself after a reload or reconnect; past it, the composer says Send adds a new message.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { queuedEditStatus, type QueuedEditStatus, type QueuedMessage } from "../../shared/chat-queue";
import { QUEUED_EDIT_LIMIT_MS, type QueuedEditLink } from "@/lib/queued-edit-draft";

export interface QueuedEdit {
  link: QueuedEditLink | null;
  status: QueuedEditStatus | null;
  /** Edit: the message's text comes back to the composer (`takenBack`). */
  begin: (id: string) => void;
  /** Give the edit up: the message waits as it was. True when there was an edit to give up. */
  cancel: () => boolean;
  /** Forget the link, keeping the composer's text (its banner said what Send does). */
  dismiss: () => void;
  /** The message went back to waiting: hold it for this edit again, keeping the composer's text. */
  editAgain: () => void;
  /** At Send: the id to replace when the edit still holds its message, and the link is done either way. */
  consumeForSend: () => string | undefined;
}

export function useQueuedEdit({ queue, isConnected, draftReady, draftLink, refused, start, stop }: {
  queue: QueuedMessage[];
  isConnected: boolean;
  /** The draft has loaded: its link, if any, is adopted once. */
  draftReady: boolean;
  draftLink: QueuedEditLink | null | undefined;
  /** An edit the server just refused (not the person's message, or already read); a new object each time. */
  refused: { id: string } | null;
  start: (id: string, reclaim?: boolean) => void;
  stop: (id: string) => void;
}): QueuedEdit {
  const [link, setLink] = useState<QueuedEditLink | null>(null);
  const linkRef = useRef(link);
  linkRef.current = link;
  const status = queuedEditStatus(link?.id ?? null, queue);
  const statusRef = useRef(status);
  statusRef.current = status;
  // Asked for and not answered yet: the message is still waiting as it was, and shows as being edited meanwhile.
  const [pending, setPending] = useState(false);
  useEffect(() => {
    if (status !== "returned") setPending(false);
  }, [status]);

  const adopted = useRef(false);
  useEffect(() => {
    if (!draftReady || adopted.current) return;
    adopted.current = true;
    if (draftLink && !linkRef.current) setLink(draftLink);
  }, [draftReady, draftLink]);

  // A new edit refused leaves nothing behind; a taken-back one refused leaves the banner saying what Send does.
  const reclaiming = useRef(false);
  useEffect(() => {
    if (!refused || linkRef.current?.id !== refused.id) return;
    setPending(false);
    if (!reclaiming.current) setLink(null);
  }, [refused]);

  // Taken back once per connection: after a reload, a reconnect, or opening the draft on another device.
  const tried = useRef(new Set<string>());
  useEffect(() => {
    if (!isConnected) { tried.current.clear(); return; }
    if (!link || status !== "returned" || tried.current.has(link.id)) return;
    if (Date.now() - link.since >= QUEUED_EDIT_LIMIT_MS) return;
    tried.current.add(link.id);
    reclaiming.current = true;
    setPending(true);
    start(link.id, true);
  }, [isConnected, link, status, start]);

  const begin = useCallback((id: string) => {
    tried.current.add(id);
    reclaiming.current = false;
    setLink({ id, since: Date.now() });
    setPending(true);
    start(id);
  }, [start]);
  const cancel = useCallback(() => {
    const current = linkRef.current;
    if (!current) return false;
    if (statusRef.current !== "sent") stop(current.id);
    setLink(null);
    setPending(false);
    return true;
  }, [stop]);
  const dismiss = useCallback(() => setLink(null), []);
  const editAgain = useCallback(() => {
    const current = linkRef.current;
    if (!current) return;
    reclaiming.current = true;
    setLink({ id: current.id, since: Date.now() });
    setPending(true);
    start(current.id, true);
  }, [start]);
  const consumeForSend = useCallback(() => {
    const current = linkRef.current;
    if (!current) return undefined;
    setLink(null);
    return statusRef.current === "editing" ? current.id : undefined;
  }, []);
  return { link, status: pending && status === "returned" ? "editing" : status, begin, cancel, dismiss, editAgain, consumeForSend };
}
