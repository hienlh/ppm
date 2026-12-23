import { useState, useEffect, useRef, useCallback } from "react";
import { api, projectUrl } from "@/lib/api-client";
import type { ReplyReference } from "../../shared/chat-reply";
import type { TurnReference } from "../../shared/chat-turn-ref";
import { decodeMessageBlocks, encodeMessageBlocks } from "../../shared/chat-message-blocks";
import { getPrepare } from "@/lib/new-chat-prepare-client";
import { chatDraftStorageKey } from "@/lib/new-chat-draft-discard";
import { parseStoredVoiceDraft, type StoredVoiceDraft } from "../../shared/voice-draft";
import { isNewChatDraftId, newChatDraftId } from "../../shared/new-chat-draft";
import { splitQueuedEditLink, withQueuedEditLink, type QueuedEditLink } from "@/lib/queued-edit-draft";

export interface DraftAttachment {
  name: string;
  path: string;
}

interface DraftState {
  content: string;
  attachments: DraftAttachment[];
  replyTo: ReplyReference | null;
  /** The composer's resolved turn chips, kept as the message's own block in the stored text. */
  turnRefs: TurnReference[] | null;
  /** The composer's voice message: its uploaded recording and, once it was there, its transcript. */
  voice: StoredVoiceDraft | null;
  /** The queued message this text is an edit of (`queued-edit-draft.ts`). */
  queuedEdit?: QueuedEditLink | null;
}

/** What a draft keeps besides its text: the same blocks the message will carry. */
export interface DraftBlocks {
  replyTo?: ReplyReference | null;
  turnRefs?: readonly TurnReference[] | null;
  voice?: StoredVoiceDraft | null;
  queuedEdit?: QueuedEditLink | null;
}

/**
 * How long the chat composer may stay hidden waiting for a draft. The composer
 * is gated on `draftLoading`, so a slow or stalled load must not leave the user
 * with no way to type.
 */
const GATE_RELEASE_MS = 3_000;

interface DraftResult {
  content: string;
  attachments: string; // JSON string
  /** Absent from a server older than voice drafts; checked again here, as user data from any device. */
  voice?: unknown;
  updatedAt: string;
}

