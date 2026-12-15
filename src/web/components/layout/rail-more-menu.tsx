import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Pin, SlidersHorizontal } from "@/lib/icons";
import { FeatureBadge } from "@/components/ui/feature-badge";
import { cn } from "@/lib/utils";
import type { RailItem } from "./rail-item";

/** Closes a floating menu on Escape. */
export function useEscape(onClose: () => void): void {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
}

/** What a row shows at its right edge: the red count, the dot, the grey or accent count. */
function RowSignal({ item }: { item: RailItem }) {
  if (item.alert) {
    return <span className="rounded-full bg-error px-1.5 text-[10px] font-semibold leading-4 text-white">{item.alert > 9 ? "9+" : item.alert}</span>;
  }
  if (item.dot) {
    return <span aria-hidden data-more-dot={item.dotTone ?? "accent"} className={cn("size-2 rounded-full", item.dotTone === "error" ? "bg-error" : "bg-primary")} />;
  }
  if (item.badge) {
    return (
      <span className={cn("rounded-full px-1.5 text-[10px] font-medium leading-4",
        item.badgeTone === "muted" ? "bg-surface-elevated text-text-secondary" : "bg-primary text-primary-foreground")}>
        {item.badge > 99 ? "99+" : item.badge}
      </span>
    );
  }
  return null;
}

function Group({ title, items, pinned, onOpen, onPin }: {
  title: string; items: RailItem[]; pinned: Set<string>;
  onOpen: (item: RailItem) => void; onPin: (item: RailItem) => void;
}) {
  if (items.length === 0) return null;
  return (
    <div>
      <div className="px-2 pb-1 pt-2 text-[10.5px] font-semibold uppercase tracking-wide text-text-subtle">{title}</div>
      {items.map((item) => {
        const Icon = item.icon;
        const isPinned = pinned.has(item.id);
        return (
          <div
            key={item.id}
            role="menuitem"
            tabIndex={0}
            data-more-item={item.id}
            onClick={() => onOpen(item)}
            onKeyDown={(e) => { if (e.key === "Enter") onOpen(item); }}
            className={cn(
              "group flex h-8 cursor-pointer items-center gap-2.5 rounded-md px-2 text-sm text-foreground hover:bg-surface-elevated",
              item.active && "text-primary",
            )}
          >
            <Icon className="size-4 shrink-0 text-text-subtle" />
            <span className="min-w-0 flex-1 truncate">{item.label}</span>
            <FeatureBadge id={item.featureBadge} untilSeen />
            <RowSignal item={item} />
            {/* Pinned but pushed in by a short window: there is nothing to pin. */}
            {!isPinned && (
              <button
                type="button"
                aria-label={`Pin ${item.label} to the rail`}
                title="Pin to the rail"
                data-more-pin={item.id}
                onClick={(e) => { e.stopPropagation(); onPin(item); }}
                className="flex size-6 items-center justify-center rounded text-text-subtle opacity-60 hover:bg-background hover:text-foreground hover:opacity-100"
              >
                <Pin className="size-3.5" />
              </button>
            )}
          </div>
        );
      })}
    </div>
  );
}

/**
 * "⋯ More": every item not on the rail, Panels then Windows, each with a pin that puts it back.
 * Items the window was too short for are listed too, without a pin, since they are pinned already.
 */
export function RailMoreMenu({ anchor, overflow, more, onOpen, onPin, onCustomize, onClose }: {
  anchor: DOMRect;
  overflow: RailItem[];
  more: RailItem[];
  onOpen: (item: RailItem) => void;
  onPin: (item: RailItem) => void;
  onCustomize: () => void;
  onClose: () => void;
}) {
  useEscape(onClose);
  const ref = useRef<HTMLDivElement>(null);
  const [top, setTop] = useState(anchor.top);
  // Below the button when it fits, otherwise pushed up until the whole menu is on screen.
  useLayoutEffect(() => {
    const h = ref.current?.offsetHeight ?? 0;
    setTop(Math.max(8, Math.min(anchor.top, window.innerHeight - h - 8)));
  }, [anchor.top, overflow.length, more.length]);
  const all = [...overflow, ...more];
  const pinned = new Set(overflow.map((i) => i.id));
  return createPortal(
    <>
      <div className="fixed inset-0 z-40" onClick={onClose} />
      <div
        ref={ref}
        role="menu"
        data-rail-more-menu=""
        className="fixed z-50 max-h-[calc(100vh-16px)] w-64 overflow-y-auto rounded-lg border border-border bg-background p-1.5 shadow-lg"
        style={{ left: anchor.right + 6, top }}
      >
        <Group title="Panels" items={all.filter((i) => i.group === "panel")} pinned={pinned} onOpen={onOpen} onPin={onPin} />
        <Group title="Windows" items={all.filter((i) => i.group === "window")} pinned={pinned} onOpen={onOpen} onPin={onPin} />
        {all.length === 0 && <div className="px-2 py-2 text-xs text-text-subtle">Everything is on the rail.</div>}
        <div className="my-1 h-px bg-border" />
        <div
          role="menuitem"
          tabIndex={0}
          onClick={onCustomize}
          onKeyDown={(e) => { if (e.key === "Enter") onCustomize(); }}
          className="flex h-8 cursor-pointer items-center gap-2.5 rounded-md px-2 text-sm hover:bg-surface-elevated"
        >
          <SlidersHorizontal className="size-4 text-text-subtle" />
          Customize rail…
        </div>
      </div>
    </>,
    document.body,
  );
}
