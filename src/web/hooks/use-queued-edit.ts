/**
 * A composer's edit of the person's own queued message, kept in place on the server (`queue_edit_start`): the message
 * stays queued and held while it is edited, and the edit, once sent, replaces it in one step (`replacesQueued`).
 *
 * The link (which message, since when) lives here and in the composer's draft (`queued-edit-draft.ts`), so a reload, a
 * reconnect or another device keeps it. Where the edit stands is read from the server's queue (`queuedEditStatus`):
 * still held (a closed or reloaded tab gives nothing up), already sent, back to waiting (another tab cancelled it), or
 * paused after the 15-minute limit. An edit the server no longer holds is never taken back by itself: the banner says
 * what happened and offers Edit again.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { queuedEditStatus, type QueuedEditStatus, type QueuedMessage } from "../../shared/chat-queue";
import type { QueuedEditLink } from "@/lib/queued-edit-draft";

/**
 * What the banner says: where the edit stands, or `reading` when the server refused it because the AI had already
 * started reading the message (the person's changed text stays, and Send adds it as a new message).
 */
export type QueuedEditView = QueuedEditStatus | "reading";

export interface QueuedEdit {
  link: QueuedEditLink | null;
  status: QueuedEditView | null;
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

export function useQueuedEdit({ queue, draftReady, draftLink, refused, start, stop }: {
  queue: QueuedMessage[];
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
  const pendingRef = useRef(pending);
  pendingRef.current = pending;
  useEffect(() => {
    if (status !== "returned" && status !== "paused") setPending(false);
  }, [status]);

  const adopted = useRef(false);
  useEffect(() => {
    if (!draftReady || adopted.current) return;
    adopted.current = true;
    if (draftLink && !linkRef.current) setLink(draftLink);
  }, [draftReady, draftLink]);

  // A refused edit keeps its link: the composer takes untouched text out again (and dismisses), and changed text stays
  // with a banner saying the original is already being read. A taken-back edit refused just stops waiting.
  const reclaiming = useRef(false);
  const [refusedEdit, setRefusedEdit] = useState(false);
  const refusedRef = useRef(refusedEdit);
  refusedRef.current = refusedEdit;
  useEffect(() => {
    if (!refused || linkRef.current?.id !== refused.id) return;
    setPending(false);
    if (!reclaiming.current) setRefusedEdit(true);
  }, [refused]);

  // Nothing takes an edit back by itself. A held edit survives a reload, a reconnect and a closed tab on the server, so a
  // draft whose message is not held any more means a tab cancelled it: taking it back would undo that Cancel (a tab
  // restored in the background, or a draft saved before the Cancel, would do it unseen). The banner offers Edit again.

  const begin = useCallback((id: string) => {
    reclaiming.current = false;
    setRefusedEdit(false);
    setLink({ id, since: Date.now() });
    setPending(true);
    start(id);
  }, [start]);
  const cancel = useCallback(() => {
    const current = linkRef.current;
    if (!current) return false;
    if (statusRef.current !== "sent" && !refusedRef.current) stop(current.id);
    setLink(null);
    setPending(false);
    setRefusedEdit(false);
    return true;
  }, [stop]);
  const dismiss = useCallback(() => { setLink(null); setRefusedEdit(false); }, []);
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
    const refusedNow = refusedRef.current;
    setRefusedEdit(false);
    // An edit the server has not confirmed yet still replaces: this socket's start went out before this Send, and the
    // server reads them in order, so it holds the message by then; refused, the replace is refused and the text returns.
    return (statusRef.current === "editing" || pendingRef.current) && !refusedNow ? current.id : undefined;
  }, []);
  const view: QueuedEditView | null = link && refusedEdit ? "reading" : pending && (status === "returned" || status === "paused") ? "editing" : status;
  return { link, status: view, begin, cancel, dismiss, editAgain, consumeForSend };
}
