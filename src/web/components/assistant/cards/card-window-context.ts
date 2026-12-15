import { createContext, useContext, type ReactNode } from "react";
import type { AssistantCard } from "../../../../shared/assistant-cards";

/** Presentation only: card components retain their existing answer and confirmation logic. */
export const CardWindowContext = createContext<{ reply: ReactNode; onBack?: () => void; onReportDismissed?: (card: AssistantCard) => void } | null>(null);
export const useCardWindow = () => useContext(CardWindowContext);
