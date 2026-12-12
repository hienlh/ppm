/**
 * The top of an accounts pane: what this provider is, a refresh, and its action buttons.
 *
 * Shared by every provider's pane so the sub-tabs read as one screen. They used to be two
 * different designs — one on shadcn buttons with dialogs, the other on raw buttons with
 * forms inline down the page — and switching tabs looked like switching apps.
 */

import { useEffect, useState } from "react";
import { RefreshCw, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";

/** A click spins the icon at least this long, so a refresh that answers at once still shows it happened. */
export const MIN_REFRESH_SPIN_MS = 400;

export function AccountsPaneHeader({ description, onRefresh, refreshing, disabled, actions }: {
  /** One line on what these accounts are for. */
  description: React.ReactNode;
  onRefresh: () => void;
  refreshing?: boolean;
  disabled?: boolean;
  /** The pane's action buttons, in a wrapping row. */
  actions: React.ReactNode;
}) {
  // Set on click and cleared once the pane is no longer refreshing and the minimum spin has passed.
  const [clickedAt, setClickedAt] = useState<number | null>(null);
  useEffect(() => {
    if (clickedAt === null || refreshing) return;
    const timer = setTimeout(() => setClickedAt(null), Math.max(0, clickedAt + MIN_REFRESH_SPIN_MS - Date.now()));
    return () => clearTimeout(timer);
  }, [clickedAt, refreshing]);
  const spinning = refreshing || clickedAt !== null;

  return (
    <section className="space-y-2">
      <div className="flex items-start justify-between gap-3">
        <p className="text-xs text-muted-foreground">{description}</p>
        <Button
          variant="ghost"
          size="icon"
          className="size-8 shrink-0 cursor-pointer"
          onClick={() => { setClickedAt(Date.now()); onRefresh(); }}
          disabled={disabled || spinning}
          title="Refresh"
          aria-label="Refresh accounts"
        >
          <RefreshCw className={`size-4 ${spinning ? "animate-spin" : ""}`} />
        </Button>
      </div>
      <div className="flex flex-wrap gap-2">{actions}</div>
    </section>
  );
}

/**
 * An inline result message.
 *
 * One neutral style, dismissible, for both success and failure: a red banner for "export
 * failed" next to a green one for "backup downloaded" made the pane look like a form with
 * validation errors, and the two providers had picked different colours for the same events.
 */
export function AccountsPaneMessage({ message, onDismiss }: {
  message: string | null;
  onDismiss: () => void;
}) {
  if (!message) return null;
  return (
    <div className="flex items-start gap-2 text-xs p-2 rounded bg-muted" role="status">
      <span className="flex-1">{message}</span>
      <button
        onClick={onDismiss}
        className="shrink-0 text-muted-foreground hover:text-foreground cursor-pointer"
        aria-label="Dismiss message"
      >
        <X className="size-3.5" />
      </button>
    </div>
  );
}

/**
 * The row accounts are laid out in: a sideways scroller, one card per account.
 *
 * Horizontal everywhere — the chat panel and both settings panes — because the point of the
 * list is comparing accounts, and stacked vertically you scroll past one to reach the next.
 * Shared so the three callers cannot end up scrolling in different directions.
 */
export function AccountCardRow({ children }: { children: React.ReactNode }) {
  return (
    // Cards wrap onto as many rows as the pane needs, each at least 21rem (one full-width column
    // on a phone). A sideways scroller cut the second card off at the pane's edge, mid-word.
    <div className="grid gap-2 grid-cols-[repeat(auto-fill,minmax(min(100%,21rem),1fr))]">
      {children}
    </div>
  );
}

/**
 * The card one account is drawn in.
 *
 * Shared so a Claude row and a Codex row are the same object on screen even though what goes
 * inside them differs.
 */
export function AccountCardShell({ active, flash, dense, children, ...rest }: {
  active?: boolean;
  /** Brief highlight when this account's numbers just changed. */
  flash?: boolean;
  /** Tighter padding, for a card that has to fit a fixed narrow width. */
  dense?: boolean;
  children: React.ReactNode;
} & React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      {...rest}
      className={[
        "rounded-md border transition-colors duration-500",
        dense ? "p-2.5 space-y-1.5" : "p-3 space-y-2",
        flash ? "bg-primary/10 border-primary/40" : "",
        active ? "border-primary/30 bg-primary/5" : "border-border/50",
        rest.className ?? "",
      ].filter(Boolean).join(" ")}
    >
      {children}
    </div>
  );
}
