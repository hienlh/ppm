import { ArrowLeft, ChevronDown, ChevronUp, Clock, ExternalLink, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE, TEXT_BUTTON } from "@/lib/control-size";
import { Kbd } from "./waiting-kbd";
import { actCap } from "./waiting-inbox-model";

const ICON_BUTTON = cn(ICON_CONTROL_SIZE, "inline-flex shrink-0 items-center justify-center rounded-full text-text-secondary transition-colors can-hover:hover:bg-surface-hover can-hover:hover:text-text disabled:opacity-35 disabled:can-hover:hover:bg-transparent [&_svg]:size-4");
// Below `md` Open chat and Dismiss are icons only, so they take the small icon button's size (22px), not a text button's.
const GHOST = cn(TEXT_BUTTON, "inline-flex shrink-0 items-center whitespace-nowrap @max-[40rem]/win:h-[22px] @max-[40rem]/win:min-w-[22px] @max-[40rem]/win:justify-center @max-[40rem]/win:px-0 text-text-secondary transition-colors can-hover:hover:bg-surface-hover can-hover:hover:text-text disabled:opacity-35");

/**
 * The strip over the open request: Back (a phone only), "2 of 7" with up and down, then Open chat,
 * Snooze and Dismiss on the right. On a phone they are icons (their names stay for screen readers).
 * Dismiss is always there; for a card the server will not let the user dismiss (an approval, a
 * question, a rules change) it is off, with the reason as its tooltip. Snooze answers nothing, so it
 * is on for every open card; `snoozeMenu` is the menu it opens, drawn under it.
 */
export function WaitingDetailBar({ position, total, onPrev, onNext, onBack, onOpenChat, openChatDisabled, onDismiss, dismissable, busy, onSnooze, snoozable, snoozeOpen, snoozeMenu }: {
  position: number; total: number; onPrev: () => void; onNext: () => void; onBack: () => void;
  onOpenChat: () => void; openChatDisabled: boolean; onDismiss: () => void;
  /** False for a kind the server does not let the user dismiss (approval, question, rules change): shown, but off. */
  dismissable: boolean; busy: boolean;
  onSnooze: () => void; snoozable: boolean; snoozeOpen: boolean; snoozeMenu?: React.ReactNode;
}) {
  return (
    <div className="flex shrink-0 items-center gap-0.5 border-b border-border-soft px-3 py-2" data-waiting-bar="">
      <button type="button" className={cn(ICON_BUTTON, "@[40rem]/win:hidden")} onClick={onBack} aria-label="Back to the list"><ArrowLeft /></button>
      <span className="mx-1.5 text-[11.5px] tabular-nums text-text-secondary" data-waiting-position="">{position} of {total}</span>
      <button type="button" className={ICON_BUTTON} onClick={onPrev} disabled={position <= 1} aria-label="Previous request"><ChevronUp /></button>
      <button type="button" className={ICON_BUTTON} onClick={onNext} disabled={position >= total} aria-label="Next request"><ChevronDown /></button>
      <span className="flex-1" />
      <button type="button" className={GHOST} onClick={onOpenChat} disabled={openChatDisabled} aria-label="Open chat" aria-keyshortcuts={actCap("chat")} title="Open manager chat" data-waiting-act="chat">
        <ExternalLink className="size-3.5" /><span className="@max-[40rem]/win:hidden">Open chat</span><Kbd className="@max-[40rem]/win:hidden">{actCap("chat")}</Kbd>
      </button>
      <span className="relative inline-flex">
        <button type="button" className={cn(GHOST, snoozeOpen && "bg-surface-hover text-text")} onClick={onSnooze} disabled={busy || !snoozable} aria-label="Snooze" aria-keyshortcuts={actCap("snooze")}
          aria-haspopup="menu" aria-expanded={snoozeOpen} title={snoozable ? "Remind me again later" : "This request cannot be snoozed"} data-waiting-act="snooze">
          <Clock className="size-3.5" /><span className="@max-[40rem]/win:hidden">Snooze</span><Kbd className="@max-[40rem]/win:hidden">{actCap("snooze")}</Kbd>
        </button>
        {snoozeMenu}
      </span>
      <button type="button" className={GHOST} onClick={onDismiss} disabled={busy || !dismissable} aria-label="Dismiss" aria-keyshortcuts={actCap("dismiss")} data-waiting-act="dismiss"
        title={dismissable ? "Dismiss this request" : "This request is answered, not dismissed"}>
        <X className="size-3.5" /><span className="@max-[40rem]/win:hidden">Dismiss</span><Kbd className="@max-[40rem]/win:hidden">{actCap("dismiss")}</Kbd>
      </button>
    </div>
  );
}
