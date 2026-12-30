/**
 * "Work notes" on a spec page and a parent task: what the batch's chats told each other. Announcements stay on top and
 * visible; the rest opens on demand. Off per project until the user turns it on here.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { ChevronDown, ChevronRight } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { workNotesApi, type WorkKind, type WorkNote } from "@/lib/api-work-notes";

const AUTHOR: Record<WorkNote["author_kind"], string> = { user: "You", manager: "Manager", chat: "Chat", server: "PPM" };
const BUTTON = "inline-flex shrink-0 items-center rounded-md border border-border px-3 text-xs hover:bg-surface-hover disabled:opacity-50";

export function WorkNotesSection({ projectName, workKind, workRef, version, className }: {
  projectName: string;
  workKind: WorkKind;
  workRef: string;
  /** Changes when the spec or task does: the notes are read again. */
  version?: string;
  className?: string;
}) {
  const [data, setData] = useState<{ on: boolean; notes: WorkNote[] } | null>(null);
  const [open, setOpen] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);

  // Only the newest read may be shown: an older one can answer after it.
  const reads = useRef(0);
  const load = useCallback(async () => {
    const read = ++reads.current;
    try {
      const answer = await workNotesApi.list(projectName, workKind, workRef);
      if (read !== reads.current) return;
      setData(answer);
      setFailed(false);
    } catch {
      // What is already shown, and what is being typed, stays.
      if (read === reads.current) setFailed(true);
    }
  }, [projectName, workKind, workRef]);
  useEffect(() => { void load(); }, [load, version, open]);

  const loadError = failed && <p role="alert" className="py-1 text-xs text-destructive">Could not load notes.</p>;
  if (!data) return loadError ? <section data-work-notes="" className={cn("min-w-0", className)}>{loadError}</section> : null;
  const act = async (what: () => Promise<unknown>, failed: string) => {
    setBusy(true);
    try {
      await what();
      await load();
      return true;
    } catch (e) {
      toast.error(failed, { description: e instanceof Error ? e.message : String(e) });
      return false;
    } finally {
      setBusy(false);
    }
  };
  const announcements = data.notes.filter((n) => n.kind === "announce");
  const others = data.notes.filter((n) => n.kind !== "announce");
  const Chevron = open ? ChevronDown : ChevronRight;

  return (
    <section data-work-notes="" className={cn("min-w-0 text-[13px]", className)}>
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}
        className={cn("flex w-full items-center gap-1.5 text-left font-medium", TEXT_CONTROL_HEIGHT)}>
        <Chevron className="size-3.5 shrink-0 text-text-3" />
        Work notes
        <span className="text-[11px] font-normal text-text-3">{data.on ? data.notes.length : "off"}</span>
      </button>
      {loadError}
      {announcements.length > 0 && (
        <ul className="max-h-32 space-y-1 overflow-y-auto pb-1">
          {announcements.map((n) => <Note key={n.id} note={n} pinned />)}
        </ul>
      )}
      {open && !data.on && (
        <div className="flex flex-wrap items-center gap-4 pb-4">
          <p className="min-w-0 flex-1 text-text-3">Chats working on the same batch can leave short notes for each other. Off for this project.</p>
          <button type="button" disabled={busy} className={cn(BUTTON, TEXT_CONTROL_HEIGHT)}
            onClick={() => void act(() => workNotesApi.setOn(projectName, true), "Could not turn notes on")}>Turn on</button>
        </div>
      )}
      {open && data.on && (
        <div className="space-y-4 pb-4">
          {others.length > 0
            ? <ul className="max-h-56 space-y-1 overflow-y-auto">{others.map((n) => <Note key={n.id} note={n} />)}</ul>
            : <p className="text-text-3">No notes from chats yet.</p>}
          <form className="flex gap-4" onSubmit={(e) => {
            e.preventDefault();
            const value = text.trim();
            if (!value || busy) return;
            void act(() => workNotesApi.announce(projectName, workKind, workRef, value), "Could not announce")
              .then((done) => { if (done) setText(""); });
          }}>
            <input value={text} onChange={(e) => setText(e.target.value)} maxLength={1000} aria-label="Announcement"
              placeholder="Announce to this batch"
              className={cn("min-w-0 flex-1 rounded-md border border-border bg-transparent px-2 text-base md:text-[13px]", TEXT_CONTROL_HEIGHT)} />
            <button type="submit" disabled={busy || !text.trim()} className={cn(BUTTON, TEXT_CONTROL_HEIGHT)}>Announce</button>
          </form>
          <button type="button" disabled={busy} className={cn(BUTTON, TEXT_CONTROL_HEIGHT, "text-text-3")}
            onClick={() => void act(() => workNotesApi.setOn(projectName, false), "Could not turn notes off")}>Turn off for this project</button>
        </div>
      )}
    </section>
  );
}

function Note({ note, pinned = false }: { note: WorkNote; pinned?: boolean }) {
  const tags = [pinned ? "Announcement" : note.kind, note.difficulty, note.item_ref, AUTHOR[note.author_kind], new Date(note.created_at).toLocaleString()];
  return (
    <li className={cn("rounded-md px-2 py-1", pinned ? "bg-primary/10" : "bg-panel-2")}>
      <div className="truncate text-[11px] text-text-3">{tags.filter(Boolean).join(" · ")}</div>
      <p className="whitespace-pre-wrap break-words">{note.text}</p>
    </li>
  );
}
