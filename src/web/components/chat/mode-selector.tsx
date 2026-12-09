import { useRef, useEffect, useCallback, type KeyboardEvent, type ReactNode } from "react";
import { Hand, Sparkles, ClipboardList, ShieldOff, Check } from "@/lib/icons";

const MODES = [
  { id: "default", label: "Ask before edits", short: "Ask", icon: Hand, description: "Claude will ask for approval before making each edit" },
  { id: "acceptEdits", label: "Smart", short: "Smart", icon: Sparkles, description: "Edits automatically: reads and edits in the project run, a small AI decides the rest, and messages, production, deletes, money, secrets and permission changes always ask" },
  { id: "plan", label: "Plan mode", short: "Plan", icon: ClipboardList, description: "Claude will present a plan before editing" },
  { id: "bypassPermissions", label: "Bypass permissions", short: "Bypass", icon: ShieldOff, description: "Claude will not ask before running commands" },
] as const;

export type ModeId = typeof MODES[number]["id"];

/** The only modes a policy-bound chat may actually run in: the server clamps everything else
 *  (plan, bypass) down to "acceptEdits". The picker must not offer a mode the server would
 *  silently override. */
export const BOUND_ALLOWED_MODE_IDS: readonly ModeId[] = ["default", "acceptEdits"];

/** The mode's full name, for its tooltip and the list. */
export function getModeLabel(id: string): string {
  return MODES.find((m) => m.id === id)?.label ?? "Unknown";
}

/** One word for the composer's mode chip: "Bypass permissions" cut to "Bypass permissio…" read as a bug. */
export function getModeShortLabel(id: string): string {
  return MODES.find((m) => m.id === id)?.short ?? "Unknown";
}

/** Icon component for the mode chip */
export function getModeIcon(id: string) {
  return MODES.find((m) => m.id === id)?.icon ?? Hand;
}

/**
 * What the composer should display and offer, given the locally-chosen `permissionMode` and the
 * server's own `boundPermissionMode` (set only for an extension-bound, policy-enforced chat).
 *
 * The bound mode always wins for display: the server clamps a bound chat's permission mode to
 * "default" or "acceptEdits" regardless of what was last picked locally, so showing the local
 * pick instead (which can still say "bypassPermissions" from before the chat was bound) is what
 * let the composer claim "Bypass permissions" for a chat the server actually ran as acceptEdits.
 * The picker is restricted the same way, so it never offers a mode the server would override.
 */
export function composerModeFor(
  permissionMode: string | undefined,
  boundPermissionMode: string | null | undefined,
): { mode: string | undefined; allowedModeIds: readonly ModeId[] | undefined } {
  return {
    // An unknown mode stays unknown: a guess put "Bypass permissions" on chats the server ran in
    // "Ask before edits".
    mode: boundPermissionMode ?? permissionMode,
    allowedModeIds: boundPermissionMode ? BOUND_ALLOWED_MODE_IDS : undefined,
  };
}

interface ModeSelectorProps {
  value: string;
  onChange: (mode: string) => void;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Restricts the listed options, e.g. `BOUND_ALLOWED_MODE_IDS` for a policy-bound chat.
   *  Every mode is offered when omitted. */
  allowedModeIds?: readonly ModeId[];
  /** Below the modes: the chat's workflow (Spec mode), a choice made alongside the mode, not instead of it. */
  footer?: ReactNode;
}

export function ModeSelector({ value, onChange, open, onOpenChange, allowedModeIds, footer }: ModeSelectorProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  const focusedRef = useRef(0);
  const visibleModes = allowedModeIds ? MODES.filter((m) => allowedModeIds.includes(m.id)) : MODES;

  // Close on click outside
  useEffect(() => {
    if (!open) return;
    const handler = (e: MouseEvent) => {
      if (panelRef.current && !panelRef.current.contains(e.target as Node)) {
        onOpenChange(false);
      }
    };
    // The panel's own document — in a picture-in-picture window the main
    // document never sees these clicks, so the panel would never close.
    const doc = panelRef.current?.ownerDocument ?? document;
    doc.addEventListener("mousedown", handler);
    return () => doc.removeEventListener("mousedown", handler);
  }, [open, onOpenChange]);

  // Focus current mode on open
  useEffect(() => {
    if (open) {
      focusedRef.current = visibleModes.findIndex((m) => m.id === value);
      if (focusedRef.current < 0) focusedRef.current = 0;
    }
  }, [open, value, visibleModes]);

  const handleKeyDown = useCallback((e: KeyboardEvent) => {
    if (e.key === "Escape") {
      onOpenChange(false);
      return;
    }
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const dir = e.key === "ArrowDown" ? 1 : -1;
      focusedRef.current = (focusedRef.current + dir + visibleModes.length) % visibleModes.length;
      const el = panelRef.current?.querySelector(`[data-idx="${focusedRef.current}"]`) as HTMLElement;
      el?.focus();
    }
    if (e.key === "Enter") {
      e.preventDefault();
      const mode = visibleModes[focusedRef.current];
      if (mode) { onChange(mode.id); onOpenChange(false); }
    }
  }, [onChange, onOpenChange, visibleModes]);

  if (!open) return null;

  return (
    <div
      ref={panelRef}
      role="listbox"
      aria-label="Permission modes"
      onKeyDown={handleKeyDown}
      onMouseDown={(e) => e.stopPropagation()}
      onClick={(e) => e.stopPropagation()}
      className="absolute bottom-full left-0 mb-1 z-50 w-72 md:w-80 max-h-[75dvh] overflow-y-auto rounded-lg border border-border popover-solid shadow-[var(--shadow-panel)]"
    >
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <span className="text-xs font-medium text-text-secondary">Modes</span>
        <kbd className="text-[10px] px-1.5 py-0.5 rounded bg-surface-elevated text-text-subtle border border-border">
          Shift + Tab
        </kbd>
      </div>
      <div className="py-1">
        {visibleModes.map((mode, idx) => {
          const Icon = mode.icon;
          const isActive = mode.id === value;
          return (
            <button
              key={mode.id}
              data-idx={idx}
              role="option"
              aria-selected={isActive}
              tabIndex={0}
              onClick={() => { onChange(mode.id); onOpenChange(false); }}
              className={`w-full flex items-start gap-3 px-3 py-2.5 text-left transition-colors hover:bg-surface-elevated focus:bg-surface-elevated focus:outline-none ${isActive ? "bg-surface-elevated" : ""}`}
            >
              <Icon className="size-4 mt-0.5 shrink-0 text-text-secondary" />
              <div className="flex-1 min-w-0">
                <div className="text-sm font-medium text-text-primary">{mode.label}</div>
                <div className="text-xs text-text-subtle leading-snug">{mode.description}</div>
              </div>
              {isActive && <Check className="size-4 mt-0.5 shrink-0 text-primary" />}
            </button>
          );
        })}
      </div>
      {footer}
    </div>
  );
}
