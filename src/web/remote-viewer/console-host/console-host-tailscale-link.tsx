/**
 * The machine's own page over Tailscale (`https://<name>.<tailnet>.ts.net:8444`), shown wherever the
 * relay turns someone away or asks them to enrol: the address in full, a QR code of it, Copy and
 * Open, and the one thing the device needs first (the Tailscale app, signed in to the owner's
 * account). The page there enrols passkeys and reaches every screen, so it is the way in nobody
 * should have to remember.
 *
 * The address is the service's own report (`directOrigin` in PPM's status of the console host);
 * the card shows nothing when there is none.
 */
import { useState } from "react";
import { QRCodeSVG } from "qrcode.react";
import { ArrowUpRight, Check, Copy, Download } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { TAILSCALE_DOWNLOAD_URL, copyText, directPageUrl } from "./console-host-add-device";

export interface ConsoleHostTailscaleLinkProps {
  /** The service's `directOrigin`; nothing is shown without one. */
  origin: string | null | undefined;
  /** The heading; the default suits a screen that offers it as the other way in. */
  title?: string;
  /** Draw its own box (on a plain or dark page); off inside a panel that already has one. */
  framed?: boolean;
  /** Smaller QR code, for a phone's panel. */
  compact?: boolean;
  className?: string;
}

export function ConsoleHostTailscaleLink({ origin, title = "Or open it over Tailscale", framed = true, compact, className }: ConsoleHostTailscaleLinkProps) {
  const [copied, setCopied] = useState<"yes" | "no" | null>(null);
  const url = directPageUrl(origin);
  if (!url) return null;
  return (
    <div
      className={cn(
        "flex flex-col gap-2 text-left text-sm",
        framed && "rounded-xl border border-border bg-panel p-3 text-text",
        className,
      )}
      data-testid="console-host-tailscale-link"
    >
      <div>
        <p className="font-medium">{title}</p>
        <p className="mt-0.5 text-xs text-text-2">
          The machine&apos;s own page: it enrols this device&apos;s fingerprint and reaches every screen. The device needs the
          Tailscale app, signed in to your Tailscale account.
        </p>
      </div>
      <div className="flex items-start gap-3">
        {/* White behind the code whatever the theme: a phone camera reads dark on light. */}
        <div className="shrink-0 rounded-md bg-white p-1.5" data-testid="console-host-tailscale-qr" aria-hidden="true">
          <QRCodeSVG value={url} size={compact ? 76 : 96} bgColor="#ffffff" fgColor="#000000" level="L" style={{ display: "block" }} />
        </div>
        <div className="flex min-w-0 flex-1 flex-col gap-1.5">
          <p className="select-all break-all font-mono text-xs" data-testid="console-host-tailscale-url">{url}</p>
          <div className="flex flex-wrap gap-1.5">
            <Button
              variant="secondary"
              className={TEXT_BUTTON}
              onClick={() => void copyText(url).then((ok) => setCopied(ok ? "yes" : "no"))}
              data-testid="console-host-tailscale-copy"
              data-copied={copied ?? undefined}
            >
              {copied === "yes" ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
              {copied === "yes" ? "Copied" : "Copy link"}
            </Button>
            <Button asChild variant="secondary" className={TEXT_BUTTON}>
              <a href={url} target="_blank" rel="noopener noreferrer" data-testid="console-host-tailscale-open">
                <ArrowUpRight className="size-3.5" /> Open
              </a>
            </Button>
          </div>
          {copied === "no" && <p className="text-xs text-text-2">This browser would not copy it. Press and hold the address to copy it.</p>}
        </div>
      </div>
      <p className="text-xs text-text-2">
        No Tailscale on this device?{" "}
        <a href={TAILSCALE_DOWNLOAD_URL} target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-0.5 font-medium text-primary underline-offset-2 hover:underline" data-testid="console-host-tailscale-get">
          <Download className="size-3" />Get Tailscale
        </a>
        , sign in with the same account, then open the address.
      </p>
    </div>
  );
}
