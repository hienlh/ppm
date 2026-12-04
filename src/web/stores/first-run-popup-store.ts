/**
 * Which first-run popup is on screen, so two never stack: the named-tunnel question opens on its
 * own at load, and so does the guided tour's card (or the "PPM has new features" screen). On a
 * phone the tour's card covered the tunnel sheet's buttons; on a desktop both asked at once. The
 * tunnel popup says here while it is open, and the tour waits until it closes.
 */
import { create } from "zustand";

interface FirstRunPopupState {
  tunnelSetupOpen: boolean;
  setTunnelSetupOpen: (open: boolean) => void;
}

export const useFirstRunPopupStore = create<FirstRunPopupState>((set) => ({
  tunnelSetupOpen: false,
  setTunnelSetupOpen: (open) => set({ tunnelSetupOpen: open }),
}));
