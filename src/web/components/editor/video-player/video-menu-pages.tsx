import { useEffect, useRef, useState, type ReactNode } from "react";
import { Check, Download, FlipHorizontal2, FlipVertical2, Gauge, Keyboard, PictureInPicture2, RotateCcw, RotateCw, Undo2 } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { isIdentity } from "./video-transform";
import { VIDEO_SHORTCUTS } from "./use-video-keyboard-shortcuts";
import {
  MenuDivider, MenuRow, PageHeader, ROW, SPEED_STEPS, ShortcutKeys,
  orientationLabel, speedLabel, type VideoMenuBodyProps,
} from "./video-menu-parts";

type Page = "main" | "speed" | "orientation" | "shortcuts";

/**
 * The gear menu's pages: a short main list that shows each setting's current value, and one
 * sub-page per setting (YouTube's layout). Every page fits without scrolling on a 390 px phone.
 */
export function VideoMenuPages(p: VideoMenuBodyProps) {
  const [page, setPage] = useState<Page>("main");
  const back = () => setPage("main");
  const ref = useRef<HTMLDivElement>(null);
  const opened = useRef(false);

  // The row that was pressed is gone with its page: hand focus to the new page so the keys
  // (arrows, Escape) keep working. Not on the first page, which the popover focuses itself.
  useEffect(() => {
    if (!opened.current) { opened.current = true; return; }
    ref.current?.querySelector<HTMLElement>("button")?.focus();
  }, [page]);

  let content: ReactNode;
  if (page === "speed") {
    content = (
      <>
        <PageHeader title="Playback speed" onBack={back} />
        <div role="group" aria-label="Playback speed">
          {SPEED_STEPS.map((s) => {
            const on = s === p.speed;
            return (
              <button
                key={s}
                type="button"
                role="menuitemradio"
                aria-checked={on}
                onClick={() => { p.onSpeed(s); back(); }}
                className={cn(ROW, "tabular-nums max-md:h-11", on && "font-medium")}
              >
                <Check className={cn(!on && "invisible", "!text-primary")} />
                <span className="flex-1">{speedLabel(s)}</span>
              </button>
            );
          })}
        </div>
      </>
    );
  } else if (page === "orientation") {
    const t = p.transform;
    const tile = (on: boolean) => cn(
      "flex flex-col items-center justify-center gap-1.5 rounded-lg border h-16 text-xs outline-none transition-colors max-md:h-20 max-md:text-sm",
      "[&_svg]:size-5 max-md:[&_svg]:size-6",
      on ? "border-primary/60 bg-primary/10 text-primary" : "border-border-soft text-text-2 can-hover:hover:bg-surface-hover focus-visible:bg-surface-hover",
    );
    content = (
      <>
        <PageHeader title="Orientation" onBack={back} />
        <div className="grid grid-cols-2 gap-1.5 p-1 max-md:gap-2 max-md:px-2">
          <button type="button" role="menuitem" className={tile(false)} onClick={() => p.onRotate(-1)}>
            <RotateCcw /> Rotate left
          </button>
          <button type="button" role="menuitem" className={tile(false)} onClick={() => p.onRotate(1)}>
            <RotateCw /> Rotate right
          </button>
          <button type="button" role="menuitemcheckbox" aria-checked={t.flipH} className={tile(t.flipH)} onClick={p.onFlipH}>
            <FlipHorizontal2 /> Flip horizontal
          </button>
          <button type="button" role="menuitemcheckbox" aria-checked={t.flipV} className={tile(t.flipV)} onClick={p.onFlipV}>
            <FlipVertical2 /> Flip vertical
          </button>
        </div>
        <div className="flex items-center justify-between px-2.5 pt-1.5 pb-0.5 text-xs text-text-subtle max-md:px-3 max-md:text-sm">
          <span data-testid="video-orientation-value" className="tabular-nums">{orientationLabel(t)}</span>
          <button
            type="button"
            role="menuitem"
            disabled={isIdentity(t)}
            onClick={p.onResetTransform}
            className="inline-flex items-center gap-1 rounded-md px-1.5 h-6 text-text-2 can-hover:hover:bg-surface-hover disabled:opacity-40 max-md:h-9 max-md:px-2"
          >
            <Undo2 className="size-3.5" /> Reset
          </button>
        </div>
      </>
    );
  } else if (page === "shortcuts") {
    content = (
      <>
        <PageHeader title="Keyboard shortcuts" onBack={back} />
        <dl className="px-2.5 py-1 space-y-2">
          {VIDEO_SHORTCUTS.map(([keys, action]) => (
            <div key={keys} className="flex items-center gap-3 text-[13px]">
              <dt className="flex-1 text-text-2">{action}</dt>
              <dd><ShortcutKeys keys={keys} /></dd>
            </div>
          ))}
        </dl>
      </>
    );
  } else {
    content = (
      <>
        <MenuRow icon={<Gauge />} label="Playback speed" value={speedLabel(p.speed)} chevron onClick={() => setPage("speed")} />
        <MenuRow icon={<RotateCw />} label="Orientation" value={orientationLabel(p.transform)} chevron onClick={() => setPage("orientation")} />
        {(p.onPictureInPicture || p.onDownload) && <MenuDivider />}
        {p.onPictureInPicture && (
          <MenuRow icon={<PictureInPicture2 />} label="Picture in picture" onClick={() => { p.onPictureInPicture!(); p.close(); }} />
        )}
        {p.onDownload && (
          <MenuRow icon={<Download />} label="Download" onClick={() => { p.onDownload!(); p.close(); }} />
        )}
        {p.showShortcuts && (
          <>
            <MenuDivider />
            <MenuRow icon={<Keyboard />} label="Keyboard shortcuts" chevron onClick={() => setPage("shortcuts")} />
          </>
        )}
      </>
    );
  }

  return <div ref={ref} data-video-menu-page={page} className="md:w-60">{content}</div>;
}
