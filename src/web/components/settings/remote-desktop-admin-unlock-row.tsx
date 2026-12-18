/**
 * Settings → Remote Desktop → "Admin screens": how the sign-in, lock and administrator screens open.
 * - Passkey (the default on every install): a passkey scan opens them.
 * - This Tailscale account's devices: no passkey for the owner's own devices.
 *
 * The service keeps the answer (`PUT /api/console-host/admin-unlock`); PPM keeps no copy. The second choice only
 * exists inside the ceiling an administrator allowed on the machine, so it is disabled, with the command to run
 * there, while the ceiling is "passkey". Choosing it lowers protection, so it asks first (inline, so it is a
 * bottom-of-screen tap on a phone, not a dialog); going back to a passkey needs no question.
 * Not shown for a service older than the setting (`adminUnlock` absent): it offers passkeys only.
 */
import { useState } from "react";
import { toast } from "sonner";
import { KeyRound, Loader2, Monitor } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { api } from "@/lib/api-client";
import { TEXT_BUTTON } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { ADMIN_UNLOCK_ELEVATED_COMMAND, type AdminUnlockMode, type AdminUnlockState } from "../../../shared/console-host";

const CHOICES: { mode: AdminUnlockMode; label: string; icon: typeof KeyRound }[] = [
  { mode: "passkey", label: "Passkey", icon: KeyRound },
  { mode: "tailscale-device", label: "This Tailscale account's devices", icon: Monitor },
];

export function adminUnlockSummary(s: AdminUnlockState): string {
  if (s.effective === "tailscale-device") return "Your own Tailscale devices open admin screens without a passkey.";
  if (s.ceiling !== "tailscale-device") return "A passkey scan opens admin screens.";
  return "A passkey scan opens admin screens. An administrator allowed Tailscale devices; this is off.";
}

export function RemoteDesktopAdminUnlockRow({ state, onChanged }: { state: AdminUnlockState; onChanged: () => void }) {
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const allowed = state.ceiling === "tailscale-device";

  const save = async (mode: AdminUnlockMode) => {
    setBusy(true);
    try {
      await api.put("/api/console-host/admin-unlock", { mode });
      toast.success(mode === "tailscale-device" ? "Your own Tailscale devices open admin screens without a passkey" : "Admin screens need a passkey again");
    } catch (e) {
      toast.error("Could not change it", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
      setConfirming(false);
      onChanged();
    }
  };

  return (
    <div className="space-y-2" data-testid="admin-unlock-row" data-effective={state.effective} data-ceiling={state.ceiling}>
      <div>
        <h4 className="text-sm font-medium">Admin screens</h4>
        <p className="text-xs leading-relaxed text-muted-foreground">
          The sign-in and lock screens, administrator prompts and Ctrl+Alt+Del, over Tailscale. Ordinary Remote
          Desktop needs none of this.
        </p>
      </div>
      <div role="radiogroup" aria-label="How admin screens open" className="flex flex-wrap gap-2">
        {CHOICES.map(({ mode, label, icon: Icon }) => {
          const selected = state.preference === mode;
          const disabled = busy || (mode === "tailscale-device" && !allowed);
          return (
            <Button
              key={mode}
              type="button"
              role="radio"
              aria-checked={selected}
              variant={selected ? "default" : "outline"}
              className={cn(TEXT_BUTTON, disabled && "opacity-60")}
              disabled={disabled}
              data-testid={`admin-unlock-${mode}`}
              onClick={() => {
                if (selected) return;
                if (mode === "tailscale-device") setConfirming(true);
                else void save(mode);
              }}
            >
              <Icon className="size-3.5" />{label}
            </Button>
          );
        })}
      </div>
      <p className="text-xs text-muted-foreground" data-testid="admin-unlock-summary">{adminUnlockSummary(state)}</p>
      {!allowed && (
        <p className="rounded-md bg-muted px-3 py-2 text-xs leading-relaxed" data-testid="admin-unlock-needs-admin">
          Your own Tailscale devices can only be let in once an administrator allows it on this machine. In PowerShell
          opened as administrator, from the Console Host folder, run{" "}
          <code className="whitespace-nowrap">.\{ADMIN_UNLOCK_ELEVATED_COMMAND}</code>.
        </p>
      )}
      {confirming && (
        <div role="alertdialog" aria-label="Let your own Tailscale devices in without a passkey" className="space-y-2 rounded-md border border-amber-500/50 bg-amber-500/10 p-3 text-xs leading-relaxed" data-testid="admin-unlock-confirm">
          <p>
            Any device on your own Tailscale account could then open the sign-in, lock and administrator screens of this
            machine without a passkey. A stolen unlocked phone or a taken-over Tailscale login would be enough. Keep
            Tailscale device approval and key expiry on.
          </p>
          <div className="flex flex-wrap gap-2">
            <Button className={TEXT_BUTTON} disabled={busy} onClick={() => void save("tailscale-device")} data-testid="admin-unlock-confirm-yes">
              {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Monitor className="size-3.5" />}Skip the passkey on my devices
            </Button>
            <Button variant="outline" className={TEXT_BUTTON} disabled={busy} onClick={() => setConfirming(false)} data-testid="admin-unlock-confirm-no">
              Cancel
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
