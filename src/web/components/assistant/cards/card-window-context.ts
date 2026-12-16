import { createContext, useContext, type ReactNode } from "react";
import type { AssistantCard } from "../../../../shared/assistant-cards";

/**
 * Presentation only: card components retain their existing answer and confirmation logic. The
 * "Waiting on you" window draws what is the same for every request (the strip with Back, the
 * position, Open chat and Dismiss, then `head`: pill, title and who it is from, and `toast`), and a
 * card inside it draws only its body and its answers.
 */
export interface CardWindow {
  reply: ReactNode;
  onBack?: () => void;
  onReportDismissed?: (card: AssistantCard) => void;
  /** Written once by the window: the card leaves its own head and title out. */
  head?: ReactNode;
  /** The "Answered …" line, lifted over the top edge of the answers. */
  toast?: ReactNode;
  /** "Enter to send · Esc to cancel", shown while a key has selected an answer; drawn at the top of the pinned answers. */
  hint?: ReactNode;
}
export const CardWindowContext = createContext<CardWindow | null>(null);
export const useCardWindow = () => useContext(CardWindowContext);
