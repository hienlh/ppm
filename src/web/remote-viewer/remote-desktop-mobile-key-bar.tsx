/**
 * Compact function/combo key row shown above the toolbar while the virtual keyboard is open.
 * Modifiers (Ctrl/Alt/Shift/Win) are STICKY: tap to hold (sends the key-down immediately,
 * highlights the button), tap again to release (key-down was already sent, so this just sends
 * the matching key-up) — lets a chord like "Ctrl + tap on the video" be built one tap at a time.
 * The combo buttons (Ctrl+C etc.) are a shortcut for the same idea: one tap sends the whole
 * down/up sequence, independent of whatever sticky modifiers happen to be held. Fn swaps the
 * Esc/Tab/arrow group for F1–F12, the keys Windows App's keyboard offers that a phone's lacks.
 * Buttons follow rule 3 of `docs/design-guidelines.md` (26px with text on a phone).
 *
 * No server changes needed — every button here is just the existing `{type:"key",code,down}`
 * protocol `use-remote-input-capture.ts` already speaks; the server's own `heldKeyCodes`
 * tracking (`remote-desktop-session.ts`) already releases anything sent down:true here too on
 * disconnect/heartbeat-timeout, the same as a real held key.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { cn } from "@/lib/utils";

/** Ctrl/Cmd + C or X, by `code` rather than by button label so renaming a button cannot
 *  silently stop the host clipboard being fetched. */
function isCopyChord(codes: readonly string[]): boolean {
  const mod = codes.includes("ControlLeft") || codes.includes("MetaLeft");
  return mod && (codes.includes("KeyC") || codes.includes("KeyX"));
}

function isSasChord(codes: readonly string[]): boolean {
  return codes.includes("ControlLeft") && codes.includes("AltLeft") && codes.includes("Delete");
}

export interface RemoteDesktopMobileKeyBarProps {
  sendMessage: (msg: Record<string, unknown>) => void;
  /** Fired after a copy/cut combo — the touch equivalent of the desktop's Ctrl+C cue, since
   *  none of these buttons goes through `use-remote-input-capture`'s key handler. */
  onCopyCombo?: () => void;
  /** The sticky modifiers now held, so letters typed on the soft keyboard can become a chord. */
  onHeldChange?: (held: ReadonlySet<string>) => void;
  /** A real Secure Attention Sequence. When given, the Ctrl+Alt+Del button calls it instead of
   *  pressing the three keys — only a service in the console session can raise one. */
  onSas?: () => void;
}

export const MODIFIERS = [
  { label: "Ctrl", code: "ControlLeft" },
  { label: "Alt", code: "AltLeft" },
  { label: "Shift", code: "ShiftLeft" },
  { label: "Win", code: "MetaLeft" },
] as const;

export const FUNCTION_KEYS = [
  { label: "Esc", code: "Escape" },
  { label: "Tab", code: "Tab" },
  { label: "←", code: "ArrowLeft" },
  { label: "↑", code: "ArrowUp" },
  { label: "↓", code: "ArrowDown" },
  { label: "→", code: "ArrowRight" },
] as const;

/** Shown instead of `FUNCTION_KEYS` while Fn is on. */
export const F_KEYS = Array.from({ length: 12 }, (_, i) => ({ label: `F${i + 1}`, code: `F${i + 1}` }));

export const COMBOS: readonly { label: string; codes: readonly string[] }[] = [
  { label: "Ctrl+C", codes: ["ControlLeft", "KeyC"] },
  { label: "Ctrl+V", codes: ["ControlLeft", "KeyV"] },
  { label: "Ctrl+Z", codes: ["ControlLeft", "KeyZ"] },
  { label: "Ctrl+A", codes: ["ControlLeft", "KeyA"] },
  { label: "Alt+Tab", codes: ["AltLeft", "Tab"] },
  { label: "Alt+F4", codes: ["AltLeft", "F4"] },
  { label: "PrtSc", codes: ["PrintScreen"] },
  // Task Manager: unlike Ctrl+Alt+Del, Windows accepts this one from SendInput.
  { label: "Ctrl+Shift+Esc", codes: ["ControlLeft", "ShiftLeft", "Escape"] },
  // Windows blocks synthetic Ctrl+Alt+Del (the Secure Attention Sequence) from SendInput
  // regardless of privilege level — this is an OS restriction, not a bug here. The button is
  // best-effort: harmless to try, and there is no way to detect the block ahead of time.
  { label: "Ctrl+Alt+Del", codes: ["ControlLeft", "AltLeft", "Delete"] },
];

