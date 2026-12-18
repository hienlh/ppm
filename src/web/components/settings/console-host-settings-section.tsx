/**
 * Settings → Remote Desktop → the Console Host service: the part of Remote Desktop that also
 * reaches the sign-in, lock and UAC screens. PPM can only read its state and switch it off;
 * installing it, switching it back on and removing it need an administrator, so this pane shows
 * the commands to run rather than buttons that cannot work.
 *
 * Also shows how recent openings went, including how often the old path was still needed:
 * that count reaching zero is what tells us the old path can be removed.
 */
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { Check, Loader2, Monitor, Power } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api-client";
import { TEXT_BUTTON } from "@/lib/control-size";
import type { ConsoleHostOpenPath, ConsoleHostOverview } from "../../../shared/console-host";
import { RestartMachineDialog } from "../console-host/console-host-machine-dialogs";
import { RemoteDesktopAdminUnlockRow } from "./remote-desktop-admin-unlock-row";

const PATH_LABEL: Record<ConsoleHostOpenPath, string> = {
  direct: "Tailscale (in PPM)",
  "direct-window": "Tailscale (own window)",
  relay: "Through PPM",
  legacy: "Old Remote Desktop",
  blocked: "Could not open",
};

function serviceLabel(s: ConsoleHostOverview): { text: string; ok: boolean } {
  if (!s.supported) return { text: "Not available on this platform yet", ok: false };
  switch (s.service) {
    case "on": return { text: "Running", ok: true };
    case "off": return { text: "Installed, switched off", ok: false };
    // A switched-off service stops, so its pipe is gone and it reads the same as not installed.
    case "absent": return { text: "Not installed or switched off", ok: false };
    default: return { text: "Not answering", ok: false };
  }
}

function when(t: string | number): string {
  const d = new Date(t);
  return Number.isNaN(d.getTime()) ? String(t) : d.toLocaleString();
}

