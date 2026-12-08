/**
 * What the console host viewer shows before a session: connecting, the fingerprint scan, device
 * enrolment with a one-time code, a service whose key changed, and a closed connection.
 *
 * The scan button names the page this viewer is running inside, because a page that embeds the
 * viewer could try to talk someone into scanning for it; the name is the browser's own record of
 * the embedding origin, not anything a page can set.
 */
import { useState } from "react";
import { KeyRound, Loader2, MonitorX, RotateCw, ShieldAlert, ShieldCheck as Fingerprint } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import type { TransportState } from "../transport/service-transport";
import type { Path } from "../transport/sealed-channel-format";
import { takeEnrolCode } from "./console-host-enrol-link";
import { formatEnrollCode } from "../transport/enroll-code-format";
import { ConsoleHostTailscaleLink } from "./console-host-tailscale-link";

const BYE_TEXT: Record<string, string> = {
  closed: "The connection closed.",
  replaced: "Remote Desktop was opened on another device, which took over this session.",
  expired: "The session reached its eight-hour limit. Scan again to continue.",
  off: "The console host was turned off at the machine.",
  "service-stopping": "The console host is restarting. Try again in a moment.",
  protocol: "The connection broke off. Try again.",
  "auth-failed": "The machine did not accept that. Scan or enrol again.",
  "locked-out": "Too many failed attempts on this path. It is locked for now; the other path still works.",
  busy: "The machine is busy with other connection attempts. Try again in a moment.",
  version: "This page is out of date. Reload the page.",
  timeout: "The connection took too long to sign in.",
  "relay-disabled": "Remote Desktop through PPM is turned off on this machine. Use Tailscale.",
  "wrong-user": "This PPM runs as a different user than the one signed in at the machine.",
  // The signed-in user's session is not on the machine's screen (disconnected, e.g. taken by an
  // RDP connection): nobody else is signed in, so "different user" would be wrong.
  "no-console-user": "Nobody is signed in at the machine's screen (a Remote Desktop/RDP connection may have taken the session). Sign in at the machine or over Tailscale.",
};

export function byeText(reason: string | null): string {
  return (reason && BYE_TEXT[reason]) || reason || "The connection closed.";
}

/** The origin this viewer is embedded in, or its own when it is the top-level page. */
export function embeddingOrigin(): string {
  try {
    const ancestors = (location as Location & { ancestorOrigins?: DOMStringList }).ancestorOrigins;
    if (ancestors && ancestors.length > 0) return ancestors[0]!;
    if (window.top !== window && document.referrer) return new URL(document.referrer).origin;
  } catch { /* fall back to our own */ }
  return location.origin;
}

/** Whether a device with no pin for this path is offered a scan beside enrolment. Not on the
 *  relay: a scan there without a relay passkey only adds a failed attempt toward its lockout. */
export function offersScanWithoutPin(path: Path): boolean {
  return path !== "relay";
}

function hostLabel(origin: string): string {
  try { return new URL(origin).host; } catch { return origin; }
}

export interface ConsoleHostGateProps {
  state: TransportState;
  detail: string | null;
  path: Path;
  onScan: () => Promise<void>;
  onEnroll: (code: string, deviceName?: string) => Promise<void>;
  onReconnect: () => void;
  /** Offer the scan before enrolment when there is no pin: the viewer is inside another page. */
  preferScan?: boolean;
  /** The service's own page over Tailscale (`directOrigin`). On the relay's enrol and error screens
   *  it is shown with a QR code and Copy, so nobody has to remember it on a new device. */
  tailscaleOrigin?: string | null;
}

/** Closings that are not a problem with getting in: the person or another device ended it, or the
 *  page only needs a reload. Those screens do not need another way in. */
const PLAIN_CLOSE = new Set(["closed", "replaced", "version"]);

/** Whether the relay's screen offers the Tailscale address: where it asks for a code or turned the
 *  person away, not while connecting, waiting for a scan that should just work, or after an
 *  ordinary close. */
export function offersTailscaleLink(path: Path, state: TransportState, detail: string | null = null): boolean {
  if (path !== "relay") return false;
  if (state === "closed") return !PLAIN_CLOSE.has(detail ?? "closed");
  return state === "needs-enroll" || state === "key-changed";
}

