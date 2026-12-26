/**
 * Settings → Storage → a folder PPM prunes by days and a size (card files, file-review copies):
 * what it takes against its size limit, how far back it reaches, and the two limits its prune
 * applies. The inputs mirror the Session trace block on purpose, so the forms read as one design.
 */
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Loader2 } from "@/lib/icons";
import { checkRetentionLimits, retentionUsage, type RetentionRules } from "@/lib/storage-settings-view";
import { cn } from "@/lib/utils";
import type { RetentionLimitsInput, StorageRetentionFolder } from "../../../shared/storage-settings";

interface Props<T extends StorageRetentionFolder> {
  folder: T;
  /** What the count line calls the folder's items, e.g. "3,812 files". */
  countLabel: string;
  rules: RetentionRules;
  /** What the "oldest" line says it is, e.g. "Oldest file" or "Longest idle". */
  oldestLabel: string;
  /** Said under the fields while nothing is wrong. */
  hint: string;
  /** Names the folder in the aria label and the toasts. */
  name: string;
  save: (limits: Required<RetentionLimitsInput>) => Promise<T>;
  onSaved: (next: T) => void;
}

const text = (n: number | null) => (n === null ? "" : String(n));

export function StorageRetentionBlock<T extends StorageRetentionFolder>({
  folder, countLabel, rules, oldestLabel, hint, name, save, onSaved,
}: Props<T>) {
  const [days, setDays] = useState(text(folder.retention_days));
  const [sizeMb, setSizeMb] = useState(text(folder.max_size_mb));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // A refreshed overview (after a save, or a reload) resets the fields to what the server holds.
  useEffect(() => {
    setDays(text(folder.retention_days));
    setSizeMb(text(folder.max_size_mb));
  }, [folder.retention_days, folder.max_size_mb]);

  const usage = retentionUsage(folder.sizeBytes, folder.max_size_mb);
  const dirty = days !== text(folder.retention_days) || sizeMb !== text(folder.max_size_mb);

  async function submit() {
    const check = checkRetentionLimits(days, sizeMb, rules);
    if (!check.ok) {
      setError(check.error);
      return;
    }
    setError(null);
    setSaving(true);
    try {
      onSaved(await save(check.value));
      toast.success(`${name} limits updated`);
    } catch (e) {
      // A 400 carries the route's own explanation; show it where the fields are.
      const message = (e as Error).message;
      setError(message);
      toast.error("Could not save", { description: message });
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="space-y-3">
      <div className="space-y-1.5">
        <div className="flex items-baseline justify-between gap-2 text-xs">
          <span className="font-medium">{usage.label}</span>
          <span className="text-muted-foreground">{countLabel}</span>
        </div>
        {usage.fraction !== null && (
          <div
            className="h-1.5 overflow-hidden rounded-full bg-border"
            role="meter"
            aria-label={`${name} size`}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={Math.round(usage.fraction * 100)}
          >
            <div
              className={cn("h-full rounded-full", usage.over ? "bg-destructive" : "bg-primary")}
              style={{ width: `${usage.fraction * 100}%` }}
            />
          </div>
        )}
        <p className="text-[11px] text-muted-foreground">
          {folder.oldestTs === null
            ? "Nothing kept yet"
            : `${oldestLabel}: ${new Date(folder.oldestTs).toLocaleDateString(undefined, { dateStyle: "medium" })}`}
        </p>
        <p className="break-all text-[11px] text-muted-foreground">{folder.path}</p>
      </div>

      <div className="grid grid-cols-2 gap-3">
        <label className="space-y-1">
          <span className="text-xs font-medium">Keep for (days)</span>
          <Input
            type="number"
            inputMode="numeric"
            min={rules.minDays}
            value={days}
            onChange={(e) => { setDays(e.target.value); setError(null); }}
            className="h-8 text-xs pointer-coarse:h-11"
          />
        </label>
        <label className="space-y-1">
          <span className="text-xs font-medium">Max size (MB){rules.sizeOptional ? " — optional" : ""}</span>
          <Input
            type="number"
            inputMode="numeric"
            min={rules.minSizeMb}
            placeholder={rules.sizeOptional ? "No limit" : undefined}
            value={sizeMb}
            onChange={(e) => { setSizeMb(e.target.value); setError(null); }}
            className="h-8 text-xs pointer-coarse:h-11"
          />
        </label>
      </div>

      <div className="flex items-center justify-between gap-2">
        <span className={cn("text-[11px]", error ? "text-destructive" : "text-muted-foreground")} role={error ? "alert" : undefined}>
          {error ?? hint}
        </span>
        <Button
          size="sm"
          className="h-8 shrink-0 text-xs pointer-coarse:h-11 pointer-coarse:min-w-11"
          disabled={!dirty || saving}
          onClick={submit}
        >
          {saving ? <Loader2 className="size-3.5 animate-spin" /> : "Save"}
        </Button>
      </div>
    </div>
  );
}
