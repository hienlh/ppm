/**
 * Bottom (thumb-zone) toolbar for the touch remote-desktop viewer: a Right click chip above a row
 * of the Touch/Mouse toggle, the soft keyboard, display and quality (buttons with text), then zoom
 * reset, More and close (icon buttons). Sized by rule 3 of `docs/design-guidelines.md` through
 * `control-size.ts`: 28px with text and 24px for an icon at `md` and up, 26px and 22px on a phone,
 * with no invisible press area. The on/off settings live behind More
 * (`remote-desktop-mobile-settings.tsx`). On the narrowest phone with a multi-display host the row
 * can be wider than the screen, so it scrolls sideways rather than wrapping into a second row.
 */
import { Hand, MousePointer2, MousePointerClick, Keyboard, ZoomOut, Settings2, Monitor, Wifi, X } from "@/lib/icons";
import { ICON_CONTROL_SIZE, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import type { RemoteDesktopInputMode } from "./use-remote-desktop-touch";

export interface RemoteDesktopMobileToolbarProps {
  /** Current display's name on a multi-monitor host; null hides the button (single display). */
  displayLabel: string | null;
  /** Cycle to the next display — one tap per hop beats a dropdown in the thumb zone. */
  onNextDisplay: () => void;
  /** Short name of the rung being streamed ("Auto", "480p"…) for the quality button's label. */
  qualityLabel: string;
  /** Cycle auto → tiny → low → balanced → high → auto, same one-tap-per-hop reasoning. */
  onNextQuality: () => void;
  mode: RemoteDesktopInputMode;
  onToggleMode: () => void;
  /** The next one-finger tap right-clicks (at the cursor in Mouse mode, at the finger in Touch). */
  rightClickArmed: boolean;
  onToggleRightClick: () => void;
  onOpenKeyboard: () => void;
  onResetZoom: () => void;
  /** Show/hide the settings panel above this row (stats, remote cursor, clipboard sync). */
  settingsOpen: boolean;
  onToggleSettings: () => void;
  onClose: () => void;
}

/** The look of a chip on the dark toolbar, lit while `on`. */
const chip = (on: boolean) => cn(
  TEXT_CONTROL_HEIGHT,
  "inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] max-md:px-[5px] transition-colors",
  on ? "border-white/30 bg-white/15 text-white" : "border-white/20 text-white/80 active:bg-white/10",
);

function TextButton({ onClick, label, active = false, children, testId }: {
  onClick: () => void;
  label: string;
  active?: boolean;
  children: React.ReactNode;
  testId?: string;
}) {
  return (
    <button type="button" onClick={onClick} aria-label={label} className={chip(active)} data-testid={testId}>
      {children}
      <span className="whitespace-nowrap">{label}</span>
    </button>
  );
}

function IconButton({ onClick, label, active = false, children }: {
  onClick: () => void;
  label: string;
  active?: boolean;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={label}
      title={label}
      aria-pressed={active || undefined}
      className={cn(
        ICON_CONTROL_SIZE,
        "inline-flex shrink-0 items-center justify-center rounded-md transition-colors",
        active ? "bg-white/15 text-white" : "text-white/80 active:bg-white/10",
      )}
    >
      {children}
    </button>
  );
}

export function RemoteDesktopMobileToolbar({
  displayLabel,
  onNextDisplay,
  qualityLabel,
  onNextQuality,
  mode,
  onToggleMode,
  rightClickArmed,
  onToggleRightClick,
  onOpenKeyboard,
  onResetZoom,
  settingsOpen,
  onToggleSettings,
  onClose,
}: RemoteDesktopMobileToolbarProps) {
  return (
    <div className="shrink-0 border-t border-white/10 bg-black/90 px-2 pb-[max(0.375rem,env(safe-area-inset-bottom))] pt-1.5">
      {/* A chip of its own rather than one more button in the row below: it is a state the
          user turns on for one tap and watches, so it reads better labelled and lit. */}
      <div className="flex pb-1.5">
        <button
          type="button"
          onClick={onToggleRightClick}
          aria-pressed={rightClickArmed}
          className={cn(
            TEXT_CONTROL_HEIGHT,
            "inline-flex items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] max-md:px-[5px] transition-colors",
            rightClickArmed
              ? "border-primary bg-primary text-primary-foreground"
              : "border-white/20 text-white/80 active:bg-white/10",
          )}
          data-testid="remote-desktop-right-click-button"
        >
          <MousePointerClick className="size-3.5" />
          <span>{rightClickArmed ? "Next tap right-clicks" : "Right click"}</span>
        </button>
      </div>
      <div
        className="flex items-center gap-1.5 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
        data-testid="remote-desktop-mobile-toolbar"
      >
        {/* Always lit: it names the mode in force, which is never "off". */}
        <TextButton onClick={onToggleMode} label={mode === "mouse" ? "Mouse" : "Touch"} active testId="remote-desktop-mode-toggle">
          {mode === "mouse" ? <MousePointer2 className="size-3.5" /> : <Hand className="size-3.5" />}
        </TextButton>
        <TextButton onClick={onOpenKeyboard} label="Keyboard">
          <Keyboard className="size-3.5" />
        </TextButton>
        {displayLabel !== null && (
          <TextButton onClick={onNextDisplay} label={displayLabel.length > 10 ? `${displayLabel.slice(0, 9)}…` : displayLabel}>
            <Monitor className="size-3.5" />
          </TextButton>
        )}
        <TextButton onClick={onNextQuality} label={qualityLabel}>
          <Wifi className="size-3.5" />
        </TextButton>
        <div className="ml-auto flex shrink-0 items-center gap-1">
          <IconButton onClick={onResetZoom} label="Reset zoom">
            <ZoomOut className="size-3.5" />
          </IconButton>
          <IconButton onClick={onToggleSettings} label="More" active={settingsOpen}>
            <Settings2 className="size-3.5" />
          </IconButton>
          <IconButton onClick={onClose} label="Close">
            <X className="size-3.5" />
          </IconButton>
        </div>
      </div>
    </div>
  );
}
