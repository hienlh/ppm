/**
 * A chat's deferred cards, above its composer: requests only PPM's screen can allow (a script
 * schedule, whose whole script is read here) that hold nothing. The chat went on the moment it
 * asked; whatever is decided here reaches it later as a message from PPM. Each card is the same
 * card the approval slot would show (`CollabApprovalCard`), answered over the same route.
 *
 * The list is read when the chat opens and again whenever the server says it changed
 * (`deferred-approvals:changed` on `/ws/global`), so a card answered on another device leaves here too.
 *
 * It sits outside the transcript's scroller, so it scrolls itself: capped at a share of the chat's
 * height (the chat is a flex column of definite height), and a card's answer row sticks to its
 * bottom. Uncapped, a script schedule with a long script pushed the transcript to nothing and its
 * own Allow/Deny below the window's edge, where only zooming the page out reached them.
 */
import { useCallback, useEffect, useState } from "react";
import { Clock } from "@/lib/icons";
import { api } from "@/lib/api-client";
import { CollabApprovalCard } from "./collab-approval-card";
import {
  DEFERRED_APPROVALS_CHANGED_EVENT, type DeferredApprovalView,
} from "../../../shared/deferred-approvals";

async function fetchDeferred(sessionId: string): Promise<DeferredApprovalView[]> {
  const res = await api.get<{ cards: DeferredApprovalView[] }>(`/api/sessions-collab/deferred?session=${encodeURIComponent(sessionId)}`);
  return Array.isArray(res?.cards) ? res.cards : [];
}

/** "21:09": when a card was asked for, as the person reads a clock. */
const clockTime = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
/** "Thu 21:09": a card waits a day, so its deadline is the same clock time on another day and names the day. */
const dayTime = (ms: number): string => new Date(ms).toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" });

export function DeferredApprovalsBar({ sessionId }: { sessionId: string | null }) {
  const [cards, setCards] = useState<DeferredApprovalView[]>([]);

  const reload = useCallback(() => {
    if (!sessionId) { setCards([]); return; }
    fetchDeferred(sessionId).then(setCards).catch(() => { /* kept as it was; the next change reads it again */ });
  }, [sessionId]);

  useEffect(() => {
    reload();
    // Every change reads the list again: a chat its provider renamed is named by its new id in the
    // event, and the list is a handful of rows.
    const onChanged = (_e: Event) => reload();
    window.addEventListener(DEFERRED_APPROVALS_CHANGED_EVENT, onChanged);
    return () => window.removeEventListener(DEFERRED_APPROVALS_CHANGED_EVENT, onChanged);
  }, [reload, sessionId]);

  if (!sessionId || cards.length === 0) return null;
  return (
    <div
      className="flex max-h-[60%] min-h-0 shrink-0 flex-col gap-2 overflow-y-auto overscroll-contain px-2 md:px-3"
      data-deferred-approvals=""
    >
      {cards.map((card) => (
        // `overflow-clip`, not `hidden`: rounds the corners without becoming the scroller the
        // card's sticky answer row would stick to.
        <div key={card.id} className="shrink-0 overflow-clip rounded-xl border border-border shadow-sm">
          <p className="flex items-center gap-1.5 border-b border-border px-3 py-1.5 text-xs text-text-subtle">
            <Clock className="size-3.5 shrink-0" />
            Asked at {clockTime(card.createdAt)}, waits until {dayTime(card.expiresAt)}. The chat goes on meanwhile; PPM tells it your answer.
          </p>
          <CollabApprovalCard requestId={card.id} input={card.input} />
        </div>
      ))}
    </div>
  );
}
