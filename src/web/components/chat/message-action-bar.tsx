import { useState, type ReactNode } from "react";
import { Copy, Check } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { formatRelativeDate } from "@/lib/format-date";
import { copyToClipboard } from "@/lib/clipboard";
import { useRelativeTimeTick } from "@/hooks/use-relative-time-tick";
import { PHONE_ICON_CONTROL_SIZE, PHONE_TEXT_CONTROL_HEIGHT } from "@/lib/control-size";

// The fields `toLocaleString()` prints, in one formatter: a long chat draws hundreds of these.
let fullDateFormat: Intl.DateTimeFormat | undefined;

/** Full timestamp for the relative-time tooltip. */
function fullDate(iso: string): string {
  try {
    fullDateFormat ??= new Intl.DateTimeFormat(undefined, {
      year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric",
    });
    return fullDateFormat.format(new Date(iso));
  } catch {
    return "";
  }
}

/** The relative time, kept current on its own so the message around it is never redrawn for it. */
function RelativeTime({ timestamp }: { timestamp: string }) {
  useRelativeTimeTick();
  return (
    <time title={fullDate(timestamp)} className="pr-1 tabular-nums">
      {formatRelativeDate(timestamp)}
    </time>
  );
}

/** Why Edit and Fork are dimmed while a turn runs: they start from a settled conversation. */
export const ACTIONS_LOCKED_TITLE = "Available when the turn ends";

/**
 * Ghost-pill action button (icon + label) for the message action bar.
 * The chip row's sizes on mobile (26px, 22px when icon-only); tighter on desktop. Always visible.
 * `iconOnlyBelowMd` keeps the label for screen readers only on a phone, where one more labelled
 * button wraps the row onto a second line under every message.
 */
export function ActionButton({
  icon,
  label,
  title,
  onClick,
  standardSize,
  iconOnlyBelowMd,
  lockedReason,
}: {
  icon: ReactNode;
  label: string;
  title: string;
  onClick: () => void;
  /** Below `md`, size it like the chip row above the composer: 22px when it shows only its icon there, else 26px tall. */
  standardSize?: boolean;
  iconOnlyBelowMd?: boolean;
  /**
   * The button is drawn dimmed and does nothing, and this is its tooltip. `aria-disabled` rather than
   * `disabled`: a disabled button leaves the tab order and some browsers drop its tooltip, while this
   * one stays focusable and says why. No `pointer-events-none` either, which would hide the title.
   */
  lockedReason?: string;
}) {
  const locked = lockedReason !== undefined;
  return (
    <button
      type="button"
      onClick={locked ? undefined : onClick}
      title={locked ? lockedReason : title}
      aria-label={label}
      aria-disabled={locked ? true : undefined}
      className={cn(
        "inline-flex items-center justify-center gap-1 rounded-md px-1.5 py-1 text-text-subtle transition-colors",
        locked ? "opacity-50 cursor-not-allowed" : "hover:text-text-primary hover:bg-surface",
        standardSize && (iconOnlyBelowMd ? PHONE_ICON_CONTROL_SIZE : PHONE_TEXT_CONTROL_HEIGHT),
      )}
    >
      {icon}
      <span className={cn(iconOnlyBelowMd && "sr-only md:not-sr-only")}>{label}</span>
    </button>
  );
}

/** Copy-to-clipboard button — swaps to check + "Copied" for 1.5s. */
function CopyButton({ content }: { content: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <ActionButton
      icon={copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
      label={copied ? "Copied" : "Copy"}
      title="Copy message to clipboard"
      onClick={() => {
        void copyToClipboard(content);
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      }}
    />
  );
}

/**
 * Always-visible action row rendered below a chat message (user or assistant).
 * Presentational only — caller supplies extra actions (edit/fork, later save/star)
 * via `children`. Renders relative time (full date on hover) + copy.
 */
export function MessageActionBar({
  timestamp,
  content,
  className,
  children,
}: {
  timestamp: string;
  content: string;
  className?: string;
  children?: ReactNode;
}) {
  return (
    <div
      className={cn(
        "flex items-center gap-0.5 flex-wrap text-xs text-text-subtle select-none",
        className,
      )}
    >
      <RelativeTime timestamp={timestamp} />
      <CopyButton content={content} />
      {children}
    </div>
  );
}
