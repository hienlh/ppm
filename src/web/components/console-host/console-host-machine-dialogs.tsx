/**
 * The two things PPM does on this machine for a Remote Desktop session, with the signed-in user's
 * rights: list the files copied here so the person can download them, and restart the machine.
 * A dialog on desktop, a bottom sheet on a phone. Outcomes are said inside the dialog rather than
 * in toasts: toasts are hidden while the service's page is framed on screen.
 */
import { useEffect, useState, type ReactNode } from "react";
import { Download, Folder, Loader2, Power } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { api } from "@/lib/api-client";
import { downloadFile } from "@/lib/file-download";
import { TEXT_BUTTON } from "@/lib/control-size";

interface CopiedFile { path: string; name: string; size: number; isDir: boolean }

function Sheet({ open, onClose, title, description, children }: {
  open: boolean; onClose: () => void; title: string; description: string; children: ReactNode;
}) {
  const mobile = useIsMobile();
  if (mobile) {
    return (
      <BottomSheet open={open} onClose={onClose}>
        <div className="space-y-3 px-4 pb-4">
          <div>
            <h2 className="text-base font-medium">{title}</h2>
            <p className="text-xs text-muted-foreground leading-relaxed">{description}</p>
          </div>
          {children}
        </div>
      </BottomSheet>
    );
  }
  return (
    <Dialog open={open} onOpenChange={(o) => { if (!o) onClose(); }}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        {children}
      </DialogContent>
    </Dialog>
  );
}

const size = (n: number) => (n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(0)} KB` : `${(n / 1048576).toFixed(1)} MB`);

export function CopiedFilesDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [state, setState] = useState<{ loading: boolean; files: CopiedFile[]; note?: string }>({ loading: true, files: [] });
  const [downloadError, setDownloadError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setState({ loading: true, files: [] });
    setDownloadError(null);
    void api.get<{ supported: boolean; files: CopiedFile[]; error?: string }>("/api/console-host/copied-files")
      .then((r) => setState({
        loading: false, files: r.files,
        note: !r.supported ? "Only Windows machines are supported." : r.error ? `Could not read the clipboard: ${r.error}.` : undefined,
      }))
      .catch((e) => setState({ loading: false, files: [], note: e instanceof Error ? e.message : String(e) }));
  }, [open]);

  const download = (f: CopiedFile) => {
    setDownloadError(null);
    void downloadFile("", f.path).catch((e) => setDownloadError(`Could not download ${f.name}: ${e instanceof Error ? e.message : String(e)}`));
  };

  return (
    <Sheet open={open} onClose={onClose} title="Files copied on this machine"
      description="Copy files on the machine (Ctrl+C in File Explorer), then download them here.">
      <div className="max-h-[50vh] space-y-1 overflow-y-auto" data-testid="console-host-copied-files">
        {state.loading && <p className="flex items-center gap-2 text-xs text-muted-foreground"><Loader2 className="size-3.5 animate-spin" />Reading the clipboard…</p>}
        {!state.loading && state.note && <p className="text-xs text-destructive">{state.note}</p>}
        {downloadError && <p className="text-xs text-destructive" role="alert">{downloadError}</p>}
        {!state.loading && !state.note && state.files.length === 0 && (
          <p className="text-xs text-muted-foreground">Nothing copied. Select files on the machine and press Ctrl+C, then open this again.</p>
        )}
        {state.files.map((f) => (
          <div key={f.path} className="flex items-center gap-2 rounded-md px-2 py-1 text-sm hover:bg-muted">
            {f.isDir ? <Folder className="size-4 shrink-0 text-muted-foreground" /> : <Download className="size-4 shrink-0 text-muted-foreground" />}
            <span className="min-w-0 flex-1 truncate" title={f.path}>{f.name}</span>
            {f.isDir ? (
              <span className="text-xs text-muted-foreground">folder</span>
            ) : (
              <Button variant="outline" className={TEXT_BUTTON} onClick={() => download(f)}>
                <Download className="size-3.5" />{size(f.size)}
              </Button>
            )}
          </div>
        ))}
      </div>
    </Sheet>
  );
}

export function RestartMachineDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<{ ok: boolean; text: string } | null>(null);
  useEffect(() => { if (open) setOutcome(null); }, [open]);
  const restart = async () => {
    setBusy(true);
    try {
      await api.post("/api/console-host/restart-machine", { confirm: true });
      setOutcome({ ok: true, text: "Restarting in 5 seconds. Remote Desktop reaches the sign-in screen once the machine is back." });
    } catch (e) {
      setOutcome({ ok: false, text: `Could not restart the machine: ${e instanceof Error ? e.message : String(e)}` });
    } finally {
      setBusy(false);
    }
  };
  return (
    <Sheet open={open} onClose={onClose} title="Restart this machine?"
      description="Windows restarts in 5 seconds. Unsaved work on the machine is lost.">
      <ul className="list-disc space-y-1 pl-5 text-xs leading-relaxed" data-testid="console-host-restart-notes">
        <li>PPM stops with it and stays off until someone signs in on the machine.</li>
        <li>The sign-in screen service keeps running, so Remote Desktop over Tailscale reaches the sign-in screen and you can sign in from here.</li>
      </ul>
      {outcome && (
        <p className={outcome.ok ? "text-xs" : "text-xs text-destructive"} role="status" data-testid="console-host-restart-outcome">{outcome.text}</p>
      )}
      <div className="flex justify-end gap-2">
        <Button variant="outline" className={TEXT_BUTTON} onClick={onClose} disabled={busy}>{outcome?.ok ? "Close" : "Cancel"}</Button>
        <Button variant="destructive" className={TEXT_BUTTON} onClick={() => void restart()} disabled={busy || outcome?.ok === true} data-testid="console-host-restart-confirm">
          {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Power className="size-3.5" />}Restart
        </Button>
      </div>
    </Sheet>
  );
}
