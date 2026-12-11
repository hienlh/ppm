/**
 * The next-message suggestion drawn as dim text inside the desktop composer's empty box, where
 * the placeholder would be. It sits in the same grid cell as the textarea (`[grid-area:1/1]`),
 * so it lies exactly under it and, being in the flow, makes the box tall enough for a suggestion
 * that wraps. Its padding, font size and line height are the textarea's own; change one and the
 * other has to follow, or the ghost and the typed text stop lining up.
 *
 * The overlay is `aria-hidden`: a screen reader hears the suggestion through the textarea's
 * `aria-describedby`, which points at the visually hidden sentence rendered beside it.
 */
import { suggestionDescription } from "@/lib/next-message-suggestion";

/** The desktop textarea's box: padding, text size and line height, shared with the ghost. */
export const COMPOSER_DESKTOP_TEXT_BOX = "px-3.5 pb-1 pt-3 text-sm leading-relaxed";

export function ComposerSuggestionGhost({ text, descriptionId }: { text: string; descriptionId: string }) {
  return (
    <>
      <div
        aria-hidden="true"
        data-composer-suggestion=""
        className={`pointer-events-none select-none [grid-area:1/1] max-h-[160px] min-h-12 overflow-hidden whitespace-pre-wrap break-words ${COMPOSER_DESKTOP_TEXT_BOX} text-text-subtle`}
      >
        {text}
        <span className="ml-1.5 inline-block rounded border border-border-soft px-1 align-[1px] text-[10px] leading-[14px] text-text-3">
          Tab
        </span>
      </div>
      <span id={descriptionId} className="sr-only">{suggestionDescription(text)}</span>
    </>
  );
}