export function ConsoleHostGate({ state, detail, path, onScan, onEnroll, onReconnect, preferScan, tailscaleOrigin }: ConsoleHostGateProps) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (fn: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try { await fn(); } catch (e) { setError((e as Error).message); } finally { setBusy(false); }
  };

  return (
    <div className="flex h-full w-full items-center justify-center overflow-y-auto bg-background p-4 text-foreground" data-testid="console-host-gate" data-gate-state={state}>
      <div className="flex w-full max-w-sm flex-col gap-3 text-sm leading-relaxed">
        {state === "connecting" && (
          <Status icon={<Loader2 className="size-5 animate-spin" />} title="Connecting to the machine…" />
        )}
        {state === "authenticating" && (
          <Status icon={<Fingerprint className="size-5" />} title="Waiting for your fingerprint or face…" />
        )}
        {state === "ready-to-scan" && (
          <>
            <Status icon={<Fingerprint className="size-5" />} title="Scan your fingerprint to open Remote Desktop" />
            <p className="text-muted-foreground" data-testid="console-host-embedder">
              Opened inside <span className="font-medium text-foreground">{hostLabel(embeddingOrigin())}</span>.
              Only scan if you opened Remote Desktop yourself.
            </p>
            <Button className={cn(TEXT_BUTTON, "self-start")} disabled={busy} onClick={() => void run(onScan)} data-testid="console-host-scan">
              <Fingerprint className="size-3.5" /> Scan fingerprint
            </Button>
          </>
        )}
        {state === "key-changed" && (
          <>
            <Status icon={<ShieldAlert className="size-5 text-amber-500" />} title="This machine's key has changed" />
            <p className="text-muted-foreground">
              That happens after the console host is reinstalled — or when something sits between you and the machine.
              If you did not reinstall it, stop here. Otherwise enrol this device again with a new code.
            </p>
            {/* Never filled in from a link here: this screen exists to make someone stop and think. */}
            <EnrollForm path={path} busy={busy} takeLinkCode={false} onSubmit={(code, name) => void run(() => onEnroll(code, name))} />
          </>
        )}
        {state === "needs-enroll" && (() => {
          const enrol = (
            <div className="flex flex-col gap-2" key="enrol">
              <Status icon={<KeyRound className="size-5" />} title={preferScan ? "First time on this device? Enrol it" : "Enrol this device"} />
              <p className="text-muted-foreground">
                {path === "direct"
                  ? "Enter the one-time code the installer showed at the machine, or run the console host's enroll-code command as an administrator."
                  : "Enter a one-time code for Remote Desktop through PPM. Get one on a device already enrolled: Add a device in its Remote Desktop, then scan the QR code it shows with this device. Or ask the installer for one."}
              </p>
              <EnrollForm path={path} busy={busy} onSubmit={(code, name) => void run(() => onEnroll(code, name))} />
            </div>
          );
          const scan = (
            <div className="flex flex-col gap-1" key="scan">
              {preferScan && <Status icon={<Fingerprint className="size-5" />} title="Scan your fingerprint to open Remote Desktop" />}
              <p className="text-muted-foreground" data-testid="console-host-embedder-enrolled">
                {preferScan ? "If this device is already enrolled with this machine, scan." : "Already enrolled this device with this machine, in another tab or app? Scan instead."}
                {" "}Opened inside <span className="font-medium text-foreground">{hostLabel(embeddingOrigin())}</span>.
              </p>
              <Button variant={preferScan ? "default" : "secondary"} className={cn(TEXT_BUTTON, "self-start")} disabled={busy} onClick={() => void run(onScan)} data-testid="console-host-scan-enrolled">
                <Fingerprint className="size-3.5" /> Scan fingerprint
              </Button>
            </div>
          );
          // Inside PPM's frame the browser may keep no storage at all (third-party storage blocked),
          // so a device enrolled before arrives here every time: the scan comes first.
          // On the relay there is no such frame: PPM's page keeps its storage, so no relay pin means
          // no relay passkey, and a scan could only fail and count toward locking the relay.
          const sections = !offersScanWithoutPin(path) ? [enrol] : preferScan ? [scan, enrol] : [enrol, scan];
          return (
            <div className="flex flex-col gap-3 [&>*+*]:border-t [&>*+*]:border-border [&>*+*]:pt-3">
              {sections}
            </div>
          );
        })()}
        {state === "closed" && (
          <>
            <Status icon={<MonitorX className="size-5" />} title={byeText(detail)} />
            {detail === "version" ? (
              // Reloading is the only fix: retrying with this copy of the page would only add to the
              // service's count of failed attempts on this path.
              <Button className={cn(TEXT_BUTTON, "self-start")} onClick={() => location.reload()} data-testid="console-host-reload">
                <RotateCw className="size-3.5" /> Reload page
              </Button>
            ) : (
              <Button variant="secondary" className={cn(TEXT_BUTTON, "self-start")} onClick={onReconnect} data-testid="console-host-reconnect">
                <RotateCw className="size-3.5" /> Try again
              </Button>
            )}
          </>
        )}
        {(error || ((state === "ready-to-scan" || state === "needs-enroll") && detail)) && (
          <p className="text-destructive" role="alert" data-testid="console-host-gate-error">{error ?? detail}</p>
        )}
        {offersTailscaleLink(path, state, detail) && (
          <ConsoleHostTailscaleLink
            origin={tailscaleOrigin}
            title={state === "closed" ? "Another way in: over Tailscale" : "Or enrol over Tailscale"}
          />
        )}
      </div>
    </div>
  );
}

