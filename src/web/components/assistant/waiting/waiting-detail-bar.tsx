import { ArrowLeft, ChevronDown, ChevronUp, ExternalLink, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE, TEXT_BUTTON } from "@/lib/control-size";

const ICON_BUTTON = cn(ICON_CONTROL_SIZE, "inline-flex shrink-0 items-center justify-center rounded-full text-text-secondary transition-colors can-hover:hover:bg-surface-hover can-hover:hover:text-text disabled:opacity-35 disabled:can-hover:hover:bg-transparent [&_svg]:size-4");
const GHOST = cn(TEXT_BUTTON, "inline-flex shrink-0 items-center whitespace-nowrap text-text-secondary transition-colors can-hover:hover:bg-surface-hover can-hover:hover:text-text disabled:opacity-35");

/**
 * The strip over the open request: Back (a phone only), "2 of 7" with up and down, then Open chat
 * and Dismiss on the right. On a phone Open chat and Dismiss are icons (their names stay for screen
 * readers). Dismiss is left out for a card that cannot be dismissed (an approval, a question).
 */
export function WaitingDetailBar({ position, total, onPrev, onNext, onBack, onOpenChat, openChatDisabled, onDismiss, busy }: {
  position: number; total: number; onPrev: () => void; onNext: () => void; onBack: () => void;
  onOpenChat: () => void; openChatDisabled: boolean; onDismiss?: () => void; busy: boolean;
}) {
  return (
    <div className="flex shrink-0 items-center gap-0.5 border-b border-border-soft px-3 py-2" data-waiting-bar="">
      <button type="button" className={cn(ICON_BUTTON, "md:hidden")} onClick={onBack} aria-label="Back to the list"><ArrowLeft /></button>
      <span className="mx-1.5 text-[11.5px] tabular-nums text-text-secondary" data-waiting-position="">{position} of {total}</span>
      <button type="button" className={ICON_BUTTON} onClick={onPrev} disabled={position <= 1} aria-label="Previous request"><ChevronUp /></button>
      <button type="button" className={ICON_BUTTON} onClick={onNext} disabled={position >= total} aria-label="Next request"><ChevronDown /></button>
      <span className="flex-1" />
      <button type="button" className={GHOST} onClick={onOpenChat} disabled={openChatDisabled} aria-label="Open chat" title="Open manager chat">
        <ExternalLink className="size-3.5" /><span className="max-md:hidden">Open chat</span>
      </button>
      {onDismiss && (
        <button type="button" className={GHOST} onClick={onDismiss} disabled={busy} aria-label="Dismiss" title="Dismiss this request">
          <X className="size-3.5" /><span className="max-md:hidden">Dismiss</span>
        </button>
      )}
    </div>
  );
}
