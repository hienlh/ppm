/**
 * Set an account's usage caps: the share of each quota window PPM may spend on it.
 *
 * Meant for accounts borrowed from someone else. At a cap PPM gives the account no new turns,
 * and a chat already on it moves to another account at its next message; a turn that is
 * running finishes. Bottom sheet below `md`, centred dialog above, Save at the bottom.
 */

import { useState } from "react";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Loader2 } from "@/lib/icons";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { TEXT_BUTTON } from "@/lib/control-size";
import {
  CAP_PRESETS, CAP_WINDOW_LABEL, capInputError, capOf, type CapWindow, type UsageCaps,
} from "../../../../shared/account-usage-caps";

export function AccountUsageCapsDialog({ accountName, caps, windows, onSave, onCancel }: {
  accountName: string;
  caps?: UsageCaps | null;
  /** The windows this account has, in display order. */
  windows: CapWindow[];
  /** Sends only the windows shown. Rejects with the server's message, which stays on screen. */
  onSave: (caps: Record<CapWindow, number>) => Promise<void>;
  onCancel: () => void;
}) {
  const isMobile = useIsMobile();
  const [values, setValues] = useState<Record<string, string>>(
    () => Object.fromEntries(windows.map((w) => [w, String(capOf(caps, w))])),
  );
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const errors = Object.fromEntries(windows.map((w) => [w, capInputError(values[w] ?? "")]));
  const valid = windows.every((w) => !errors[w]);

  const save = async () => {
    if (!valid || saving) return;
    setSaving(true);
    setError(null);
    try {
      await onSave(Object.fromEntries(windows.map((w) => [w, Number(values[w])])) as Record<CapWindow, number>);
    } catch (e) {
      setError((e as Error).message || "Could not save the caps");
      setSaving(false);
    }
  };
  const cancel = () => { if (!saving) onCancel(); };

  const body = (
    <form
      className="space-y-4"
      data-testid="account-usage-caps-dialog"
      onSubmit={(e) => { e.preventDefault(); void save(); }}
    >
      <p className="text-xs leading-relaxed text-text-secondary">
        PPM stops giving this account new turns at the cap. A chat already on it moves to another
        account at its next message; a turn that is running finishes.
      </p>
      {windows.map((w, i) => (
        <div key={w} className="space-y-1.5">
          <label htmlFor={`cap-${w}`} className="block text-xs font-medium text-text-primary">
            {CAP_WINDOW_LABEL[w]} cap
          </label>
          <div className="flex flex-wrap items-center gap-2">
            <div className="relative w-24 shrink-0">
              <Input
                id={`cap-${w}`}
                autoFocus={i === 0}
                inputMode="numeric"
                value={values[w] ?? ""}
                onChange={(e) => setValues((v) => ({ ...v, [w]: e.target.value }))}
                aria-invalid={!!errors[w]}
                className="h-8 pr-7 text-sm tabular-nums"
              />
              <span className="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 text-xs text-text-subtle">%</span>
            </div>
            <div className="flex flex-wrap gap-1.5">
              {CAP_PRESETS.map((p) => (
                <Button
                  key={p}
                  type="button"
                  variant={values[w] === String(p) ? "default" : "outline"}
                  className={`${TEXT_BUTTON} cursor-pointer tabular-nums`}
                  onClick={() => setValues((v) => ({ ...v, [w]: String(p) }))}
                >
                  {p === 100 ? "No cap" : `${p}%`}
                </Button>
              ))}
            </div>
          </div>
          {errors[w] && <p className="text-xs text-error" role="alert">{errors[w]}</p>}
        </div>
      ))}
      {error && <p className="text-xs text-error" role="alert">{error}</p>}
      <div className="flex gap-2 md:justify-end">
        <Button type="button" variant="outline" onClick={cancel} disabled={saving} className={`${TEXT_BUTTON} cursor-pointer max-md:flex-1`}>
          Cancel
        </Button>
        <Button type="submit" disabled={!valid || saving} className={`${TEXT_BUTTON} cursor-pointer max-md:flex-1`}>
          {saving && <Loader2 className="size-3.5 animate-spin" />} Save
        </Button>
      </div>
    </form>
  );

  const title = `Usage caps · ${accountName}`;
  if (isMobile) {
    return (
      <BottomSheet open onClose={cancel}>
        <div className="px-4 pb-4">
          <h2 className="mb-3 truncate text-base font-semibold">{title}</h2>
          {body}
        </div>
      </BottomSheet>
    );
  }
  return (
    <Dialog open onOpenChange={(v) => { if (!v) cancel(); }}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle className="truncate text-sm">{title}</DialogTitle>
        </DialogHeader>
        {body}
      </DialogContent>
    </Dialog>
  );
}
