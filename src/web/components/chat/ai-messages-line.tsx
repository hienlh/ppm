/**
 * What the PPM Assistant's wake message shows when manager chats' AIs wrote to it: the opener line,
 * small and muted, and one row per message — `<chat> → <Assistant>: <first line>` — that opens to the
 * full text on a tap (a real button, so a keyboard works too). The raw block is never drawn; the text
 * is another AI's, so it is shown as plain text, not as markup.
 */
import { useState } from "react";
import { ChevronRight, MessageSquare } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useAssistantShortName } from "@/stores/assistant-name-store";
import { firstMessageLine, type AiMessageRow } from "@/lib/ai-messages-block";

function MessageRow({ row, assistant }: { row: AiMessageRow; assistant: string }) {
  const [open, setOpen] = useState(false);
  const blocked = row.via === "blocked_card";
  return (
    <li data-ai-message={row.id} data-ai-message-open={open ? "true" : "false"} className="min-w-0">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className="flex w-full min-w-0 items-start gap-1.5 rounded-md px-1.5 py-1 text-left text-xs text-text-secondary transition-colors can-hover:hover:bg-surface"
      >
        <ChevronRight className={cn("mt-0.5 size-3 shrink-0 transition-transform", open && "rotate-90")} />
        <span className={cn("min-w-0 flex-1", !open && "truncate")}>
          <span className="font-semibold text-text">{row.fromTitle}</span>
          <span className="text-text-subtle"> → {assistant}: </span>
          {!open && firstMessageLine(row.text)}
        </span>
        {row.urgent && (
          <span data-ai-message-urgent className="shrink-0 rounded-full bg-warning/15 px-1.5 text-[10px] font-medium text-warning">urgent</span>
        )}
      </button>
      {blocked && <p className="ml-6 text-[11px] text-text-subtle" data-ai-message-blocked>from a blocked card</p>}
      {open && <p className="ml-6 mb-1 min-w-0 whitespace-pre-wrap break-words text-xs text-text select-text">{row.text.trim()}</p>}
    </li>
  );
}

export function AiMessagesLine({ opener, rows }: { opener: string; rows: AiMessageRow[] }) {
  const assistant = useAssistantShortName();
  return (
    <div className="flex flex-col gap-1 rounded-lg border border-border/40 bg-surface/40 px-2.5 py-1.5" data-ai-messages>
      <p className="flex items-center gap-1.5 text-[11px] text-text-subtle">
        <MessageSquare className="size-3 shrink-0" />
        <span className="min-w-0 break-words">{opener.trim()}</span>
      </p>
      <ul className="flex flex-col">
        {rows.map((row, i) => <MessageRow key={row.id || i} row={row} assistant={assistant} />)}
      </ul>
    </div>
  );
}
