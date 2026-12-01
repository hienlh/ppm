/**
 * The fingerprint prompt for one sensitive action through PPM: on the relay path, clicking an
 * administrator prompt, an administrator window, the lock or sign-in screen, and Ctrl+Alt+Del
 * each need a passkey scan tied to that action. The prompt says in plain words what is being
 * approved, because the scan is the only thing standing between a page that can talk to the
 * relay and the machine's administrator surfaces.
 *
 * The direct path never asks: it is served by the console host itself, which PPM cannot change.
 */
import { useState } from "react";
import { ShieldCheck, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import type { Path, SurfaceKind } from "../transport/sealed-channel-format";
import { SENSITIVE_SURFACES } from "../transport/service-protocol";

export type SensitiveActionKind = "click" | "type" | "sas";

/** Whether an action on `surface` through this path needs its own scan. Ctrl+Alt+Del included:
 *  it is an action on the surface in front like any other. The service decides; this only lets
 *  the viewer offer the scan before the first refusal. */
export function needsActionConfirm(path: Path, surface: SurfaceKind, _kind?: SensitiveActionKind): boolean {
  return path === "relay" && SENSITIVE_SURFACES.has(surface);
}

const TARGET: Record<SurfaceKind, string> = {
  uac: "the administrator prompt (UAC)",
  elevated: "an administrator window",
  lock: "the lock screen",
  login: "the sign-in screen",
  cad: "the Ctrl+Alt+Del screen",
  secure: "the secure screen",
  desktop: "the desktop",
  unknown: "the screen",
};

/** Friendly names for the admin programs people meet most; anything else shows its file name. */
const PROGRAM_NAMES: Record<string, string> = {
  "taskmgr.exe": "Task Manager",
  "regedit.exe": "Registry Editor",
  "mmc.exe": "Microsoft Management Console",
  "cmd.exe": "Command Prompt",
  "powershell.exe": "Windows PowerShell",
  "pwsh.exe": "PowerShell",
  "windowsterminal.exe": "Windows Terminal",
  "explorer.exe": "File Explorer",
  "msiexec.exe": "Windows Installer",
  "services.exe": "Services",
};

export function programLabel(process: string): string {
  const file = process.split(/[\\/]/).pop() ?? process;
  return PROGRAM_NAMES[file.toLowerCase()] ?? file;
}

/** What the prompt says is being approved, e.g. "Click the administrator prompt (UAC)", or with
 *  the program the service named, "Click the administrator window (Task Manager)". */
export function sensitiveActionLabel(surface: SurfaceKind, kind: SensitiveActionKind, process?: string | null): string {
  if (kind === "sas") return "Press Ctrl+Alt+Del";
  const verb = kind === "click" ? "Click" : "Type into";
  if (process) return `${verb} the administrator window (${programLabel(process)})`;
  return `${verb} ${TARGET[surface]}`;
}

export interface ConsoleHostActionConfirmProps {
  label: string;
  onApprove: () => Promise<void>;
  onCancel: () => void;
  /** Phone layout: the prompt sits above the bottom toolbar instead of the middle. */
  compact?: boolean;
}

export function ConsoleHostActionConfirm({ label, onApprove, onCancel, compact }: ConsoleHostActionConfirmProps) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const approve = async () => {
    setBusy(true);
    setError(null);
    try { await onApprove(); } catch (e) { setError((e as Error).message); } finally { setBusy(false); }
  };
  return (
    <div
      className={cn(
        // Centred on both layouts: on a phone the bottom toolbar (one or two rows, plus the key bar
        // when open) would cover a prompt placed above it, and the tap would land on the toolbar.
        "pointer-events-auto absolute inset-x-2 top-1/2 z-50 mx-auto max-w-sm -translate-y-1/2 rounded-xl border border-border bg-panel p-3 text-sm text-text shadow-lg",
        compact && "text-[13px]",
      )}
      role="dialog"
      aria-label="Approve with your fingerprint"
      data-testid="console-host-action-confirm"
    >
      <div className="flex items-start gap-2">
        <ShieldCheck className="mt-0.5 size-4 shrink-0 text-primary" />
        <div className="min-w-0 flex-1">
          <p className="font-medium" data-testid="console-host-action-label">{label}</p>
          <p className="mt-0.5 text-xs text-text-2">
            Through PPM, each action here needs your fingerprint or face. The fingerprint prompt cannot show
            what it approves, so check this line first.
          </p>
          <p className="mt-1 text-xs text-text-2" data-testid="console-host-action-advice">
            To type a PIN or password, use Remote Desktop over Tailscale.
          </p>
        </div>
        <button type="button" onClick={onCancel} aria-label="Cancel" className="flex size-6 shrink-0 items-center justify-center rounded text-text-3 hover:bg-panel-2 max-md:size-[22px]">
          <X className="size-3.5" />
        </button>
      </div>
      {error && <p className="mt-2 text-xs text-destructive" role="alert">{error}</p>}
      <div className="mt-3 flex justify-end gap-1.5">
        <Button variant="secondary" className={TEXT_BUTTON} onClick={onCancel} disabled={busy}>Cancel</Button>
        <Button className={TEXT_BUTTON} onClick={() => void approve()} disabled={busy} data-testid="console-host-action-approve">
          <ShieldCheck className="size-3.5" /> {busy ? "Waiting…" : "Scan to approve"}
        </Button>
      </div>
    </div>
  );
}
