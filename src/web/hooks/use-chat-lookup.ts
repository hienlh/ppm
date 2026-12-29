/**
 * The project, provider and title of a chat known by id only (`lib/chat-lookup.ts`), for a card that has to
 * open it. `loading` until the answer comes, `unknown` when no registered project lists the chat, `failed`
 * when the lookup itself did not go through (it is tried again a few times, a few seconds apart).
 */
import { useEffect, useState } from "react";
import { lookupChat, type KnownChat } from "@/lib/chat-lookup";

export type ChatLookup =
  | { state: "idle" }
  | { state: "loading" }
  | { state: "found"; chat: KnownChat }
  | { state: "unknown" }
  | { state: "failed" };

const IDLE: ChatLookup = { state: "idle" };
const RETRY_MS = 4_000;
const MAX_TRIES = 3;

export function useChatLookup(sessionId: string | undefined, enabled: boolean): ChatLookup {
  const [result, setResult] = useState<{ id: string; lookup: ChatLookup } | null>(null);
  useEffect(() => {
    if (!sessionId || !enabled) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const attempt = (n: number) => {
      lookupChat(sessionId, n > 1 ? { force: true } : {}).then(
        (chat) => { if (!cancelled) setResult({ id: sessionId, lookup: chat ? { state: "found", chat } : { state: "unknown" } }); },
        () => {
          if (cancelled) return;
          if (n >= MAX_TRIES) { setResult({ id: sessionId, lookup: { state: "failed" } }); return; }
          timer = setTimeout(() => attempt(n + 1), RETRY_MS);
        },
      );
    };
    attempt(1);
    return () => { cancelled = true; if (timer) clearTimeout(timer); };
  }, [sessionId, enabled]);
  if (!sessionId || !enabled) return IDLE;
  return result?.id === sessionId ? result.lookup : { state: "loading" };
}
