import { useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { EyeOff, LayoutGrid, MoreHorizontal, SlidersHorizontal } from "@/lib/icons";
import { useSettingsStore } from "@/stores/settings-store";
import { useEscape } from "./rail-more-menu";

/** Right-click on a rail item: hide it, move it into More, customize the rail, or go back to the classic rail. */
export function RailItemMenu({ x, y, label, onHide, onMoveToMore, onCustomize, onClose }: {
  x: number;
  y: number;
  label: string;
  onHide: () => void;
  onMoveToMore: () => void;
  onCustomize: () => void;
  onClose: () => void;
}) {
  useEscape(onClose);
  const setRailClassic = useSettingsStore((s) => s.setRailClassic);
  const ref = useRef<HTMLDivElement>(null);
  const [top, setTop] = useState(y);
  useLayoutEffect(() => {
    const h = ref.current?.offsetHeight ?? 0;
    setTop(Math.max(8, Math.min(y, window.innerHeight - h - 8)));
  }, [y]);
  const rows = [
    { key: "hide", icon: EyeOff, text: "Hide from rail", run: onHide },
    { key: "more", icon: MoreHorizontal, text: "Move to More", run: onMoveToMore },
    { key: "customize", icon: SlidersHorizontal, text: "Customize rail…", run: onCustomize },
    { key: "classic", icon: LayoutGrid, text: "Show all (classic rail)", run: () => setRailClassic(true) },
  ];
  return createPortal(
    <>
      <div className="fixed inset-0 z-40" onClick={onClose} onContextMenu={(e) => { e.preventDefault(); onClose(); }} />
      <div
        ref={ref}
        role="menu"
        aria-label={`${label} menu`}
        data-rail-item-menu=""
        className="fixed z-50 w-52 rounded-lg border border-border bg-background p-1 shadow-lg"
        style={{ left: x + 4, top }}
      >
        {rows.map(({ key, icon: Icon, text, run }) => (
          <div
            key={key}
            role="menuitem"
            tabIndex={0}
            data-rail-menu={key}
            onClick={() => { onClose(); run(); }}
            onKeyDown={(e) => { if (e.key === "Enter") { onClose(); run(); } }}
            className="flex h-8 cursor-pointer items-center gap-2.5 rounded-md px-2 text-sm hover:bg-surface-elevated"
          >
            <Icon className="size-4 text-text-subtle" />
            {text}
          </div>
        ))}
      </div>
    </>,
    document.body,
  );
}
