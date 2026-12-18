/**
 * What the console host viewer shows before a session: connecting, the fingerprint scan, device
 * enrolment with a one-time code, a service whose key changed, and a closed connection.
 *
 * The scan button names the page this viewer is running inside, because a page that embeds the
 * viewer could try to talk someone into scanning for it; the name is the browser's own record of
 * the embedding origin, not anything a page can set.
 */
import { useState } from "react";
import { KeyRound, Loader2, Monitor, MonitorX, RotateCw, ShieldAlert, ShieldCheck as Fingerprint } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import type { TransportState } from "../transport/service-transport";
import type { Path, ReclaimOffer } from "../transport/sealed-channel-format";
import { takeEnrolCode } from "./console-host-enrol-link";
import { formatEnrollCode } from "../transport/enroll-code-format";
import { ConsoleHostTailscaleLink } from "./console-host-tailscale-link";
import { PASSKEY_FAILURE_TEXT, isPasskeyFailure, enrolmentSteps } from "./passkey-failure";

const BYE_TEXT: Record<string, string> = {
  closed: "The connection closed.",
  replaced: "Remote Desktop was opened on another device, which took over this session.",
  expired: "The session reached its eight-hour limit. Scan again to continue.",
  off: "The console host was turned off at the machine.",
  "service-stopping": "The console host is restarting. Try again in a moment.",
  protocol: "The connection broke off. Try again.",
  ...PASSKEY_FAILURE_TEXT,
  "locked-out": "Too many failed attempts on this path. It is locked for now; the other path still works.",
  busy: "The machine is busy with other connection attempts. Try again in a moment.",
  version: "This page is out of date. Reload the page.",
  timeout: "The connection took too long to sign in.",
  "relay-disabled": "Remote Desktop through PPM is turned off on this machine. Use Tailscale.",
  "wrong-user": "This PPM runs as a different user than the one signed in at the machine.",
  // The signed-in user's session is not on the machine's screen (disconnected, e.g. taken by an
  // RDP connection): nobody else is signed in, so "different user" would be wrong.
  "no-console-user": "Nobody is signed in at the machine's screen (a Remote Desktop/RDP connection may have taken the session). Sign in at the machine or over Tailscale.",
  "reclaim-failed": "The session could not be brought back to the machine's screen. It can be done once a minute and five times an hour: try again in a minute, or sign in at the machine or over Tailscale.",
};

/** What the closed screen says for `no-console-user`, by what the machine said this user has. */
const NO_CONSOLE_USER_TEXT: Record<ReclaimOffer, string> = {
  disconnected: "Your Windows session is signed in but not on the machine's screen: a Remote Desktop (RDP) connection took it and closed, or Switch user was used at the machine.",
  remote: "Your Windows session is not on the machine's screen: a Remote Desktop (RDP) connection is showing it right now.",
  none: "Nobody is signed in to Windows on this machine, so there is no session to bring back here.",
};

/** The closed screen's title: `no-console-user` worded by what this user could bring back. */
export function closedTitle(reason: string | null, offer: ReclaimOffer | null): string {
  if (reason === "no-console-user" && offer) return NO_CONSOLE_USER_TEXT[offer];
  return byeText(reason);
}

/** Whether the closed screen offers "Bring the session back to this screen". */
export function offersReclaim(path: Path, reason: string | null, offer: ReclaimOffer | null): boolean {
  return path === "relay" && reason === "no-console-user" && (offer === "disconnected" || offer === "remote");
}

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

/** A synced passkey can authenticate on a new browser with no locally stored pin. */
export function offersScanWithoutPin(path: Path): boolean {
  return path === "direct" || path === "relay" || path === "tunnel";
}

function hostLabel(origin: string): string {
  try { return new URL(origin).host; } catch { return origin; }
}