function Status({ icon, title }: { icon: React.ReactNode; title: string }) {
  return (
    // A title that wraps (the longer bye reasons) must not squeeze the icon: it keeps its size and
    // sits on the first line.
    <div className="flex items-start gap-2 font-medium" data-testid="console-host-gate-status">
      <span className="mt-0.5 flex shrink-0">{icon}</span>
      <span>{title}</span>
    </div>
  );
}

function EnrollForm({ path, busy, onSubmit, takeLinkCode = true }: { path: Path; busy: boolean; onSubmit: (code: string, name?: string) => void; takeLinkCode?: boolean }) {
  // A code a scanned QR code brought in (`console-host-enrol-link.ts`), taken once: the form is the
  // first place it is shown, and the person still has to press Enrol.
  const [fromLink] = useState(() => { const c = takeLinkCode ? takeEnrolCode(path) : null; return c ? formatEnrollCode(c) : null; });
  const [code, setCode] = useState(fromLink ?? "");
  const [name, setName] = useState("");
  return (
    <form
      className="flex flex-col gap-2"
      onSubmit={(e) => { e.preventDefault(); onSubmit(code, name.trim() || undefined); }}
      data-testid="console-host-enroll-form"
    >
      <label className="flex flex-col gap-1">
        <span className="text-xs text-muted-foreground">One-time code ({path === "direct" ? "Tailscale" : "through PPM"})</span>
        <input
          value={code}
          onChange={(e) => setCode(e.target.value)}
          placeholder="XXXX-XXXX-XXXX"
          autoComplete="one-time-code"
          autoCapitalize="characters"
          spellCheck={false}
          className="rounded-md border border-border bg-background px-2 py-1.5 font-mono text-base tracking-wider md:text-sm"
          data-testid="console-host-enroll-code"
        />
        {fromLink && code === fromLink && (
          <span className="text-xs text-muted-foreground" data-testid="console-host-enroll-from-link">Filled in from the QR code. Enrol only if you scanned it yourself.</span>
        )}
      </label>
      <label className="flex flex-col gap-1">
        <span className="text-xs text-muted-foreground">Name for this device (optional)</span>
        <input
          value={name}
          onChange={(e) => setName(e.target.value.slice(0, 64))}
          placeholder="My phone"
          className="rounded-md border border-border bg-background px-2 py-1.5 text-base md:text-sm"
          data-testid="console-host-enroll-name"
        />
      </label>
      <Button type="submit" className={cn(TEXT_BUTTON, "self-start")} disabled={busy || code.trim().length < 12} data-testid="console-host-enroll-submit">
        <Fingerprint className="size-3.5" /> Enrol and scan
      </Button>
    </form>
  );
}
