/**
 * A manager's draft, shown whole and verbatim, hidden characters made visible: "OK, send" approves
 * exactly this text, so nothing in it is cut, folded or rendered as markup.
 *
 * The "to" line opens the place the draft replies into, in a new tab: the report's `draft_link`,
 * else an https URL written in the recipient (`draftToParts`). Nothing else becomes a link.
 */
import { useCardWindow } from "./card-window-context";
import { Send } from "@/lib/icons";
import { escapeHiddenCharacters } from "../../../../shared/reveal-hidden-characters";
import { draftToParts } from "../../../../shared/card-draft-link";
import type { CardDraft as Draft } from "../../../../shared/assistant-cards";

export function CardDraft({ draft }: { draft: Draft }) {
  const windowCard = useCardWindow();
  return (
    <figure className={windowCard ? "m-0 border-l-2 border-border pl-3" : "m-0 overflow-hidden rounded-lg border border-border bg-panel-2"} data-card-draft="">
      <figcaption className="flex items-center gap-1.5 border-b border-border px-3 py-1.5 text-[11px] text-text-subtle">
        <Send className="size-3 shrink-0" />
        <span className="shrink-0 font-medium uppercase tracking-wide">Draft</span>
        <span className="min-w-0 truncate">
          to{" "}
          {draftToParts(draft).map((part, i) => part.href
            ? (
              <a
                key={i}
                href={part.href}
                target="_blank"
                rel="noopener noreferrer"
                title={part.href}
                data-card-draft-link=""
                className="text-text-primary underline decoration-text-subtle underline-offset-2 hover:decoration-text-primary"
              >
                {escapeHiddenCharacters(part.text)}
              </a>
            )
            : <span key={i}>{escapeHiddenCharacters(part.text)}</span>)}
        </span>
      </figcaption>
      <p className="whitespace-pre-wrap break-words px-3 py-2.5 font-mono text-[12.5px] leading-relaxed text-text-primary">{escapeHiddenCharacters(draft.text)}</p>
    </figure>
  );
}
