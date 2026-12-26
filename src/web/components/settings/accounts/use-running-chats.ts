/**
 * Which chats are running on which account (`GET /api/accounts/running-chats`), for the chats chip
 * on each account row. Re-read when accounts change, when the page comes back into view, and every
 * 20 seconds while it is visible: chats start and finish all the time, and a stale count is worse
 * than none.
 */
import { useCallback, useEffect, useState } from "react";
import { api } from "@/lib/api-client";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import type { AccountProvider } from "@/lib/accounts-view/account-row-model";

export interface RunningChat {
  provider: AccountProvider;
  accountId: string;
  sessionId: string;
  project: string;
  title: string | null;
}

const POLL_MS = 20_000;

/** The running chats grouped by account: key `${provider}:${accountId}`. */
export function groupRunningChats(items: RunningChat[]): Map<string, RunningChat[]> {
  const out = new Map<string, RunningChat[]>();
  for (const c of items) {
    const key = `${c.provider}:${c.accountId}`;
    out.set(key, [...(out.get(key) ?? []), c]);
  }
  return out;
}

export function useRunningChats(): { chatsOf: (provider: AccountProvider, accountId: string) => RunningChat[] } {
  const [byAccount, setByAccount] = useState<Map<string, RunningChat[]>>(new Map());

  const load = useCallback(async () => {
    try {
      const r = await api.get<{ items: RunningChat[] }>("/api/accounts/running-chats");
      setByAccount(groupRunningChats(r.items ?? []));
    } catch {
      // A server without the route, or a blip: the chips just show nothing.
    }
  }, []);

  useEffect(() => {
    void load();
    const tick = () => { if (document.visibilityState === "visible") void load(); };
    const timer = setInterval(tick, POLL_MS);
    document.addEventListener("visibilitychange", tick);
    return () => { clearInterval(timer); document.removeEventListener("visibilitychange", tick); };
  }, [load]);
  useSettingsChanged("accounts", () => void load());

  return { chatsOf: (provider, accountId) => byAccount.get(`${provider}:${accountId}`) ?? [] };
}
