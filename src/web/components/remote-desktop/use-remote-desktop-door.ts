/**
 * Which door the open Remote Desktop box is on, shared by everything inside it (the window, the
 * phone sheet and the separate window all mount `RemoteDesktopDoors`, which resets this when it
 * goes away, so every opening starts on the ordinary door).
 *
 * - `ordinary`: PPM's own viewer, the signed-in Windows user's rights. PPM sign-in is the only gate.
 * - `admin`: the Console Host's paths, for UAC, lock and sign-in screens and Ctrl+Alt+Del. The
 *   person asked for it (`unlockAdmin`) and can go back (`backToOrdinary`).
 *
 * `ordinaryUnavailable` is set by the ordinary door's readiness gate when PPM's viewer cannot work here
 * and its checklist has nothing to offer (`ordinaryViewerCannotWork`), on a machine whose service is on:
 * the service's paths then take the opening, as they did before the doors existed.
 */
import { create } from "zustand";
import type { RemoteDesktopDoor } from "@/components/console-host/console-host-path-choice";

interface RemoteDesktopDoorState {
  door: RemoteDesktopDoor;
  ordinaryUnavailable: boolean;
  unlockAdmin: () => void;
  backToOrdinary: () => void;
  markOrdinaryUnavailable: () => void;
  /** Start of an opening (or its end): back to the ordinary door with nothing remembered. */
  reset: (door?: RemoteDesktopDoor) => void;
}

export const useRemoteDesktopDoor = create<RemoteDesktopDoorState>((set) => ({
  door: "ordinary",
  ordinaryUnavailable: false,
  unlockAdmin: () => set({ door: "admin" }),
  backToOrdinary: () => set({ door: "ordinary" }),
  markOrdinaryUnavailable: () => set({ ordinaryUnavailable: true }),
  reset: (door = "ordinary") => set({ door, ordinaryUnavailable: false }),
}));
