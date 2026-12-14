import { useState } from "react";
import { Plus, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { ICON_CONTROL_SIZE, TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import type { MachineGuardSettings } from "@/lib/api-settings";

/** Most entries the allow list holds, and their length (`machine_guard` in ppm-server). */
export const MACHINE_GUARD_ALLOW_MAX_ITEMS = 50;
export const MACHINE_GUARD_ALLOW_MAX_LENGTH = 300;

/** The guard's settings with the server's defaults filled in: the database rule on, the build rule off. */
export function machineGuardSettings(raw: MachineGuardSettings | undefined) {
  return {
    noNativeRustBuild: raw?.no_native_rust_build === true,
    blockPpmDb: raw?.block_ppm_db !== false,
    allow: (raw?.allow ?? []).map((a) => a.trim()).filter(Boolean),
  };
}

/** A new allow entry as the list would store it, or why it cannot be added. */
export function allowEntryProblem(entry: string, current: string[]): string | null {
  const text = entry.trim();
  if (!text) return "Type the text a command contains.";
  if (text.length > MACHINE_GUARD_ALLOW_MAX_LENGTH) return `At most ${MACHINE_GUARD_ALLOW_MAX_LENGTH} characters.`;
  if (current.includes(text)) return "Already in the list.";
  if (current.length >= MACHINE_GUARD_ALLOW_MAX_ITEMS) return `The list holds at most ${MACHINE_GUARD_ALLOW_MAX_ITEMS} entries.`;
  return null;
}

/**
 * Settings → AI Provider: the machine guard (`ai.machine_guard`), the commands PPM refuses for every chat on this
 * machine. Each PPM keeps its own settings, so a switch here is this machine's only. Changes made here are the user's
 * own; the PPM Assistant asks with a card for every change to them.
 */
export function MachineGuardSettingsFields({
  settings, disabled, compact, labelSize, fieldGap, onSave,
}: {
  settings: MachineGuardSettings | undefined;
  disabled?: boolean;
  compact?: boolean;
  labelSize: string;
  fieldGap: string;
  onSave: (patch: MachineGuardSettings) => void;
}) {
  const current = machineGuardSettings(settings);
  const [draft, setDraft] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const note = `${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`;

  const add = () => {
    const why = allowEntryProblem(draft, current.allow);
    setProblem(why);
    if (why) return;
    onSave({ allow: [...current.allow, draft.trim()] });
    setDraft("");
  };

  const row = (id: string, label: string, description: string, checked: boolean, save: (on: boolean) => void) => (
    <div className="flex items-start justify-between gap-3 rounded-md border border-border p-3">
      <div className={fieldGap}>
        <Label htmlFor={id} className={compact ? labelSize : undefined}>{label}</Label>
        <p id={`${id}-description`} className={note}>{description}</p>
      </div>
      <Switch id={id} aria-describedby={`${id}-description`} checked={checked} disabled={disabled} onCheckedChange={save} />
    </div>
  );

  return (
    <div className={fieldGap} data-testid="machine-guard-settings">
      <p className={`${compact ? labelSize : "text-sm"} font-medium`}>Machine guard</p>
      <p className={note}>
        Commands PPM refuses for every chat on this machine, before they run, in every permission mode. The chat is told
        why and what to do instead. These switches are this machine&apos;s only.
      </p>
      {row(
        "ai-guard-rust-build",
        "Refuse native ppm-server builds",
        "cargo build, check, test, clippy and run of ppm-server are refused: on a machine that cannot spare the ~14 GB a build takes, chats build on another machine instead.",
        current.noNativeRustBuild,
        (on) => onSave({ no_native_rust_build: on }),
      )}
      {row(
        "ai-guard-ppm-db",
        "Refuse opening PPM's live database",
        "Commands and file tools that open ppm.db, ppm-rs.db or PPM's backups are refused. The ppm command, listing a folder and scratch copies still work.",
        current.blockPpmDb,
        (on) => onSave({ block_ppm_db: on }),
      )}
      <div className={`${fieldGap} rounded-md border border-border p-3`}>
        <Label htmlFor="ai-guard-allow" className={compact ? labelSize : undefined}>Let these through</Label>
        <p id="ai-guard-allow-description" className={note}>
          A command that contains one of these texts is never refused (only that command, not the rest of its line).
        </p>
        {current.allow.length > 0 && (
          <ul className="flex flex-col gap-1" aria-label="Commands let through">
            {current.allow.map((entry) => (
              <li key={entry} className="flex items-center gap-2 rounded bg-muted/50 px-2 py-0.5">
                <code className="min-w-0 flex-1 break-all text-[11px]">{entry}</code>
                <Button
                  type="button"
                  variant="ghost"
                  className={`${ICON_CONTROL_SIZE} p-0`}
                  disabled={disabled}
                  aria-label={`Remove ${entry}`}
                  onClick={() => onSave({ allow: current.allow.filter((a) => a !== entry) })}
                >
                  <X className="size-3.5" />
                </Button>
              </li>
            ))}
          </ul>
        )}
        <div className="flex items-center gap-2">
          <Input
            id="ai-guard-allow"
            value={draft}
            maxLength={MACHINE_GUARD_ALLOW_MAX_LENGTH}
            placeholder="Text a command contains, e.g. cargo check --offline"
            aria-describedby="ai-guard-allow-description"
            aria-invalid={problem ? true : undefined}
            className={`${TEXT_CONTROL_HEIGHT} text-[12px] md:text-[12px]`}
            disabled={disabled}
            onChange={(e) => { setDraft(e.target.value); setProblem(null); }}
            onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); add(); } }}
          />
          <Button type="button" variant="outline" className={TEXT_BUTTON} disabled={disabled || !draft.trim()} onClick={add}>
            <Plus className="size-3.5" />Add
          </Button>
        </div>
        {problem && <p role="alert" className={`${note} text-destructive`}>{problem}</p>}
      </div>
    </div>
  );
}
