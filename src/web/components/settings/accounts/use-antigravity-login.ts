/**
 * Antigravity's Google sign-in (OAuth PKCE): start a login, poll its status, take a pasted code or
 * callback URL, and cancel. A generation counter drops answers from a login the person already
 * abandoned, and a pending login is deleted on the server when the dialog closes or the pane unmounts.
 * Moved here unchanged from the Antigravity pane.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "@/lib/api-client";
import type { AntigravityAccount } from "./use-antigravity-accounts";

type LoginStatus = { state: "pending" | "done" | "error"; error?: string };

export function useAntigravityLogin(onConnected: () => Promise<void> | void) {
  const [label, setLabel] = useState("");
  const [reloginAccount, setReloginAccount] = useState<AntigravityAccount | null>(null);
  const [loginFlow, setLoginFlow] = useState<{ id: string; authUrl: string } | null>(null);
  const [loginStarting, setLoginStarting] = useState(false);
  const [authCode, setAuthCode] = useState("");
  const [submittingCode, setSubmittingCode] = useState(false);
  const [dialogErr, setDialogErr] = useState<string | null>(null);
  const [open, setOpen] = useState(false);

  const loginGenerationRef = useRef(0);
  const startingRef = useRef(false);
  const submittingRef = useRef(false);
  const pendingLoginIdRef = useRef<string | null>(null);
  const stopPollRef = useRef<(() => void) | null>(null);

  const releaseLogin = useCallback(() => {
    loginGenerationRef.current += 1;
    startingRef.current = false;
    submittingRef.current = false;
    stopPollRef.current?.();
    stopPollRef.current = null;
    const pendingId = pendingLoginIdRef.current;
    pendingLoginIdRef.current = null;
    if (pendingId) void api.del(`/api/antigravity-accounts/login/${pendingId}`).catch(() => {});
  }, []);

  useEffect(() => releaseLogin, [releaseLogin]);

  const resetLoginFlow = useCallback(() => {
    releaseLogin();
    setLoginFlow(null);
    setLoginStarting(false);
    setAuthCode("");
    setSubmittingCode(false);
  }, [releaseLogin]);

  const close = useCallback(() => {
    resetLoginFlow();
    setDialogErr(null);
    setLabel("");
    setReloginAccount(null);
    setOpen(false);
  }, [resetLoginFlow]);

  const finish = useCallback(async () => {
    pendingLoginIdRef.current = null;
    resetLoginFlow();
    setDialogErr(null);
    setLabel("");
    setReloginAccount(null);
    setOpen(false);
    await onConnected();
  }, [onConnected, resetLoginFlow]);

  const pollLogin = useCallback((id: string) => {
    const deadline = Date.now() + 610_000;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    stopPollRef.current = () => { stopped = true; clearTimeout(timer); };
    const tick = async () => {
      if (stopped) return;
      let status: LoginStatus | null = null;
      try {
        status = await api.get<LoginStatus>(`/api/antigravity-accounts/login/${id}/status`);
      } catch {
        // ignore transient network errors
      }
      if (stopped) return;
      if (status?.state === "done") { await finish(); return; }
      if (status?.state === "error" || Date.now() > deadline) {
        pendingLoginIdRef.current = null;
        resetLoginFlow();
        setDialogErr(status?.state === "error" ? (status.error ?? "Login failed.") : "Login timed out.");
        return;
      }
      timer = setTimeout(tick, 2_000);
    };
    void tick();
  }, [finish, resetLoginFlow]);

  const startLogin = useCallback(async () => {
    if (startingRef.current || pendingLoginIdRef.current || submittingRef.current) return;
    startingRef.current = true;
    const generation = ++loginGenerationRef.current;
    setLoginStarting(true);
    setDialogErr(null);
    try {
      const res = await api.post<{ id: string; authUrl: string }>("/api/antigravity-accounts/login", {
        ...(label.trim() ? { label: label.trim() } : {}),
        ...(reloginAccount ? { accountId: reloginAccount.id } : {}),
      });
      if (generation !== loginGenerationRef.current) {
        void api.del(`/api/antigravity-accounts/login/${res.id}`).catch(() => {});
        return;
      }
      pendingLoginIdRef.current = res.id;
      setLoginFlow(res);
      pollLogin(res.id);
    } catch (e) {
      if (generation === loginGenerationRef.current) setDialogErr((e as Error).message);
    } finally {
      if (generation === loginGenerationRef.current) { startingRef.current = false; setLoginStarting(false); }
    }
  }, [label, reloginAccount, pollLogin]);

  const submitCode = useCallback(async () => {
    if (!loginFlow || !authCode.trim() || submittingRef.current) return;
    const generation = loginGenerationRef.current;
    submittingRef.current = true;
    setSubmittingCode(true);
    setDialogErr(null);
    try {
      const status = await api.post<LoginStatus>(`/api/antigravity-accounts/login/${loginFlow.id}/callback`, { code: authCode.trim() });
      if (generation !== loginGenerationRef.current) return;
      if (status?.state === "error") {
        pendingLoginIdRef.current = null;
        resetLoginFlow();
        setDialogErr(status.error ?? "Login failed.");
        return;
      }
      if (status?.state !== "done") return;
      await finish();
    } catch (e) {
      if (generation === loginGenerationRef.current) {
        pendingLoginIdRef.current = null;
        resetLoginFlow();
        setDialogErr((e as Error).message);
      }
    } finally {
      if (generation === loginGenerationRef.current) { submittingRef.current = false; setSubmittingCode(false); }
    }
  }, [loginFlow, authCode, finish, resetLoginFlow]);

  const openAdd = useCallback(() => { setReloginAccount(null); setLabel(""); setOpen(true); }, []);
  const openRelogin = useCallback((acct: AntigravityAccount) => { setReloginAccount(acct); setLabel(acct.label); setOpen(true); }, []);
  const startOver = useCallback(() => { resetLoginFlow(); setDialogErr(null); }, [resetLoginFlow]);

  return {
    open, label, setLabel, reloginAccount, loginFlow, loginStarting, authCode, setAuthCode, submittingCode, dialogErr,
    openAdd, openRelogin, close, startLogin, submitCode, startOver,
  };
}

export type AntigravityLogin = ReturnType<typeof useAntigravityLogin>;
