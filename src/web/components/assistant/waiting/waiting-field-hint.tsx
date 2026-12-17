import type { KeyboardEvent, ReactNode } from "react";
import { cn } from "@/lib/utils";

/**
 * What Enter does in a reply field of the inbox: it sends (Shift+Enter is a new line), nothing while
 * an input method is composing, nothing when the field is empty. `send` is called only with words to
 * send. Escape is the window's (it leaves the field and keeps the draft), so this never handles it.
 */
export function enterToSend(send: () => void, hasWords: boolean) {
  return (e: KeyboardEvent<HTMLElement>) => {
    if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing) return;
    e.preventDefault();
    if (hasWords) send();
  };
}

/** The hint itself: inside a `group/field`, shown on a desktop while the field has the focus, never on a phone. */
export function FieldHintLine() {
  return (
    <p className="mt-1 hidden text-[11px] text-text-secondary @[40rem]/win:block @[40rem]/win:invisible @[40rem]/win:group-focus-within/field:visible" data-waiting-field-hint="">
      Enter send · Shift+Enter new line · Esc back
    </p>
  );
}

/** A field with its key hint under it. */
export function FieldWithHint({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn("group/field", className)}>{children}<FieldHintLine /></div>;
}
