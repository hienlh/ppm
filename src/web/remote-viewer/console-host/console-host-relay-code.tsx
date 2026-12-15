/**
 * "Add a device": a one-time code for Remote Desktop through PPM, asked for from a session with full
 * rights: over Tailscale or through PPM (`enroll-code-request`; never the tunnel door, at most three
 * a session). A device already enrolled can so let another device's PPM page in without anyone
 * running a command at the machine, and the service's log names which passkey let which one in.
 *
 * Ready, it shows a QR code of the enrolment link (`https://<PPM>/?consoleHostEnrol=relay#code=…`,
 * which PPM opens straight onto the relay's enrol form), the code, when it stops working, and Copy.
 * The PPM address comes from `addDevicePpmOrigin`; without one only the code is shown. The code
 * lives only in the service's memory; the viewer neither stores nor sends it anywhere else.
 */
import { useState } from "react";
import { QRCodeSVG } from "qrcode.react";
import { Check, Copy, Link as LinkIcon, Loader2, MonitorSmartphone, ShieldCheck as Fingerprint, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { formatEnrollCode, normalizeEnrollCode } from "../transport/service-protocol";
import { copyText, displayHost, needsTailscale, relayEnrolLink } from "./console-host-add-device";

export type RelayCodeState =
  | { status: "idle" }
  | { status: "asking" }
  /** The relay: the machine asks for a fresh scan before it gives the code. */
  | { status: "scan" }
  | { status: "scanning" }
  | { status: "ready"; code: string; path?: "direct" | "relay"; expiresAt: number }
  | { status: "error"; message: string };

/** What the button and the dialog are called, in the strip, the menu and the dialog alike. */
export const ADD_DEVICE_LABEL = "Add a device";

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
  directOrigin?: string;
  state: RelayCodeState;
  onRetry: () => void;
  /** The relay's fresh scan before the code (`scan` state). */
  onScan: () => void;
  onClose: () => void;
  /** PPM's address for the new device (`addDevicePpmOrigin`); null shows the code without a link. */
  ppmOrigin?: string | null;
  compact?: boolean;
}

type Copied = { what: "code" | "link"; ok: boolean } | null;

export function ConsoleHostRelayCode({ state, onRetry, onScan, onClose, ppmOrigin, directOrigin, compact }: ConsoleHostRelayCodeProps) {
  const [copied, setCopied] = useState<Copied>(null);
  if (state.status === "idle") return null;
  const code = state.status === "ready" ? displayRelayCode(state.code) : null;
  const direct = state.status === "ready" && state.path === "direct";
  const link = state.status === "ready" ? (direct && directOrigin
    ? `${new URL(directOrigin).origin}/#code=${normalizeEnrollCode(state.code)}`
    : direct ? null : relayEnrolLink(ppmOrigin, state.code)) : null;
  const copy = async (what: "code" | "link", text: string) => setCopied({ what, ok: await copyText(text) });
  return (
    <div
      className={cn(
        // Centred like the fingerprint prompt: on a phone the bottom bar would cover anything lower.
        // Scrolls inside itself on a short screen rather than running off it.
        "pointer-events-auto absolute inset-x-2 top-1/2 z-50 mx-auto max-h-[calc(100%-1rem)] max-w-sm -translate-y-1/2 overflow-y-auto rounded-xl border border-border bg-panel p-3 text-sm text-text shadow-lg",
        compact && "text-[13px]",
      )}
      role="dialog"
      aria-label={ADD_DEVICE_LABEL}
      data-testid="console-host-relay-code"
      data-status={state.status}
    >
      <div className="flex items-start gap-2">
        <MonitorSmartphone className="mt-0.5 size-4 shrink-0 text-primary" />
        <div className="min-w-0 flex-1">
          <p className="font-medium">{ADD_DEVICE_LABEL}</p>
          <p className="mt-0.5 text-xs text-text-2">
            {direct ? "For this Tailscale address only. The new device needs Tailscale signed in to your account."
              : "For Remote Desktop through PPM only. This code does not work at the Tailscale address on port 8444."}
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
          {link ? (
            <div className="mt-3 flex flex-col items-center gap-1.5" data-testid="console-host-add-device-link" data-link-host={displayHost(link)}>
              {/* White behind the code whatever the theme: a phone camera reads dark on light. */}
              <div className="rounded-md bg-white p-2" data-testid="console-host-add-device-qr" aria-hidden="true">
                <QRCodeSVG value={link} size={compact ? 136 : 152} bgColor="#ffffff" fgColor="#000000" level="L" style={{ display: "block" }} />
              </div>
              <p className="text-center text-xs text-text-2">
                Scan it with the new device&apos;s camera. It opens <span className="font-medium text-text">{displayHost(link)}</span> with the code filled in;
                {direct ? "then choose Enrol and scan." : "sign in to PPM there if asked, then enrol."} Check that this is your machine&apos;s address.
              </p>
              {!direct && needsTailscale(link) && (
                <p className="text-center text-xs text-amber-600 dark:text-amber-400" data-testid="console-host-add-device-tailnet-note">
                  This address only opens on a device with Tailscale. Without it, open PPM&apos;s public address and type the code.
                </p>
              )}
            </div>
          ) : (
            <p className="mt-3 text-xs text-text-2" data-testid="console-host-add-device-steps">
              {direct ? "On the new device, open this same Tailscale address and enter this code."
                : "On the new device, open PPM, then Remote Desktop through PPM, and enter this code."}
            </p>
          )}
          <p
            className="mt-3 select-all rounded-md border border-border bg-background px-2 py-1.5 text-center font-mono text-lg tracking-wider"
            data-testid="console-host-relay-code-value"
          >
            {code}
          </p>
          <p className="mt-1.5 text-xs text-text-2">
            <span data-testid="console-host-relay-code-expiry">{relayCodeExpiry(state.expiresAt, Date.now())}</span>. It works once.
          </p>
          {copied && !copied.ok && (
            <p className="mt-1 text-xs text-text-2">This browser would not copy it. Press and hold the {copied.what} to copy it.</p>
          )}
          <div className="mt-3 flex flex-wrap justify-end gap-1.5">
            <Button variant="secondary" className={TEXT_BUTTON} onClick={onClose}>Done</Button>
            {link && (
              <Button
                variant="secondary"
                className={TEXT_BUTTON}
                onClick={() => void copy("link", link)}
                data-testid="console-host-add-device-copy-link"
                data-copied={copied?.what === "link" ? (copied.ok ? "yes" : "no") : undefined}
              >
                {copied?.what === "link" && copied.ok ? <Check className="size-3.5" /> : <LinkIcon className="size-3.5" />}
                {copied?.what === "link" && copied.ok ? "Copied" : "Copy link"}
              </Button>
            )}
            <Button
              className={TEXT_BUTTON}
              onClick={() => void copy("code", code)}
              data-testid="console-host-relay-code-copy"
              data-copied={copied?.what === "code" ? (copied.ok ? "yes" : "no") : undefined}
            >
              {copied?.what === "code" && copied.ok ? <><Check className="size-3.5" /> Copied</> : <><Copy className="size-3.5" /> Copy code</>}
            </Button>
          </div>
        </>
      )}
    </div>
  );
}