export interface ConsoleHostGateProps {
  state: TransportState;
  detail: string | null;
  path: Path;
  onScan: () => Promise<void>;
  /** The service lets this device in with no passkey (the Tailscale address, the owner's own device, both switches on). */
  deviceOffered?: boolean;
  /** Sign in as this Tailscale device: no scan. */
  onSignInAsDevice?: () => Promise<void>;
  onEnroll: (code: string, deviceName?: string) => Promise<void>;
  onReconnect: () => void;
  /** Offer the scan before enrolment when there is no pin: the viewer is inside another page. */
  preferScan?: boolean;
  /** The service's own page over Tailscale (`directOrigin`). On the relay's enrol and error screens
   *  it is shown with a QR code and Copy, so nobody has to remember it on a new device. */
  tailscaleOrigin?: string | null;
  /** With `no-console-user` (relay): what this user could bring back to the machine's screen. */
  reclaimOffer?: ReclaimOffer | null;
  /** The sign-in under way is to bring the session back. */
  reclaiming?: boolean;
  /** Bring the session back, after the person confirmed: call from the confirming tap. */
  onReclaim?: () => Promise<void>;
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

export function ConsoleHostGate({ state, detail, path, onScan, deviceOffered = false, onSignInAsDevice, onEnroll, onReconnect, preferScan, tailscaleOrigin, reclaimOffer = null, reclaiming = false, onReclaim }: ConsoleHostGateProps) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirmingReclaim, setConfirmingReclaim] = useState(false);
  const [showCode, setShowCode] = useState(false);
  const canReclaim = state === "closed" && !!onReclaim && offersReclaim(path, detail, reclaimOffer);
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
          <Status icon={<Fingerprint className="size-5" />} title={reclaiming ? "Waiting for your fingerprint, then bringing your session back to the machine's screen…" : "Waiting for your fingerprint or face…"} />
        )}
        {reclaiming && (state === "ready-to-scan" || state === "needs-enroll") && (
          <p className="text-muted-foreground" data-testid="console-host-reclaim-pending">
            Your session comes back to the machine's screen once you sign in here.
          </p>
        )}
        {deviceOffered && onSignInAsDevice && (state === "ready-to-scan" || state === "needs-enroll") && (
          <div className="flex flex-col gap-2" data-testid="console-host-device-signin">
            <Status icon={<Monitor className="size-5" />} title="Open admin screens from this Tailscale device" />
            <p className="text-muted-foreground">
              This machine lets your own Tailscale devices in without a passkey. Only a device signed in to your Tailscale account can use it.
            </p>
            <Button className={cn(TEXT_BUTTON, "self-start")} disabled={busy} onClick={() => void run(onSignInAsDevice)} data-testid="console-host-signin-device">
              <Monitor className="size-3.5" /> Open admin screens
            </Button>
          </div>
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
              <Status icon={<KeyRound className="size-5" />} title="Use a one-time code" />
              <p className="text-muted-foreground">
                {enrolmentSteps(path)}
              </p>
              <EnrollForm path={path} busy={busy} onSubmit={(code, name) => void run(() => onEnroll(code, name))} />
            </div>
          );
          const scan = (
            <div className="flex flex-col gap-1" key="scan">
              {preferScan && <Status icon={<Fingerprint className="size-5" />} title="Scan your fingerprint to open Remote Desktop" />}
              <p className="text-muted-foreground" data-testid="console-host-embedder-enrolled">
                Have a Remote Desktop passkey in 1Password, iCloud or another manager? Use it here, even on a new device.
                {" "}Opened inside <span className="font-medium text-foreground">{hostLabel(embeddingOrigin())}</span>.
              </p>
              <Button variant={preferScan ? "default" : "secondary"} className={cn(TEXT_BUTTON, "self-start")} disabled={busy} onClick={() => void run(onScan)} data-testid="console-host-scan-enrolled">
                <Fingerprint className="size-3.5" /> Scan fingerprint
              </Button>
            </div>
          );
          // Inside PPM's frame the browser may keep no storage at all (third-party storage blocked),
          // so a device enrolled before arrives here every time: the scan comes first.
          // A synced credential works even when this browser has never stored a pin.
          const sections = [scan, enrol];
          return (
            <div className="flex flex-col gap-3 [&>*+*]:border-t [&>*+*]:border-border [&>*+*]:pt-3">
              {sections}
            </div>
          );
        })()}
        {state === "closed" && (
          <>
            <Status icon={<MonitorX className="size-5" />} title={closedTitle(detail, reclaimOffer)} />
            {isPasskeyFailure(detail) && (
              <>
                <Button className={cn(TEXT_BUTTON, "self-start")} onClick={() => setShowCode(true)} data-testid="console-host-use-code">
                  <KeyRound className="size-3.5" /> Enrol this device
                </Button>
                {showCode && (
                  <>
                    <p className="text-muted-foreground" data-testid="console-host-code-steps">{enrolmentSteps(path)}</p>
                    <EnrollForm path={path} busy={busy} onSubmit={(code, name) => void run(() => onEnroll(code, name))} />
                  </>
                )}
              </>
            )}
            {detail === "no-console-user" && reclaimOffer === "none" && path === "relay" && (
              <ol className="list-decimal space-y-1 pl-5 text-muted-foreground" data-testid="console-host-no-session-steps">
                <li>Sign in to Windows: at the machine itself, or over Tailscale, where Remote Desktop shows the Windows sign-in screen.</li>
                <li>Then open Remote Desktop through PPM again.</li>
              </ol>
            )}
            {canReclaim && !confirmingReclaim && (
              <Button className={cn(TEXT_BUTTON, "self-start")} disabled={busy} onClick={() => { setError(null); setConfirmingReclaim(true); }} data-testid="console-host-reclaim">
                <Monitor className="size-3.5" /> Bring the session back to this screen
              </Button>
            )}
            {canReclaim && confirmingReclaim && (
              <div role="alertdialog" aria-labelledby="console-host-reclaim-title" aria-describedby="console-host-reclaim-body" className="flex flex-col gap-2 rounded-md border border-amber-500/50 bg-amber-500/10 p-3" data-testid="console-host-reclaim-confirm">
                <div id="console-host-reclaim-title" className="flex items-start gap-2 font-medium">
                  <ShieldAlert className="mt-0.5 size-4 shrink-0 text-amber-500" />
                  <span>Bring your session back to the machine's own screen?</span>
                </div>
                <div id="console-host-reclaim-body" className="flex flex-col gap-1 text-muted-foreground">
                  <p>This unlocks the real screen at the machine: your desktop shows on its monitor, and anyone in front of it can see it and use its keyboard and mouse.</p>
                  {reclaimOffer === "remote" && <p>The Remote Desktop (RDP) connection showing it now will be disconnected.</p>}
                  <p>The machine locks itself again once no Remote Desktop has been connected for 20 seconds: when you close it, or if the connection drops and does not come back.</p>
                  <p>You will scan your fingerprint next.</p>
                </div>
                <div className="flex flex-wrap gap-2">
                  <Button
                    className={cn(TEXT_BUTTON)}
                    disabled={busy}
                    onClick={() => void run(async () => { setConfirmingReclaim(false); await onReclaim!(); })}
                    data-testid="console-host-reclaim-yes"
                  >
                    <Fingerprint className="size-3.5" /> Unlock the screen and bring it back
                  </Button>
                  <Button variant="secondary" className={cn(TEXT_BUTTON)} disabled={busy} onClick={() => setConfirmingReclaim(false)} data-testid="console-host-reclaim-cancel">
                    Cancel
                  </Button>
                </div>
              </div>
            )}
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
        {(error || ((state === "ready-to-scan" || state === "needs-enroll") && detail)) && !confirmingReclaim && (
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
