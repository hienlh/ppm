/**
 * The frame of every chart form and of the phone's detail: a bottom sheet below `md`, a dialog on
 * a desktop. The dialog's width is passed as `sm:max-w-*` because the primitive caps itself at
 * `sm:max-w-lg`, which beats a bare `max-w-*`.
 */
import type { ReactNode } from "react";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { cn } from "@/lib/utils";

export function OrgSheet({ open, onClose, title, wide, testId, children }: {
  open: boolean;
  onClose: () => void;
  title: string;
  wide?: boolean;
  testId?: string;
  children: ReactNode;
}) {
  const isMobile = useIsMobile();
  if (isMobile) {
    return (
      <BottomSheet open={open} onClose={onClose} className="flex max-h-[88vh] flex-col">
        <p className="shrink-0 truncate px-3 pb-2 text-center text-sm font-semibold">{title}</p>
        {/* A plain scroller: the sheet has a maximum height but no fixed one, and a percentage
            height inside it (what a ScrollArea viewport uses) never resolves, so it would not scroll. */}
        <div data-org-sheet={testId} className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 pb-3">{children}</div>
      </BottomSheet>
    );
  }
  return (
    <Dialog open={open} onOpenChange={(v) => !v && onClose()}>
      <DialogContent data-org-sheet={testId} className={cn(wide ? "sm:max-w-xl" : "sm:max-w-md", "max-h-[85vh] overflow-y-auto")}>
        <DialogHeader><DialogTitle className="truncate text-sm">{title}</DialogTitle></DialogHeader>
        {children}
      </DialogContent>
    </Dialog>
  );
}

/** The footer of a form: Cancel and the one action, in the thumb zone on a phone. */
export function OrgSheetFooter({ children }: { children: ReactNode }) {
  return <div className="mt-4 flex flex-wrap items-center justify-end gap-2">{children}</div>;
}

export function Field({ label, hint, htmlFor, children }: { label: string; hint?: string; htmlFor?: string; children: ReactNode }) {
  return (
    <div className="mt-3 flex flex-col gap-1">
      <label htmlFor={htmlFor} className="text-[11.5px] font-semibold text-text-2">{label}</label>
      {children}
      {hint && <span className="text-[11px] text-text-3">{hint}</span>}
    </div>
  );
}

/** A text input or select at the standard control height (28px, 26px on a phone). */
export const FIELD_CONTROL = "h-7 w-full min-w-0 rounded-md border border-border bg-bg px-2 text-xs text-foreground outline-none focus:border-primary max-md:h-[26px]";
export const FIELD_AREA = "min-h-[72px] w-full min-w-0 resize-y rounded-md border border-border bg-bg px-2 py-1.5 text-xs text-foreground outline-none focus:border-primary";
