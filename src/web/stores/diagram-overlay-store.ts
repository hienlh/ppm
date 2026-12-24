import { create } from "zustand";

interface DiagramOverlayState {
  /** SVG markup string to display */
  svg: string | null;
  /** The SVG is drawn in PPM's colours, so it sits on a PPM surface rather than on white. */
  themed: boolean;
  /** Open the overlay with rendered SVG */
  open: (svg: string, themed?: boolean) => void;
  /** Close the overlay */
  close: () => void;
}

export const useDiagramOverlay = create<DiagramOverlayState>((set) => ({
  svg: null,
  themed: false,
  open: (svg, themed = false) => set({ svg, themed }),
  close: () => set({ svg: null }),
}));
