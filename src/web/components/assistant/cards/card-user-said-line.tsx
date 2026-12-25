/**
 * "You said before: …" on a manager's card about a task: the user's own replies and presses on
 * earlier cards about that task (the last 14 days, newest first), which PPM attaches when the card is
 * filed. Folded to one line so the card stays short; a tap opens the rest. It lets the user see at a
 * glance whether the manager kept track of what they already told it.
 */
import type { AssistantCard } from "../../../../shared/assistant-cards";
import { cardTime } from "./card-shell";

/** The one-line summary: the newest quote, cut so the fold stays on one line. */
export function userSaidSummary(text: string, max = 90): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length <= max ? flat : `${flat.slice(0, max - 1)}…`;
}

export function CardUserSaidLine({ card }: { card: AssistantCard }) {
  const said = card.payload.userSaid ?? [];
  if (said.length === 0) return null;
  const [newest] = said;
  return (
    <details className="group rounded-md bg-panel-2 px-2.5 py-1.5 text-xs text-text-secondary" data-card-user-said="">
      <summary className="cursor-pointer list-none truncate marker:hidden">
        <span className="font-medium text-text-primary">You said before:</span> “{userSaidSummary(newest.text)}”
        {said.length > 1 && <span className="text-text-subtle"> +{said.length - 1}</span>}
      </summary>
      <ul className="mt-1.5 space-y-1">
        {said.map((s, i) => (
          <li key={`${s.at}-${i}`} className="whitespace-pre-wrap break-words">
            <time className="mr-1.5 tabular-nums text-text-subtle">{cardTime(s.at)}</time>“{s.text}”
          </li>
        ))}
      </ul>
    </details>
  );
}