export function useDraft(projectName: string, sessionId: string | null, tabId?: string) {
  // The server save is debounced and can fail while offline. Keep the visible
  // composer's draft in this browser tab too, including across a recovery reload.
  const keyForSession = useCallback((id: string | null) =>
    chatDraftStorageKey(projectName, tabId ?? null, id), [projectName, tabId]);
  const localKey = keyForSession(sessionId);
  const readLocalDraft = (key: string): DraftState | null => {
    try {
      const value = JSON.parse(sessionStorage.getItem(key) ?? "null");
      if (typeof value?.content !== "string" || !Array.isArray(value.attachments)) return null;
      const { content, link } = splitQueuedEditLink(value.content);
      return { ...decodeMessageBlocks(content), queuedEdit: link, attachments: value.attachments.filter(
        (a: DraftAttachment) => typeof a?.name === "string" && typeof a?.path === "string",
      ), voice: parseStoredVoiceDraft(value.voice) };
    } catch { return null; }
  };
  const [recoveredDraft] = useState<DraftState | null>(() => readLocalDraft(localKey));
  const recoveryRef = useRef({ projectName, sessionId, draft: recoveredDraft });
  const localKeyRef = useRef(localKey);
  localKeyRef.current = localKey;
  const [draft, setDraft] = useState<DraftState | null>(recoveredDraft);
  const [draftKey, setDraftKey] = useState(localKey);
  const [loading, setLoading] = useState(true);
  const timerRef = useRef<ReturnType<typeof setTimeout>>(undefined);
  const sessionRef = useRef(sessionId);
  const editRevision = useRef(0);
  sessionRef.current = sessionId;

  // A tab with no session keeps a draft of its own on the server (`new-chat-draft.ts`).
  const newDraftId = newChatDraftId(tabId);
  const effectiveId = sessionId ?? newDraftId;

  // Load draft on mount / session change
  useEffect(() => {
    if (!projectName) {
      setLoading(false);
      return;
    }
    let cancelled = false;
    const revision = editRevision.current;
    // StrictMode repeats mount effects. Keep the recovered value for both
    // runs, but never reuse it after navigating to another conversation.
    if (recoveryRef.current.projectName !== projectName || recoveryRef.current.sessionId !== sessionId) {
      recoveryRef.current = { projectName, sessionId, draft: readLocalDraft(localKey) };
    }
    const keepRecoveredDraft = recoveryRef.current.draft !== null;
    setLoading(true);
    if (draftKey !== localKey) {
      setDraft(recoveryRef.current.draft);
      setDraftKey(localKey);
    }
    // Releasing the gate only reveals the composer; a draft arriving afterwards
    // is still applied, and MessageInput refuses to overwrite typed text.
    const releaseTimer = setTimeout(() => {
      if (!cancelled) setLoading(false);
    }, GATE_RELEASE_MS);
    const fetchFromServer = () => api.get<DraftResult | null>(
      `${projectUrl(projectName)}/chat/drafts/${encodeURIComponent(effectiveId)}`,
    );
    // A sessionless tab's `/chat/prepare` already read the tab's new-chat draft; joining it
    // (rather than also GETting) only falls back to the plain fetch when the prepare
    // request itself failed — a `draft: null` inside a settled response means "no draft"
    // and is used as-is, the same as the GET path's own null case below.
    const prepared = sessionId === null && tabId ? getPrepare(tabId) : undefined;
    const request = prepared ? prepared.then((result) => result.draft, fetchFromServer) : fetchFromServer();
    request
      .then((data) => {
        if (cancelled || keepRecoveredDraft || editRevision.current !== revision) return;
        if (data) {
          let attachments: DraftAttachment[] = [];
          try { attachments = JSON.parse(data.attachments); } catch { /* ignore */ }
          const { content, link } = splitQueuedEditLink(data.content);
          setDraft({ ...decodeMessageBlocks(content), queuedEdit: link, attachments, voice: parseStoredVoiceDraft(data.voice) });
        } else {
          setDraft(null);
        }
      })
      .catch(() => { if (!cancelled && !keepRecoveredDraft && editRevision.current === revision) setDraft(null); })
      .finally(() => {
        clearTimeout(releaseTimer);
        if (!cancelled) setLoading(false);
      });
    return () => { cancelled = true; clearTimeout(releaseTimer); };
  }, [projectName, effectiveId, tabId, sessionId]);

  // Debounced save (1s)
  const save = useCallback(
    (content: string, attachments?: DraftAttachment[], blocks?: DraftBlocks) => {
      const storedContent = withQueuedEditLink(
        encodeMessageBlocks(content, { replyTo: blocks?.replyTo, turnRefs: blocks?.turnRefs?.length ? blocks.turnRefs : null }),
        blocks?.queuedEdit,
      );
      // Always sent, null included: a PUT with no voice key keeps the stored one (older bundles).
      const voice = blocks?.voice ?? null;
      ++editRevision.current;
      recoveryRef.current.draft = null;
      if (!projectName) return;
      try {
        sessionStorage.setItem(localKeyRef.current, JSON.stringify({ content: storedContent, attachments: attachments ?? [], voice }));
      } catch { /* Storage may be unavailable; the server draft still applies. */ }
      if (timerRef.current) clearTimeout(timerRef.current);
      const id = sessionRef.current ?? newDraftId;
      timerRef.current = setTimeout(() => {
        api
          .put(
            `${projectUrl(projectName)}/chat/drafts/${encodeURIComponent(id)}`,
            { content: storedContent, attachments: JSON.stringify(attachments ?? []), voice },
          )
          .catch(() => {});
      }, 1000);
    },
    [projectName, newDraftId],
  );

  /**
   * Drop a save that is still waiting on the debounce, without touching the server.
   *
   * Called at Enter. The save is armed for the session the text was typed under, and the
   * send clears that session's draft as soon as the message reaches a socket — usually
   * inside that second — so a save left armed would land after the clear and write the
   * message just sent back as the draft, to reappear in the composer as if unsent.
   */
  const cancelPendingSave = useCallback(() => {
    if (timerRef.current) clearTimeout(timerRef.current);
    timerRef.current = undefined;
  }, []);

  /**
   * Let go of the loaded draft, leaving the server row and this tab's stored copy as they are.
   *
   * Called when a new tab's first send takes the composer's text. That send clears its draft
   * only once the message reaches a socket, so until then the loaded draft would still be
   * handed back as the composer's `initialValue` — and a failed send refilled the emptied
   * composer with it before giving the message back, which put the text in twice (ppm/45).
   */
  const forgetLoaded = useCallback(() => {
    ++editRevision.current;
    recoveryRef.current.draft = null;
    setDraft(null);
  }, []);

  // Only explicit create/fork transitions move the unsent draft. Picking an
  // unrelated history session must leave its draft under the original owner.
  const moveDraft = useCallback((nextSessionId: string) => {
    const oldKey = localKeyRef.current;
    const nextKey = keyForSession(nextSessionId);
    if (oldKey === nextKey) return;
    try {
      const value = sessionStorage.getItem(oldKey);
      if (value !== null) {
        sessionStorage.setItem(nextKey, value);
        sessionStorage.removeItem(oldKey);
      }
    } catch { /* Preserve the old copy if the new write fails. */ }
  }, [keyForSession]);

  /**
   * Clear the draft once its message has actually been handed to the socket.
   *
   * `draftId` names the draft the message was composed under. The first send of a
   * new tab creates the session and only then sends, so by the time the send
   * happens `sessionRef` already points at the new session while the draft still
   * lives under the tab's new-chat id (`__new__:<tabId>`) — deleting by the current
   * session id would leave it behind and restore it if the tab is opened again.
   */
  const clear = useCallback((draftId?: string) => {
    ++editRevision.current;
    if (!projectName) return;
    recoveryRef.current.draft = null;
    try {
      sessionStorage.removeItem(localKeyRef.current);
      if (draftId) sessionStorage.removeItem(keyForSession(isNewChatDraftId(draftId) ? null : draftId));
    } catch { /* Storage unavailable. */ }
    if (timerRef.current) clearTimeout(timerRef.current);
    const id = draftId ?? sessionRef.current ?? newDraftId;
    api
      .del(`${projectUrl(projectName)}/chat/drafts/${encodeURIComponent(id)}`)
      .catch(() => {});
    setDraft(null);
  }, [projectName, keyForSession, newDraftId]);

  // Cleanup timer on unmount
  useEffect(() => {
    return () => {
      if (timerRef.current) clearTimeout(timerRef.current);
    };
  }, []);

  return { draft: draftKey === localKey ? draft : null, draftLoading: loading || draftKey !== localKey, saveDraft: save, clearDraft: clear, cancelPendingSave, moveDraft, forgetLoadedDraft: forgetLoaded };
}
