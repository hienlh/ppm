/**
 * A page's changes, newest first: who made each one (you, a chat, the daily summary) and what kind,
 * with Undo, which puts the page back as it was before that change. An undo is a change of its own,
 * so it shows here and can be undone too.
 */
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Loader2, Undo2 } from "@/lib/icons";
import { TEXT_BUTTON } from "@/lib/control-size";
import { journalClient } from "@/lib/journal/journal-client";
import { changeTime } from "@/lib/journal/journal-format";
import type { JournalChangeKind, JournalHistoryItem } from "../../../shared/journal";

const KIND_LABEL: Record<JournalChangeKind, string> = {
  edit: "Edited the page",
  append: "Added a line",
  summary: "Wrote the summary",
  section: "Wrote a section",
  undo: "Undid a change",
};

export function JournalHistory({ project, day, revision }: { project: string; day: string; revision: number }) {
  const [items, setItems] = useState<JournalHistoryItem[] | null>(null);
  const [busy, setBusy] = useState<number | null>(null);

  const load = useCallback(() => {
    journalClient.history(project, day).then(setItems).catch((e) => toast.error((e as Error).message));
  }, [project, day]);
  // The page's revision moves with every change, wherever it came from: re-read then.
  useEffect(() => { load(); }, [load, revision]);

  const undo = async (item: JournalHistoryItem) => {
    setBusy(item.id);
    try {
      await journalClient.undo(item.id);
      toast.success("Change undone");
      load();
    } catch (e) {
      toast.error((e as Error).message);
    } finally {
      setBusy(null);
    }
  };

  if (!items) return <div className="flex justify-center p-4"><Loader2 className="size-4 animate-spin text-text-3" /></div>;
  if (items.length === 0) return <p className="p-3 text-xs text-text-3">No changes yet.</p>;
  return (
    <ul className="divide-y divide-border" aria-label="Page history" data-journal-history="">
      {items.map((item) => (
        <li key={item.id} className="flex items-center gap-2 px-3 py-2 text-[12.5px]" data-journal-change={item.kind}>
          <div className="min-w-0 flex-1">
            <p className="truncate">
              <span className="font-medium">{item.actor.label || "Someone"}</span>
              <span className="text-text-2"> · {KIND_LABEL[item.kind]}</span>
            </p>
            <p className="text-[11.5px] text-text-3">
              {changeTime(item.at)}
              {item.undoneBy !== null && " · undone"}
            </p>
          </div>
          {item.undoneBy === null && (
            <Button
              variant="ghost"
              className={TEXT_BUTTON}
              disabled={busy !== null}
              onClick={() => void undo(item)}
              title="Put the page back as it was before this change"
            >
              {busy === item.id ? <Loader2 className="size-3.5 animate-spin" /> : <Undo2 className="size-3.5" />}
              Undo
            </Button>
          )}
        </li>
      ))}
    </ul>
  );
}
