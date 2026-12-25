/**
 * Set which Claude account chats try first.
 *
 * Meant for shared accounts someone wants used before the personal ones: give them a higher number. When a
 * priority account has no room left PPM moves on to the next one by itself, so a full account never blocks a chat.
 * Bottom sheet below `md`, centred dialog above, the same shell as the rename dialog.
 */

import { useState } from "react";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Loader2 } from "@/lib/icons";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { TEXT_BUTTON, TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { priorityInputError } from "../../../../shared/account-priority";

export function AccountPriorityDialog({ accountName, current, onSave, onCancel }: {
  accountName: string;
  current: number;
  /** Rejects with the server's message, which the dialog shows and stays open for. */
  onSave: (priority: number) => Promise<void>;
  onCancel: () => void;
}) {
  const isMobile = useIsMobile();
  const [value, setValue] = useState(String(current));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const invalid = priorityInputError(value);
  const canSave = !invalid && Number(value.trim()) !== current && !saving;

  const save = async () => {
    if (!canSave) return;
    setSaving(true);
    setError(null);
    try {
      await onSave(Number(value.trim()));
    } catch (e) {
      setError((e as Error).message || "Could not save the priority");
      setSaving(false);
    }
  };
  const cancel = () => { if (!saving) onCancel(); };

  const body = (
    <form
      className="space-y-3"
      data-testid="account-priority-dialog"
      onSubmit={(e) => { e.preventDefault(); void save(); }}
    >
      <p className="text-xs leading-relaxed text-text-secondary">
        Chats use the account with the highest priority that still has room. When it is full they move on to the next
        one by themselves. Accounts with the same priority follow the rotation strategy.
      </p>
      <label className="block space-y-1 text-xs text-text-secondary">
        <span>Priority for {accountName} (0 is the default, higher goes first)</span>
        <Input
          autoFocus
          inputMode="numeric"
          value={value}
          onChange={(e) => setValue(e.target.value)}
          aria-label="Priority"
          aria-invalid={!!invalid}
          className={`${TEXT_CONTROL_HEIGHT} text-sm tabular-nums`}
        />
      </label>
      {(invalid || error) && <p className="text-xs text-error" role="alert">{invalid || error}</p>}
      <div className="flex flex-col-reverse gap-2 md:flex-row md:justify-end">
        <Button type="button" variant="outline" onClick={cancel} disabled={saving} className={TEXT_BUTTON}>
          Cancel
        </Button>
        <Button type="submit" disabled={!canSave} className={TEXT_BUTTON}>
          {saving && <Loader2 className="size-3.5 animate-spin" />} Save
        </Button>
      </div>
    </form>
  );

  if (isMobile) {
    return (
      <BottomSheet open onClose={cancel}>
        <div className="px-4 pb-4">
          <h2 className="mb-3 text-base font-semibold">Account priority</h2>
          {body}
        </div>
      </BottomSheet>
    );
  }

  return (
    <Dialog open onOpenChange={(v) => { if (!v) cancel(); }}>
      <DialogContent className="sm:max-w-sm">
        <DialogHeader>
          <DialogTitle className="text-sm">Account priority</DialogTitle>
        </DialogHeader>
        {body}
      </DialogContent>
    </Dialog>
  );
}
