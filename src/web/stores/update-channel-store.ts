/**
 * This machine's update channel as the browser last heard it, shared by the status-bar version
 * chip (which polls `/api/upgrade` and keeps this current), the release notes view (which hides
 * beta sections from a stable machine) and Settings → General → Updates (which changes it).
 *
 * `null` until something has asked; `ensureLoaded` asks once for a view opened before the chip
 * has polled, such as a release notes window restored by a reload.
 */
import { create } from "zustand";
import { api } from "@/lib/api-client";
import { parseUpdateChannel, type UpdateChannel } from "../../shared/update-channel";

interface UpgradeStatusChannel {
  channel?: string;
  availableVersion?: string | null;
}

export interface ChannelChangeResult {
  channel: UpdateChannel;
  availableVersion: string | null;
}

interface UpdateChannelState {
  channel: UpdateChannel | null;
  /** Record what a poll of `/api/upgrade` answered. */
  setFromStatus: (channel: string | undefined) => void;
  ensureLoaded: () => Promise<UpdateChannel>;
  /** Store a new channel on the server; resolves with what that channel now offers. */
  change: (channel: UpdateChannel) => Promise<ChannelChangeResult>;
}

let loading: Promise<UpdateChannel> | null = null;

export const useUpdateChannelStore = create<UpdateChannelState>((set, get) => ({
  channel: null,
  setFromStatus: (channel) => {
    const next = parseUpdateChannel(channel);
    if (get().channel !== next) set({ channel: next });
  },
  ensureLoaded: () => {
    const known = get().channel;
    if (known) return Promise.resolve(known);
    loading ??= api.get<UpgradeStatusChannel>("/api/upgrade")
      .then((s) => {
        const channel = parseUpdateChannel(s.channel);
        set({ channel });
        return channel;
      })
      // Unknown is treated as stable: never show a beta's notes to a machine we cannot place.
      .catch(() => "stable" as UpdateChannel)
      .finally(() => { loading = null; });
    return loading;
  },
  change: async (channel) => {
    const res = await api.put<ChannelChangeResult>("/api/upgrade/channel", { channel });
    set({ channel: parseUpdateChannel(res.channel) });
    return { channel: parseUpdateChannel(res.channel), availableVersion: res.availableVersion ?? null };
  },
}));
