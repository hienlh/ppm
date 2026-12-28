import type { ReactNode } from "react";
import { ChevronLeft, ChevronRight } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { ICON_CONTROL_SIZE } from "@/lib/control-size";
import { isIdentity, type VideoTransform } from "./video-transform";

export const SPEED_STEPS = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 2, 3] as const;

export type VideoMenuPage = "main" | "speed" | "orientation" | "shortcuts";

/** What every page of the gear menu is given. */
export interface VideoMenuBodyProps {
  /** Kept by the menu, so Escape can step back from a sub-page before it closes anything. */
  page: VideoMenuPage;
  onPage: (page: VideoMenuPage) => void;
  speed: number;
  onSpeed: (rate: number) => void;
  transform: VideoTransform;
  onRotate: (direction: 1 | -1) => void;
  onFlipH: () => void;
  onFlipV: () => void;
  onResetTransform: () => void;
  /** Absent where the browser has no picture in picture. */
  onPictureInPicture?: () => void;
  /** Downloads the original file (through a one-time token, never a URL carrying the session's). */
  onDownload?: () => void;
  /** Keyboard shortcuts are left out on touch screens, which have no keys to press. */
  showShortcuts: boolean;
  /** Closes the menu (after an action that leaves it, like Download). */
  close: () => void;
}

/** 1 → "Normal", 1.5 → "1.5x". */
export function speedLabel(rate: number): string {
  return rate === 1 ? "Normal" : `${rate}x`;
}

/** {90, flipH} → "90° · Mirrored"; identity → "Normal". */
export function orientationLabel(t: VideoTransform): string {
  if (isIdentity(t)) return "Normal";
  const parts: string[] = [];
  if (t.rotation) parts.push(`${t.rotation}°`);
  if (t.flipH && t.flipV) parts.push("Flipped both");
  else if (t.flipH) parts.push("Mirrored");
  else if (t.flipV) parts.push("Upside down");
  return parts.join(" · ");
}

/** A row of the menu: 32 px on a desktop, 48 px in the phone's sheet. */
export const ROW =
  "flex w-full items-center gap-3 rounded-lg px-2.5 h-8 text-[13px] text-left text-text outline-none transition-colors " +
  "can-hover:hover:bg-surface-hover focus-visible:bg-surface-hover disabled:opacity-40 disabled:pointer-events-none " +
  "max-md:h-12 max-md:px-3 max-md:text-[15px] [&_svg]:size-4 [&_svg]:shrink-0 [&_svg]:text-text-2 max-md:[&_svg]:size-5";

export function MenuRow({ icon, label, value, chevron, className, ...props }: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  icon?: ReactNode;
  label: string;
  value?: string;
  chevron?: boolean;
}) {
  return (
    <button type="button" role="menuitem" className={cn(ROW, className)} {...props}>
      {icon}
      <span className="flex-1 truncate">{label}</span>
      {value && <span className="text-text-subtle tabular-nums">{value}</span>}
      {chevron && <ChevronRight className="!size-3.5 !text-text-subtle -mr-1" />}
    </button>
  );
}

/** Back arrow + title of a sub-page. */
export function PageHeader({ title, onBack }: { title: string; onBack: () => void }) {
  return (
    <div className="flex items-center gap-1 border-b border-border-soft px-1 pb-1 mb-1 max-md:px-2 max-md:pb-2">
      <button
        type="button"
        role="menuitem"
        aria-label="Back"
        onClick={onBack}
        className={cn("flex items-center justify-center rounded-lg text-text-2 can-hover:hover:bg-surface-hover focus-visible:bg-surface-hover outline-none", ICON_CONTROL_SIZE)}
      >
        <ChevronLeft className="size-3.5" />
      </button>
      <span className="text-[13px] font-medium text-text max-md:text-[15px]">{title}</span>
    </div>
  );
}

/** A thin rule between groups of rows. */
export function MenuDivider() {
  return <div role="separator" className="my-1 h-px bg-border-soft mx-1" />;
}

/** "J / L or Shift+← / →" → keycaps for the keys (Shift drawn as ⇧), plain text for "/" and "or". */
export function ShortcutKeys({ keys }: { keys: string }) {
  return (
    <span className="flex flex-wrap items-center justify-end gap-1">
      {keys.split(" ").map((tok, i) =>
        tok === "/" || tok === "or" ? (
          <span key={i} className="text-[11px] text-text-subtle">{tok}</span>
        ) : (
          <kbd
            key={i}
            className="inline-flex h-5 min-w-5 items-center justify-center rounded-md border border-border bg-surface px-1.5 font-sans text-[11px] text-text-2 shadow-[0_1px_0_var(--border)]"
          >
            {tok.replace("Shift+", "⇧")}
          </kbd>
        ),
      )}
    </span>
  );
}
