import { create } from "zustand";

/**
 * Which rules card's held change the viewer shows (`rules-change-viewer.tsx`), if any. Opened from
 * a `/rules-change/<card id>` address: the link on a Telegram card too long to approve there.
 */
interface RulesChangeViewerState {
  cardId: string | null;
  open(cardId: string): void;
  close(): void;
}

export const useRulesChangeViewer = create<RulesChangeViewerState>((set) => ({
  cardId: null,
  open: (cardId) => set({ cardId }),
  close: () => set({ cardId: null }),
}));
