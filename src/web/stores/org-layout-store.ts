/**
 * The agent chart's layout choice (`auto`, `horizontal`, `vertical`), remembered per device. A
 * store rather than component state so the palette commands — which is how the PPM Assistant's
 * `ui_run_command` reaches it — can change an open chart, and a closed one opens in the choice.
 */
import { create } from "zustand";
import { readOrgLayoutPref, writeOrgLayoutPref, type OrgLayoutPref } from "@/lib/org/org-layout";

interface OrgLayoutState {
  pref: OrgLayoutPref;
  setPref: (pref: OrgLayoutPref) => void;
}

export const useOrgLayoutStore = create<OrgLayoutState>((set) => ({
  // Read inside the initializer, guarded: `readOrgLayoutPref` answers "auto" where there is no storage.
  pref: readOrgLayoutPref(),
  setPref: (pref) => {
    writeOrgLayoutPref(pref);
    set({ pref });
  },
}));
