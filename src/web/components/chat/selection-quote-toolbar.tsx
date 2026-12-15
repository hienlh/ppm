/**
 * The small toolbar over text selected in a message: Quote puts the excerpt over the composer as a
 * Reply; Ask on the side starts a `/btw` about it (Claude chats that have started only).
 */
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { MessageSquare, Reply } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { quoteTargetOf, toolbarPosition, type QuoteTarget } from "@/lib/selection-quote";

export function SelectionQuoteToolbar({ root, onQuote, onAskSide }: {
  /** The transcript's scroll element: a selection outside it is not this chat's. */
  root: HTMLElement | null;
  onQuote: (messageId: string, text: string) => void;
  onAskSide?: (text: string) => void;
}) {
  const [target, setTarget] = useState<QuoteTarget | null>(null);
  const phone = useIsMobile();
  const frame = useRef(0);

  useEffect(() => {
    if (!root) return;
    const doc = root.ownerDocument;
    const read = () => {
      cancelAnimationFrame(frame.current);
      frame.current = requestAnimationFrame(() => setTarget(quoteTargetOf(doc.getSelection(), root)));
    };
    doc.addEventListener("selectionchange", read);
    root.addEventListener("scroll", read, { passive: true });
    return () => {
      cancelAnimationFrame(frame.current);
      doc.removeEventListener("selectionchange", read);
      root.removeEventListener("scroll", read);
    };
  }, [root]);

  if (!target || !root) return null;
  const view = root.ownerDocument.defaultView;
  const pos = toolbarPosition(target.rect, { width: view?.innerWidth ?? 1024, height: view?.innerHeight ?? 768 }, phone, { width: onAskSide ? 236 : 96, height: 30 });
  const done = () => {
    root.ownerDocument.getSelection()?.removeAllRanges();
    setTarget(null);
  };
  const button = "flex h-7 items-center gap-1.5 rounded-md px-2 text-xs text-text-primary hover:bg-surface-hover max-md:h-[26px]";

  return createPortal(
    <div
      role="toolbar"
      aria-label="Selected text"
      data-selection-quote=""
      className="fixed z-50 flex items-center gap-0.5 rounded-lg border border-border bg-surface-elevated p-0.5 shadow-lg"
      style={{ top: pos.top, left: pos.left }}
      // Keep the selection: a press on the toolbar would otherwise clear it before the click.
      onMouseDown={(e) => e.preventDefault()}
    >
      <button type="button" className={button} onClick={() => { onQuote(target.messageId, target.text); done(); }}>
        <Reply className="size-3.5" /> Quote
      </button>
      {onAskSide && (
        <button type="button" className={cn(button)} onClick={() => { onAskSide(target.text); done(); }}>
          <MessageSquare className="size-3.5" /> Ask on the side
        </button>
      )}
    </div>,
    root.ownerDocument.body,
  );
}
