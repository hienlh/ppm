/**
 * A one-time code for Remote Desktop through PPM, asked for from a session with full rights: over
 * Tailscale or through PPM (`enroll-code-request`; never the tunnel door, at most three a session).
 * A device already enrolled can so enrol another device's PPM page without anyone running a
 * command at the machine, and the service's log names which passkey let which one in.
 *
 * The code is shown with a Copy button and the time it stops working. It lives only in the
 * service's memory; the viewer neither stores nor sends it anywhere else.
 */
import { useState } from "react";
import { Check, Copy, KeyRound, Loader2, ShieldCheck as Fingerprint, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { formatEnrollCode, normalizeEnrollCode } from "../transport/service-protocol";
import { copyTextWithGesture, writeClientClipboard } from "../remote-desktop-clipboard-client";

export type RelayCodeState =
  | { status: "idle" }
  | { status: "asking" }
  /** The relay: the machine asks for a fresh scan before it gives the code. */
  | { status: "scan" }
  | { status: "scanning" }
  | { status: "ready"; code: string; expiresAt: number }
  | { status: "error"; message: string };

/** The code as people type it (`XXXX-XXXX-XXXX`), whatever spacing the service sent. */
export function displayRelayCode(code: string): string {
  const n = normalizeEnrollCode(code);
  return n ? formatEnrollCode(n) : code;
}

/** "Works until 10:42 (about 10 minutes)". `expiresAt` is Unix ms; seconds are accepted too. */
export function relayCodeExpiry(expiresAt: number, now: number, locale?: string): string {
  const ms = expiresAt < 1e12 ? expiresAt * 1000 : expiresAt;
  const at = new Date(ms).toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" });
  const minutes = Math.max(0, Math.round((ms - now) / 60_000));
  const left = minutes === 0 ? "less than a minute" : minutes === 1 ? "about 1 minute" : `about ${minutes} minutes`;
  return `Works until ${at} (${left})`;
}

export interface ConsoleHostRelayCodeProps {
  state: RelayCodeState;
  onRetry: () => void;
  /** The relay's fresh scan before the code (`scan` state). */
  onScan: () => void;
  onClose: () => void;
  compact?: boolean;
}

export function ConsoleHostRelayCode({ state, onRetry, onScan, onClose, compact }: ConsoleHostRelayCodeProps) {
  const [copied, setCopied] = useState<"yes" | "no" | null>(null);
  if (state.status === "idle") return null;
  const code = state.status === "ready" ? displayRelayCode(state.code) : null;
  const copy = async () => {
    if (!code) return;
    // The async clipboard needs a secure context, which the service's own page always is; the
    // gesture copy is the fallback for a browser without it, and must run inside the click.
    let ok = "clipboard" in navigator ? await writeClientClipboard(code) : copyTextWithGesture(code);
    if (!ok) ok = copyTextWithGesture(code);
    setCopied(ok ? "yes" : "no");
  };
  return (
    <div
      className={cn(
        // Centred like the fingerprint prompt: on a phone the bottom bar would cover anything lower.
        "pointer-events-auto absolute inset-x-2 top-1/2 z-50 mx-auto max-w-sm -translate-y-1/2 rounded-xl border border-border bg-panel p-3 text-sm text-text shadow-lg",
        compact && "text-[13px]",
      )}
      role="dialog"
      aria-label="Code for PPM (relay)"
      data-testid="console-host-relay-code"
      data-status={state.status}
    >
      <div className="flex items-start gap-2">
        <KeyRound className="mt-0.5 size-4 shrink-0 text-primary" />
        <div className="min-w-0 flex-1">
          <p className="font-medium">Code for PPM (relay)</p>
          <p className="mt-0.5 text-xs text-text-2">
            Enter it on Remote Desktop in PPM, on the device you want to enrol. It works once.
          </p>
        </div>
        <button type="button" onClick={onClose} aria-label="Close" className="flex size-6 shrink-0 items-center justify-center rounded text-text-3 hover:bg-panel-2 max-md:size-[22px]">
          <X className="size-3.5" />
        </button>
      </div>

      {state.status === "asking" && (
        <p className="mt-3 flex items-center gap-2 text-xs text-text-2"><Loader2 className="size-3.5 animate-spin" /> Asking the machine…</p>
      )}
      {state.status === "scan" && (
        <>
          <p className="mt-3 text-xs text-text-2" data-testid="console-host-relay-code-scan-note">
            Scan your fingerprint to get the code. Each code through PPM needs a fresh scan, so nothing on this page can ask for one without you.
          </p>
          <div className="mt-3 flex justify-end">
            <Button className={TEXT_BUTTON} onClick={onScan} data-testid="console-host-relay-code-scan">
              <Fingerprint className="size-3.5" /> Scan fingerprint
            </Button>
          </div>
        </>
      )}
      {state.status === "scanning" && (
        <p className="mt-3 flex items-center gap-2 text-xs text-text-2"><Loader2 className="size-3.5 animate-spin" /> Waiting for your fingerprint…</p>
      )}
      {state.status === "error" && (
        <>
          <p className="mt-3 text-xs text-destructive" role="alert">{state.message}</p>
          <div className="mt-3 flex justify-end">
            <Button variant="secondary" className={TEXT_BUTTON} onClick={onRetry}>Try again</Button>
          </div>
        </>
      )}
      {state.status === "ready" && code && (
        <>
          <p
            className="mt-3 select-all rounded-md border border-border bg-background px-2 py-1.5 text-center font-mono text-lg tracking-wider"
            data-testid="console-host-relay-code-value"
          >
            {code}
          </p>
          <p className="mt-1.5 text-xs text-text-2" data-testid="console-host-relay-code-expiry">
            {relayCodeExpiry(state.expiresAt, Date.now())}
          </p>
          {copied === "no" && (
            <p className="mt-1 text-xs text-text-2">This browser would not copy it. Press and hold the code to copy it.</p>
          )}
          <div className="mt-3 flex justify-end gap-1.5">
            <Button variant="secondary" className={TEXT_BUTTON} onClick={onClose}>Done</Button>
            <Button className={TEXT_BUTTON} onClick={() => void copy()} data-testid="console-host-relay-code-copy" data-copied={copied ?? undefined}>
              {copied === "yes" ? <><Check className="size-3.5" /> Copied</> : <><Copy className="size-3.5" /> Copy</>}
            </Button>
          </div>
        </>
      )}
    </div>
  );
}
