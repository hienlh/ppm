/**
 * Hosts the turn change rollup: the action bar with the pill appended, plus the tray
 * (desktop) or sheet (phone) it opens.
 *
 * Wraps `MessageActionBar` rather than living inside it, because the desktop tray has
 * to render *below* the bar instead of wrapping inside its flex row.
 */
import { useRef, useState } from "react";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { useTurnReview } from "@/hooks/use-turn-review";
import { useSessionChanges } from "./session-changes-context";
import type { TurnFileChange } from "@/lib/aggregate-turn-file-changes";
import type { SessionTurn } from "@/lib/session-turns";
import { turnReviewLabel } from "@/lib/turn-review";
import { RotateCcw } from "@/lib/icons";
import { ActionButton, MessageActionBar } from "./message-action-bar";
import { BookmarkTurnButton, type BookmarkTurnButtonProps } from "./bookmark-turn-button";
import { ListenButton, type ListenTarget } from "./message-listen-button";
import { TurnChangePill, changeTotals } from "./turn-change-pill";
import { TurnChangeTray } from "./turn-change-tray";
import { TurnChangeSheet } from "./turn-change-sheet";

export function TurnChangeRollup({ timestamp, content, changes, turn, onJumpToEdit, onReply, listen, bookmark }: {
  onReply?: () => void;
  /** The answer Listen reads aloud; no button without it. */
  listen?: ListenTarget;
  /** Bookmark this turn from the answer's action bar; absent when the turn cannot be bookmarked. */
  bookmark?: BookmarkTurnButtonProps;
  timestamp: string;
  content: string;
  changes?: TurnFileChange[];
  /** The turn this answer closes: what "Revert turn" puts back. */
  turn?: SessionTurn;
  onJumpToEdit?: (editRef: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const isMobile = useIsMobile();
  const pillRef = useRef<HTMLButtonElement>(null);
  const review = useTurnReview({ changes, turn });
  // The session's list is worked out only when someone looks; opening a turn's changes is that.
  const sessionChanges = useSessionChanges();

  // Without this, closing drops focus to <body> and the next Tab restarts from the
  // top of a very long transcript.
  const close = () => {
    setOpen(false);
    pillRef.current?.focus();
  };

  const bar = (
    <MessageActionBar
      timestamp={timestamp}
      content={content}
      className="-mt-1.5"
    >
      {onReply && <ActionButton icon={<RotateCcw className="size-3.5" />} label="Reply" title="Reply to this message" onClick={onReply} standardSize />}
      {listen && <ListenButton target={listen} />}
      {bookmark && <BookmarkTurnButton {...bookmark} />}
      {changes && changes.length > 0 && (
        <TurnChangePill
          ref={pillRef}
          count={changes.length}
          totals={changeTotals(changes)}
          status={turnReviewLabel(review.summary)}
          open={open}
          onToggle={() => {
            if (open) return close();
            sessionChanges?.refresh();
            setOpen(true);
          }}
        />
      )}
    </MessageActionBar>
  );

  if (!changes || changes.length === 0) return bar;

  const jump = (editRef: string) => {
    setOpen(false);
    onJumpToEdit?.(editRef);
  };

  return (
    <>
      {bar}
      {isMobile ? (
        <TurnChangeSheet
          changes={changes}
          turn={turn}
          review={review}
          open={open}
          onClose={close}
          onJump={onJumpToEdit ?? (() => {})}
        />
      ) : (
        open && <TurnChangeTray changes={changes} turn={turn} review={review} onJump={jump} onClose={close} />
      )}
    </>
  );
}
