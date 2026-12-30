import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

interface Props {
  /** The stored choice; unset is PPM's default. */
  version?: string | null;
  compact?: boolean;
  saving: boolean;
  onSave: (version: string | null) => void;
}

/** Which Codex CLI new chats run. */
export function CodexCliSettings({ version, compact, saving, onSave }: Props) {
  const value = version ?? "default";
  return (
    <div className={compact ? "space-y-1" : "space-y-1.5"} data-settings-field="ai.codex_cli_version">
      <Label htmlFor="ai-codex-cli" className={compact ? "text-[11px]" : undefined}>Codex CLI</Label>
      <Select value={value} disabled={saving} onValueChange={(v) => onSave(v === "default" ? null : v)}>
        <SelectTrigger id="ai-codex-cli" className={`w-full ${compact ? "h-7 text-[11px]" : ""}`}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value="default">PPM-managed (default)</SelectItem>
          <SelectItem value="path">codex on this server's PATH</SelectItem>
          {value !== "default" && value !== "path" && <SelectItem value={value}>PPM-managed {value} (pinned)</SelectItem>}
        </SelectContent>
      </Select>
      <p className={`${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`}>
        By default PPM installs its own Codex with npm, and uses the codex on PATH when npm is missing.
      </p>
    </div>
  );
}