/** Cancelling `mousedown` is what keeps focus where it is; the click still fires. */
export function keepKeyboardFocus(e: { preventDefault: () => void }): void {
  e.preventDefault();
}

function KeyBarButton({
  onClick,
  active,
  className,
  children,
}: {
  onClick: () => void;
  active?: boolean;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        TEXT_CONTROL_HEIGHT,
        "min-w-[26px] shrink-0 whitespace-nowrap rounded-md px-2 text-[11.5px] font-medium text-white/80",
        "active:bg-white/15 transition-colors",
        active && "bg-primary text-primary-foreground",
        className,
      )}
    >
      {children}
    </button>
  );
}

export function RemoteDesktopMobileKeyBar({ sendMessage, onCopyCombo, onHeldChange, onSas }: RemoteDesktopMobileKeyBarProps) {
  const [held, setHeld] = useState<ReadonlySet<string>>(new Set());
  const [fnOn, setFnOn] = useState(false);
  const heldRef = useRef(held);
  heldRef.current = held;
  const onHeldChangeRef = useRef(onHeldChange);
  onHeldChangeRef.current = onHeldChange;
  useEffect(() => { onHeldChangeRef.current?.(held); }, [held]);
  useEffect(() => () => onHeldChangeRef.current?.(new Set()), []);

  // Safety net: a modifier left toggled on must not stay logically held on the host once this
  // bar goes away (keyboard dismissed, sheet closed) — same reasoning as `releaseAll` elsewhere.
  useEffect(() => {
    return () => {
      heldRef.current.forEach((code) => sendMessage({ type: "key", code, down: false }));
    };
  }, [sendMessage]);

  const toggleModifier = useCallback((code: string) => {
    setHeld((prev) => {
      const isHeld = prev.has(code);
      sendMessage({ type: "key", code, down: !isHeld });
      const next = new Set(prev);
      if (isHeld) next.delete(code); else next.add(code);
      return next;
    });
  }, [sendMessage]);

  const tapKey = useCallback((code: string) => {
    sendMessage({ type: "key", code, down: true });
    sendMessage({ type: "key", code, down: false });
  }, [sendMessage]);

  const sendCombo = useCallback((codes: readonly string[]) => {
    if (onSas && isSasChord(codes)) { onSas(); return; }
    // Press down in order, release in reverse — mirrors physically pressing then releasing a
    // chord (last key down first key up would read as a different shortcut on some apps).
    codes.forEach((code) => sendMessage({ type: "key", code, down: true }));
    [...codes].reverse().forEach((code) => sendMessage({ type: "key", code, down: false }));
    if (isCopyChord(codes)) onCopyCombo?.();
  }, [sendMessage, onCopyCombo, onSas]);

  return (
    <div
      className="flex shrink-0 items-center gap-1 overflow-x-auto border-t border-white/10 bg-black/90 px-2 py-1.5"
      data-testid="remote-desktop-mobile-key-bar"
      // A tap on a button here would otherwise move focus off the hidden input: the soft
      // keyboard closes, the input's blur closes this bar, and the bar is gone before the click
      // reaches the button — the key never sent and every sticky modifier released.
      onMouseDown={keepKeyboardFocus}
    >
      {MODIFIERS.map((m) => (
        <KeyBarButton key={m.code} onClick={() => toggleModifier(m.code)} active={held.has(m.code)}>
          {m.label}
        </KeyBarButton>
      ))}
      <div className="mx-0.5 w-px shrink-0 bg-white/10" />
      <KeyBarButton onClick={() => setFnOn((on) => !on)} active={fnOn}>Fn</KeyBarButton>
      {(fnOn ? F_KEYS : FUNCTION_KEYS).map((k) => (
        <KeyBarButton key={k.code} onClick={() => tapKey(k.code)}>{k.label}</KeyBarButton>
      ))}
      <div className="mx-0.5 w-px shrink-0 bg-white/10" />
      {COMBOS.map((c) => (
        <KeyBarButton key={c.label} onClick={() => sendCombo(c.codes)}>{c.label}</KeyBarButton>
      ))}
    </div>
  );
}
