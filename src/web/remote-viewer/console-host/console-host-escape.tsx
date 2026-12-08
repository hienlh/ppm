/**
 * What a capped session (the machine's own Cloudflare name with ordinary rights)
 * shows when the service refuses something only the machine's full rights can do: why, and a way
 * there that actually works. Every action is a real link; nothing here is offered that does not
 * exist yet.
 *
 * `escapeActions` is the one place the ways out are decided. Today they are the machine's own
 * page over Tailscale (when the page around the viewer knows its address) and getting Tailscale.
 * Another way to reach the machine with full rights would be added there as another route.
 */
import { useState } from "react";
import { ArrowUpRight, Check, Copy, Download, ShieldAlert, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import type { Path, SurfaceKind } from "../transport/sealed-channel-format";
import { TAILSCALE_DOWNLOAD_URL, copyText, directPageUrl } from "./console-host-add-device";

/** Where a person can go to do what this session may not. Filled from what the page around the
 *  viewer knows (PPM's status of the console host); absent fields offer nothing. */
export interface ConsoleHostEscapeRoutes {
  /** The machine's own page over Tailscale, `https://<name>.<tailnet>.ts.net:8444`. */
  directOrigin?: string | null;
}

/** What was refused, which decides the wording. */
export type EscapeReasonKind = "admin" | "uac" | "locked" | "secure" | "sas" | "privacy" | "full-rights";

export interface EscapeReason {
  kind: EscapeReasonKind;
  /** When the reason was raised; a new one replaces the panel's content. */
  at: number;
}

export { TAILSCALE_DOWNLOAD_URL, directPageUrl };

/** The reason for a refusal on `surface`, given the action that was refused, if known. */
export function escapeReasonFor(surface: SurfaceKind, action?: "sas" | "privacy" | null): EscapeReasonKind {
  if (action === "sas") return "sas";
  if (action === "privacy") return "privacy";
  switch (surface) {
    case "elevated": return "admin";
    case "uac": return "uac";
    case "lock": case "login": return "locked";
    case "secure": return "secure";
    case "cad": return "sas";
    default: return "full-rights";
  }
}

export interface EscapeAction {
  id: string;
  label: string;
  href: string;
  primary: boolean;
}

export function escapeActions(routes: ConsoleHostEscapeRoutes | undefined): EscapeAction[] {
  const out: EscapeAction[] = [];
  const direct = directPageUrl(routes?.directOrigin);
  if (direct) out.push({ id: "open-tailscale", label: "Open over Tailscale", href: direct, primary: true });
  out.push({ id: "get-tailscale", label: "Get Tailscale", href: TAILSCALE_DOWNLOAD_URL, primary: !direct });
  return out;
}

const TITLE: Record<EscapeReasonKind, string> = {
  admin: "An administrator window is in front",
  uac: "An administrator prompt (UAC) is waiting",
  locked: "The machine is locked or signed out",
  secure: "The Ctrl+Alt+Del screen is open",
  sas: "Ctrl+Alt+Del needs the machine's full rights",
  privacy: "Privacy mode needs the machine's full rights",
  "full-rights": "This needs the machine's full rights",
};

export function escapeText(kind: EscapeReasonKind, path: Path): { title: string; body: string; extra: string | null } {
  const via = path === "tunnel" ? "Through this address" : "Through PPM";
  const watchOnly = kind === "admin" || kind === "uac" || kind === "locked" || kind === "secure";
  const body = watchOnly
    ? `${via} you can watch this screen but not use it. Remote Desktop over Tailscale can.`
    : `${via} Remote Desktop acts with your own rights. Remote Desktop over Tailscale has the machine's.`;
  // What else gets past it: an admin window can be closed, a UAC prompt only answered, and the
  // lock, sign-in and Ctrl+Alt+Del screens only got past.
  const extra = kind === "admin" ? "Or close the admin window"
    : kind === "uac" ? "Answer it over Tailscale or at the machine"
    : kind === "locked" || kind === "secure" ? "Unlock or sign in over Tailscale"
    : null;
  return { title: TITLE[kind], body, extra };
}

export interface ConsoleHostEscapeProps {
  reason: EscapeReason;
  path: Path;
  routes?: ConsoleHostEscapeRoutes;
  onClose: () => void;
  compact?: boolean;
}

export function ConsoleHostEscape({ reason, path, routes, onClose, compact }: ConsoleHostEscapeProps) {
  const text = escapeText(reason.kind, path);
  const actions = escapeActions(routes);
  const direct = directPageUrl(routes?.directOrigin);
  const [copied, setCopied] = useState<"yes" | "no" | null>(null);
  return (
    <div
      className={cn(
        // Centred like the other console host panels: on a phone the bottom bar would cover it.
        "pointer-events-auto absolute inset-x-2 top-1/2 z-50 mx-auto max-w-sm -translate-y-1/2 rounded-xl border border-border bg-panel p-3 text-sm text-text shadow-lg",
        compact && "text-[13px]",
      )}
      role="dialog"
      aria-label={text.title}
      data-testid="console-host-escape"
      data-reason={reason.kind}
    >
      <div className="flex items-start gap-2">
        <ShieldAlert className="mt-0.5 size-4 shrink-0 text-amber-500" />
        <div className="min-w-0 flex-1">
          <p className="font-medium" data-testid="console-host-escape-title">{text.title}</p>
          <p className="mt-0.5 text-xs text-text-2">{text.body}</p>
          {text.extra && <p className="mt-1 text-xs text-text-2" data-testid="console-host-escape-extra">{text.extra}</p>}
        </div>
        <button type="button" onClick={onClose} aria-label="Close" data-testid="console-host-escape-close" className="flex size-6 shrink-0 items-center justify-center rounded text-text-3 hover:bg-panel-2 max-md:size-[22px]">
          <X className="size-3.5" />
        </button>
      </div>
      {direct && (
        // The address itself, so it can be typed or pasted on another device that has Tailscale.
        <p className="mt-2 select-all break-all font-mono text-xs text-text-2" data-testid="console-host-escape-url">{direct}</p>
      )}
      {copied === "no" && <p className="mt-1 text-xs text-text-2">This browser would not copy it. Press and hold the address to copy it.</p>}
      <div className="mt-3 flex flex-wrap justify-end gap-1.5">
        {direct && (
          <Button
            variant="secondary"
            className={TEXT_BUTTON}
            onClick={() => void copyText(direct).then((ok) => setCopied(ok ? "yes" : "no"))}
            data-testid="console-host-escape-copy"
            data-copied={copied ?? undefined}
          >
            {copied === "yes" ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
            {copied === "yes" ? "Copied" : "Copy link"}
          </Button>
        )}
        {actions.map((a) => (
          <Button key={a.id} asChild variant={a.primary ? "default" : "secondary"} className={TEXT_BUTTON}>
            <a href={a.href} target="_blank" rel="noopener noreferrer" data-testid={`console-host-escape-${a.id}`}>
              {a.id === "get-tailscale" ? <Download className="size-3.5" /> : <ArrowUpRight className="size-3.5" />}
              {a.label}
            </a>
          </Button>
        ))}
      </div>
    </div>
  );
}
