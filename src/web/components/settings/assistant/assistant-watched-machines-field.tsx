/**
 * Settings → PPM Assistant → Machines: which Tailscale machines the Assistant's live state shows
 * online or offline on every turn (`assistant.watched_machines`). Comma-separated names, saved when
 * the field is left or Enter is pressed; a name the server refuses puts the saved list back.
 */
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { Monitor } from "@/lib/icons";
import { Input } from "@/components/ui/input";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { patchAssistantSettings } from "@/lib/assistant-settings-api";
import { parseWatchedMachines, watchedMachinesText } from "@/lib/assistant-watched-machines";
import { SettingLine, SettingsCard } from "./assistant-settings-card";

export const WATCHED_MACHINES_LABEL = "Watched machines";
export const WATCHED_MACHINES_HINT = "Tailscale names (host or MagicDNS), comma-separated, up to 8. The Assistant sees each one online or offline on every turn, and hears when one is back after being offline. Only these machines are read.";

export function AssistantWatchedMachinesField({ saved, onSaved }: { saved: string[] | undefined; onSaved: (names: string[] | undefined) => void }) {
  const [text, setText] = useState(watchedMachinesText(saved));
  const [saving, setSaving] = useState(false);
  useEffect(() => setText(watchedMachinesText(saved)), [saved]);

  const commit = async () => {
    const parsed = parseWatchedMachines(text);
    if (!parsed.ok) {
      toast.error("Could not save", { description: parsed.error });
      setText(watchedMachinesText(saved));
      return;
    }
    if (parsed.names.join("\n") === (saved ?? []).join("\n")) {
      setText(watchedMachinesText(saved));
      return;
    }
    setSaving(true);
    try {
      const res = await patchAssistantSettings({ watched_machines: parsed.names });
      onSaved(res.settings.watched_machines);
    } catch (e) {
      toast.error("Could not save", { description: e instanceof Error ? e.message : String(e) });
      setText(watchedMachinesText(saved));
    } finally {
      setSaving(false);
    }
  };

  return (
    <SettingsCard icon={Monitor} title="Machines">
      <SettingLine label={WATCHED_MACHINES_LABEL} note={WATCHED_MACHINES_HINT}>
        <Input
          aria-label={WATCHED_MACHINES_LABEL}
          value={text}
          placeholder="e.g. my-macbook, nas"
          disabled={saving}
          onChange={(e) => setText(e.target.value)}
          onBlur={() => void commit()}
          onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }}
          className={`${TEXT_CONTROL_HEIGHT} w-64 max-w-full min-w-0 px-2 text-xs`}
          data-watched-machines=""
        />
      </SettingLine>
    </SettingsCard>
  );
}
