/**
 * One layer's history, newest first: when, who, what kind of change, and the text it left. The
 * text sits behind a disclosure so a long layer does not push the list off the screen. An entry
 * that was once the rules in force, and differs from them now, offers Restore, which saves that text
 * again as your own edit: it is how a change an AI made (in force at once) is undone. A proposal or a
 * declined change was never in force, so it is never offered.
 */
import { Loader2, Undo2 } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { countRuleLines, type OrgRulesHistoryEntry } from "../../../shared/org-rules";
import type { OrgRuleChange } from "../../../shared/org";
import { CHANGE_LABEL, shortTime } from "./org-rules-layer-style";

/** `user`, `ppm` or the AI that wrote the line, in words. */
const actorName = (actor: string): string => actor === "user" ? "you" : actor === "ppm" ? "PPM" : actor;

/** Changes whose text was the rules in force once written. */
const WAS_IN_FORCE: ReadonlySet<OrgRuleChange> = new Set<OrgRuleChange>(["user_edit", "ai_added", "approved", "reverted", "imported"]);

interface Props {
  entries: OrgRulesHistoryEntry[];
  loading: boolean;
  busy?: boolean;
  error?: string | null;
  /** The rules in force now: an entry holding exactly them has nothing to restore. */
  current?: string;
  /** Saves an entry's text as the layer's rules again; no Restore buttons without it. */
  onRestore?: (text: string) => void;
}

export function LayerHistory({ entries, loading, busy = false, error = null, current, onRestore }: Props) {
  if (loading && entries.length === 0) return <div className="flex justify-center p-6"><Loader2 className="size-5 animate-spin text-text-3" /></div>;
  if (entries.length === 0) return <p className="p-3 text-xs text-text-3" data-testid="org-rules-history-empty">Nothing has been written to this layer yet.</p>;
  return (
    <>
      {error && <p className="text-xs text-error-ink" role="alert" data-testid="org-rules-history-error">{error}</p>}
      <ol className="flex flex-col gap-1.5" data-testid="org-rules-history">
        {entries.map((entry) => (
          <li key={entry.id} className="rounded-lg border border-border-soft bg-panel px-3 py-2 text-xs" data-change={entry.change}>
            <p className="flex flex-wrap items-center gap-x-2">
              <b>{CHANGE_LABEL[entry.change]}</b>
              <span className="text-text-3">by {actorName(entry.actor)}</span>
              <span className="ml-auto text-[11px] text-text-3">{shortTime(entry.at)}</span>
            </p>
            <details className="mt-1">
              <summary className="cursor-pointer text-text-3">{countRuleLines(entry.text)} lines</summary>
              <pre className="mt-1 max-h-48 overflow-auto whitespace-pre-wrap break-words rounded-md bg-panel-2 p-2 font-mono text-[11px]">{entry.text || "(empty)"}</pre>
            </details>
            {onRestore && current !== undefined && WAS_IN_FORCE.has(entry.change) && entry.text.trim() !== current.trim() && (
              <div className="mt-1.5 flex justify-end">
                <Button variant="outline" className={TEXT_BUTTON} disabled={busy} onClick={() => onRestore(entry.text)} data-testid="org-rules-history-restore">
                  <Undo2 className="size-3.5" />Restore this version
                </Button>
              </div>
            )}
          </li>
        ))}
      </ol>
    </>
  );
}