export function ConsoleHostSettingsSection() {
  const [status, setStatus] = useState<ConsoleHostOverview | null>(null);
  const [loadError, setLoadError] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [restartOpen, setRestartOpen] = useState(false);

  const load = useCallback(async () => {
    try {
      setStatus(await api.get<ConsoleHostOverview>("/api/console-host/status"));
      setLoadError(false);
    } catch {
      setLoadError(true);
    }
  }, []);

  useEffect(() => { void load(); }, [load]);

  const switchOff = async () => {
    setBusy(true);
    try {
      await api.post("/api/console-host/off");
      toast.success("The service is off", { description: "Remote Desktop uses the old path until an administrator switches it back on." });
    } catch (e) {
      toast.error("Could not switch the service off", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
      setConfirming(false);
      void load();
    }
  };

  if (!status) {
    return (
      <section className="space-y-1" data-testid="console-host-settings">
        <h3 className="text-sm font-medium">Sign-in and lock screen service</h3>
        <p className="text-xs text-muted-foreground">{loadError ? "Could not read the service's state." : "Reading the service's state…"}</p>
      </section>
    );
  }

  const label = serviceLabel(status);
  const c = status.paths.counts;
  const tailscale = c.direct + c["direct-window"];

  return (
    <section className="space-y-3" data-testid="console-host-settings">
      <div>
        <h3 className="text-sm font-medium">Sign-in and lock screen service</h3>
        <p className="text-xs text-muted-foreground leading-relaxed">
          A Windows service that lets Remote Desktop show and use the sign-in screen, the lock screen and
          administrator prompts. Remote Desktop itself opens at once with your own account's rights, from anywhere
          PPM is reachable. The admin screens (sign-in, lock, administrator prompts, Ctrl+Alt+Del) open through this
          service, from a device on your Tailscale.
        </p>
      </div>

      <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
        <div className="flex items-center gap-2 text-sm" data-testid="console-host-service-state">
          {label.ok ? <Check className="size-4 text-emerald-500" /> : <Monitor className="size-4 text-muted-foreground" />}
          <span>{label.text}</span>
          {(status.coreVersion || status.uiVersion) && (
            <span className="text-xs text-muted-foreground">
              core {status.coreVersion ?? "?"} · viewer {status.uiVersion ?? "?"}
            </span>
          )}
        </div>
        {status.service === "on" && (
          <div className="flex flex-wrap items-center gap-2 sm:ml-auto">
            {confirming ? (
              <>
                <span className="text-xs">Switch it off now?</span>
                <Button variant="destructive" className={TEXT_BUTTON} disabled={busy} onClick={() => void switchOff()}>
                  {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Power className="size-3.5" />}Switch off
                </Button>
                <Button variant="outline" className={TEXT_BUTTON} disabled={busy} onClick={() => setConfirming(false)}>
                  Cancel
                </Button>
              </>
            ) : (
              <>
                {/* Only while the service runs: it is what lets Remote Desktop reach the sign-in
                    screen after the restart, with PPM itself down until someone signs in. */}
                <Button variant="outline" className={TEXT_BUTTON} onClick={() => setRestartOpen(true)} data-testid="console-host-settings-restart">
                  <Power className="size-3.5" />Restart machine
                </Button>
                <Button variant="outline" className={TEXT_BUTTON} onClick={() => setConfirming(true)}>
                  <Power className="size-3.5" />Switch off
                </Button>
              </>
            )}
            <RestartMachineDialog open={restartOpen} onClose={() => setRestartOpen(false)} />
          </div>
        )}
      </div>

      {status.service === "error" && status.error && <p className="text-xs text-destructive">{status.error}</p>}

      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1 text-xs" data-testid="console-host-facts">
        {status.relayEnabled !== undefined && (
          <>
            <dt className="text-muted-foreground">Through PPM</dt>
            <dd>{status.relayEnabled ? "Allowed" : "Switched off at install"}</dd>
          </>
        )}
        {status.mode && (
          <>
            <dt className="text-muted-foreground">Mode</dt>
            <dd>{status.mode === "test" ? `Test${status.expiresAt ? `, stops working ${when(status.expiresAt)}` : ""}` : "Permanent"}</dd>
          </>
        )}
        {status.directOrigin && (
          <>
            <dt className="text-muted-foreground">Tailscale page</dt>
            <dd className="break-all">{status.directOrigin}{status.directListening === false ? " (not listening)" : ""}</dd>
          </>
        )}
        {status.session && (
          <>
            <dt className="text-muted-foreground">Session now</dt>
            <dd>{status.session.path === "direct" ? "Tailscale" : "Through PPM"}, since {when(status.session.since)}</dd>
          </>
        )}
        {status.tunnel && (
          <>
            <dt className="text-muted-foreground">Own address</dt>
            <dd className="break-all" data-testid="console-host-tunnel">
              https://{status.tunnel.hostname} · {status.tunnel.rights === "full" ? "full rights" : "your account's rights"}
            </dd>
          </>
        )}
        {(status.lockout?.direct || status.lockout?.relay || status.lockout?.tunnel) && (
          <>
            <dt className="text-muted-foreground">Locked out</dt>
            <dd className="text-destructive">
              {[status.lockout.direct && "Tailscale", status.lockout.relay && "through PPM", status.lockout.tunnel && "own address"].filter(Boolean).join(" and ")} after too many failed attempts
            </dd>
          </>
        )}
        {status.paths.last && (
          <>
            <dt className="text-muted-foreground">Last opened</dt>
            <dd>{when(status.paths.last.at)} · {PATH_LABEL[status.paths.last.path]}</dd>
          </>
        )}
        <dt className="text-muted-foreground">Openings</dt>
        <dd>Tailscale {tailscale} · through PPM {c.relay} · old path {c.legacy}{c.blocked ? ` · could not open ${c.blocked}` : ""}</dd>
        <dt className="text-muted-foreground">Old path needed</dt>
        <dd data-testid="console-host-fallbacks">{status.paths.fallbacks} time{status.paths.fallbacks === 1 ? "" : "s"}</dd>
      </dl>

      {status.service === "on" && status.adminUnlock && (
        <RemoteDesktopAdminUnlockRow state={status.adminUnlock} onChanged={() => void load()} />
      )}

      {status.supported && (
        <div className="rounded-md bg-muted px-4 py-3 text-xs leading-relaxed">
          Installing, switching back on and removing need an administrator. Run these in PowerShell opened
          as administrator, from the Console Host folder:
          <ul className="mt-1 list-disc space-y-0.5 pl-5">
            <li>Install or switch back on: <code className="whitespace-nowrap">.\install.ps1</code> (add <code className="whitespace-nowrap">-Relay off</code> to allow Tailscale only)</li>
            <li>Remove: <code className="whitespace-nowrap">.\uninstall.ps1</code></li>
          </ul>
        </div>
      )}
    </section>
  );
}
