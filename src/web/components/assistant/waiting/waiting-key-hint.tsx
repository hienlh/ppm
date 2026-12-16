import { Kbd } from "./waiting-kbd";
import { useKeySelection } from "./waiting-key-selection";

/**
 * The line that appears while something is selected with the keys: Enter sends it, Esc drops it. It sits
 * at the top of the pinned answers, above the tiles or buttons it is about; nothing shows without a selection.
 * The caps are `readable`: here they are the information, not decoration beside a label.
 */
export function WaitingKeyHint() {
  const selection = useKeySelection();
  if (!selection) return null;
  return (
    <p role="status" data-key-hint="" className="flex flex-wrap items-center gap-1 text-[11.5px] leading-4 text-text-secondary">
      <Kbd readable>Enter</Kbd> to send · <Kbd readable>Esc</Kbd> to cancel
    </p>
  );
}
