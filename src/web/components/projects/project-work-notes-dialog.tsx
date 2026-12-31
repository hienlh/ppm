/**
 * Project menu → Work notes: the per-project switch for the notes the chats of one batch of work leave each other.
 * Off by default, and the Work notes block of a spec or a parent task shows only while it is on.
 *
 * A centred dialog on desktop, a bottom sheet below `md`.
 */
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { Switch } from "@/components/ui/switch";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { api } from "@/lib/api-client";
import { workNotesApi } from "@/lib/api-work-notes";
import { TEXT_BUTTON } from "@/lib/control-size";

export function ProjectWorkNotesDialog({ projectName, open, onClose }: { projectName: string | null; open: boolean; onClose: () => void }) {
  const isMobile = useIsMobile();
  // null until the project's settings are read: the switch cannot be flipped from a guess.
  const [on, setOn] = useState<boolean | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open || !projectName) return;
    let cancelled = false;
    setOn(null);
    setError(null);
    api.get<Record<string, unknown>>(`/api/projects/${encodeURIComponent(projectName)}/settings`)
      .then((settings) => { if (!cancelled) setOn(settings.workNotes === true); })
      .catch((e: unknown) => { if (!cancelled) setError(e instanceof Error ? e.message : String(e)); });
    return () => { cancelled = true; };
  }, [open, projectName]);

  const flip = async (next: boolean) => {
    if (!projectName) return;
    setSaving(true);
    setError(null);
    try {
      await workNotesApi.setOn(projectName, next);
      setOn(next);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const title = "Work notes";
  const description = "Chats working on the same batch can leave short notes for each other.";
  const body = (
    <div className="flex flex-col gap-2">
      <label className="flex items-center justify-between gap-3 text-sm">
        <span className="min-w-0">
          <span className="block font-medium text-text">Work notes for {projectName}</span>
          <span className="block text-xs text-text-3">Shows a Work notes block on specs and parent tasks. Turning it off keeps the notes.</span>
        </span>
        <Switch checked={on === true} disabled={on === null || saving} onCheckedChange={(next) => void flip(next)}
          aria-label={`Work notes for ${projectName}`} />
      </label>
      {error && <p role="alert" className="text-xs text-error">{error}</p>}
    </div>
  );
  const close = <Button variant="ghost" className={TEXT_BUTTON} onClick={onClose}>Close</Button>;

  if (isMobile) {
    return (
      <BottomSheet open={open} onClose={onClose} className="max-h-[85vh] p-4">
        <div className="flex flex-col gap-3">
          <div>
            <h2 className="text-base font-semibold text-text">{title}</h2>
            <p className="mt-1 text-sm text-text-2">{description}</p>
          </div>
          {body}
          <div className="flex flex-col [&>button]:w-full">{close}</div>
        </div>
      </BottomSheet>
    );
  }
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next) onClose(); }}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        {body}
        <div className="flex justify-end pt-1">{close}</div>
      </DialogContent>
    </Dialog>
  );
}
