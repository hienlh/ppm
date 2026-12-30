import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { Popover as PopoverPrimitive } from "radix-ui";
import { Settings } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { ICON_CONTROL_SIZE } from "@/lib/control-size";

/**
 * The player's icon buttons (play, mute, fullscreen, the gear): the standard small icon button, 24px tall on a
 * desktop and 22px on a phone (docs/design-guidelines.md rule 3). Give the `Button` `size="icon-xs"` (24px square):
 * `ICON_CONTROL_SIZE` widens it to 26px and its `max-md:` height wins on a phone.
 */
export const VIDEO_ICON_BUTTON = `shrink-0 ${ICON_CONTROL_SIZE}`;
import { PortalContainerProvider } from "@/components/ui/portal-container-context";
import { useIsMobile } from "@/hooks/use-is-mobile";
import type { VideoTransform } from "./video-transform";
import { VideoMenuPages } from "./video-menu-pages";
import type { VideoMenuPage } from "./video-menu-parts";

export { SPEED_STEPS } from "./video-menu-parts";

interface Props {
  speed: number;
  onSpeed: (rate: number) => void;
  transform: VideoTransform;
  onRotate: (direction: 1 | -1) => void;
  onFlipH: () => void;
  onFlipV: () => void;
  onResetTransform: () => void;
  /** Absent where the browser has no picture in picture. */
  onPictureInPicture?: () => void;
  /** Downloads the original file (through a one-time ticket, never the session token). */
  onDownload?: () => void;
  /** Touch screens have no keyboard: leave the shortcuts page out. */
  hideShortcuts?: boolean;
  /** The player is fullscreen: the menu has to render inside it, or it is drawn behind it. */
  fullscreen?: boolean;
}

/**
 * Keys pressed inside the menu stay in the menu: the player's own shortcuts (Space, arrows)
 * listen on its root, which a portal's events still bubble to through React. Up and down move
 * between the rows.
 */
function onMenuKeyDown(e: KeyboardEvent<HTMLElement>) {
  if (e.key === "Escape") return;
  e.stopPropagation();
  if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
  const items = [...e.currentTarget.querySelectorAll<HTMLElement>('button:not(:disabled)')];
  const i = items.indexOf(document.activeElement as HTMLElement);
  const step = e.key === "ArrowDown" ? 1 : -1;
  items[i === -1 ? (step === 1 ? 0 : items.length - 1) : (i + step + items.length) % items.length]?.focus();
  e.preventDefault();
}

/** Gear button and its menu: a popover over the bar on a desktop, a bottom sheet on a phone. */
export function VideoSettingsMenu({ hideShortcuts = false, fullscreen = false, ...p }: Props) {
  const [open, setOpen] = useState(false);
  const [page, setPage] = useState<VideoMenuPage>("main");
  const isMobile = useIsMobile();
  const menuRef = useRef<HTMLDivElement>(null);
  const pageRef = useRef(page);
  pageRef.current = page;
  const openChange = (next: boolean) => { if (next) setPage("main"); setOpen(next); };
  const close = () => setOpen(false);
  const container = fullscreen ? (document.fullscreenElement as HTMLElement | null) ?? undefined : undefined;

  // The sheet is modal, but BottomSheet itself neither takes focus nor knows Escape. Focus goes
  // to the first row; Escape steps back from a sub-page, then closes; and a key aimed at anything
  // behind the sheet (the gear still holding focus) never reaches the player's shortcuts, which
  // listen on its root. Capture on the document runs before React's own listeners.
  useEffect(() => {
    if (!open || !isMobile) return;
    const menu = menuRef.current;
    menu?.querySelector<HTMLElement>("button")?.focus();
    const doc = menu?.ownerDocument ?? document;
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        if (pageRef.current !== "main") setPage("main");
        else setOpen(false);
        return;
      }
      if (menuRef.current?.contains(e.target as Node)) return;
      e.stopPropagation();
      if (e.key === " " || e.key.startsWith("Arrow")) e.preventDefault();
    };
    doc.addEventListener("keydown", onKey, true);
    return () => doc.removeEventListener("keydown", onKey, true);
  }, [open, isMobile]);

  const body = (
    <div ref={menuRef} role="menu" aria-label="Playback settings" data-video-menu onKeyDown={onMenuKeyDown}>
      <VideoMenuPages {...p} page={page} onPage={setPage} showShortcuts={!hideShortcuts} close={close} />
    </div>
  );

  const trigger = (
    <Button
      variant="ghost"
      size="icon-xs"
      className={`${VIDEO_ICON_BUTTON} relative`}
      aria-label="Playback settings"
      aria-haspopup="menu"
      aria-expanded={open}
      onClick={isMobile ? () => openChange(!open) : undefined}
    >
      <Settings className="size-3.5" />
      {p.speed !== 1 && (
        <span className="absolute top-1 right-0.5 text-[9px] font-semibold leading-none px-1 py-0.5 rounded bg-primary text-primary-foreground tabular-nums">
          {p.speed}x
        </span>
      )}
    </Button>
  );

  return (
    <PortalContainerProvider container={container}>
      {isMobile ? (
        <>
          {trigger}
          <BottomSheet open={open} onClose={close} className="px-2">
            {body}
          </BottomSheet>
        </>
      ) : (
        <PopoverPrimitive.Root open={open} onOpenChange={openChange}>
          <PopoverPrimitive.Trigger asChild>{trigger}</PopoverPrimitive.Trigger>
          <PopoverPrimitive.Portal container={container}>
            <PopoverPrimitive.Content
              side="top"
              align="end"
              sideOffset={6}
              collisionPadding={8}
              // Escape on a sub-page goes back to the main list, as YouTube's menu does.
              onEscapeKeyDown={(e) => { if (page !== "main") { e.preventDefault(); setPage("main"); } }}
              className="popover-solid z-50 rounded-xl border border-border p-1 text-text shadow-[var(--shadow-float)] outline-none data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95 origin-(--radix-popover-content-transform-origin)"
            >
              {body}
            </PopoverPrimitive.Content>
          </PopoverPrimitive.Portal>
        </PopoverPrimitive.Root>
      )}
    </PortalContainerProvider>
  );
}
