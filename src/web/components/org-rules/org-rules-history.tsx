/**
 * One layer's history, newest first: when, who, what kind of change, and the text it left. The
 * text sits behind a disclosure so a long layer does not push the list off the screen.
 */
import { Loader2 } from "@/lib/icons";
import { countRuleLines, type OrgRulesHistoryEntry } from "../../../shared/org-rules";
import { CHANGE_LABEL, shortTime } from "./org-rules-layer-style";

/** `user`, `ppm` or the AI that wrote the line, in words. */
const actorName = (actor: string): string => actor === "user" ? "you" : actor === "ppm" ? "PPM" : actor;

export function LayerHistory({ entries, loading }: { entries: OrgRulesHistoryEntry[]; loading: boolean }) {
  if (loading && entries.length === 0) return <div className="flex justify-center p-6"><Loader2 className="size-5 animate-spin text-text-3" /></div>;
  if (entries.length === 0) return <p className="p-3 text-xs text-text-3" data-testid="org-rules-history-empty">Nothing has been written to this layer yet.</p>;
  return (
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
        </li>
      ))}
    </ol>
  );
}
