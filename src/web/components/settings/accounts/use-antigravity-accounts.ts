/**
 * Antigravity accounts' data and the plain requests on them: list + usage, on/off, Daily guard,
 * caps per model group, removal and the rotation strategy (`/api/antigravity-accounts/*`).
 * The Google sign-in flow is `use-antigravity-login.ts`.
 */
import { useCallback, useEffect, useState } from "react";
import { api } from "@/lib/api-client";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import type { UsageInfo } from "../../../../types/chat";
import type { AgyGroup, UsageCapsPatch } from "../../../../shared/account-usage-caps";
import type { AntigravityAccountRecord } from "@/lib/accounts-view/antigravity-account-rows";

export type AntigravityStrategy = "round-robin" | "fill-first" | "lowest-usage";
/** The list route's record; `home` and `addedAt` are only shown here, never sent back. */
export type AntigravityAccount = AntigravityAccountRecord & { home: string; addedAt: string };

export function useAntigravityAccounts() {
  const [accounts, setAccounts] = useState<AntigravityAccount[]>([]);
  const [strategy, setStrategy] = useState<AntigravityStrategy>("round-robin");
  const [usages, setUsages] = useState<Record<string, UsageInfo>>({});
  const [loading, setLoading] = useState(true);
  const [msg, setMsg] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [toggling, setToggling] = useState<Set<string>>(new Set());

  const load = useCallback(async () => {
    setLoading(true);
    setErr(null);
    try {
      const data = await api.get<{ accounts: AntigravityAccount[]; strategy: AntigravityStrategy }>("/api/antigravity-accounts");
      setAccounts(data.accounts);
      setStrategy(data.strategy);
      setUsages(await api.get<Record<string, UsageInfo>>("/api/antigravity-accounts/usage"));
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => { void load(); }, [load]);
  useSettingsChanged("accounts", () => void load());

  /** Runs `job` with the account marked busy, showing its failure in the pane. */
  const busy = useCallback(async (id: string, job: () => Promise<void>, fallback: string) => {
    setToggling((prev) => new Set(prev).add(id));
    setErr(null);
    try {
      await job();
    } catch (e) {
      setErr((e as Error).message || fallback);
    } finally {
      setToggling((prev) => { const copy = new Set(prev); copy.delete(id); return copy; });
    }
  }, []);

  const toggleStatus = (id: string, current: "active" | "disabled") => busy(id, async () => {
    const next = current === "disabled" ? "active" : "disabled";
    await api.patch(`/api/antigravity-accounts/${id}`, { status: next });
    setAccounts((prev) => prev.map((a) => (a.id === id ? { ...a, status: next } : a)));
  }, "Could not switch the account");

  const toggleDailyGuard = (id: string, enabled: boolean) => busy(id, async () => {
    await api.patch(`/api/antigravity-accounts/${id}`, { dailyGuardEnabled: !enabled });
    await load();
  }, "Could not change Daily guard");

  const removeAccount = async (id: string) => {
    setErr(null);
    try {
      await api.del(`/api/antigravity-accounts/${id}`);
      setAccounts((prev) => prev.filter((a) => a.id !== id));
    } catch (e) {
      setErr((e as Error).message);
    }
  };

  const changeStrategy = async (next: AntigravityStrategy) => {
    setErr(null);
    try {
      await api.put("/api/antigravity-accounts/strategy", { strategy: next });
      setStrategy(next);
    } catch (e) {
      setErr((e as Error).message);
    }
  };

  const saveCaps = async (id: string, group: AgyGroup, caps: UsageCapsPatch) => {
    await api.patch(`/api/antigravity-accounts/${id}`, { usageCaps: { groups: { [group]: caps } } });
    void load();
  };

  return { accounts, strategy, usages, loading, msg, setMsg, err, setErr, toggling, load, toggleStatus, toggleDailyGuard, removeAccount, changeStrategy, saveCaps };
}
