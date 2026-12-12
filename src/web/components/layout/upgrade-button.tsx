import { useState, useEffect, useCallback, useMemo, useRef } from "react";
import { api } from "@/lib/api-client";
import { toast } from "sonner";
import { Loader2, ArrowUpCircle, RefreshCw, Download, History, Maximize2 } from "@/lib/icons";
import { useSettingsStore } from "@/stores/settings-store";
import {
  fetchRecentChangelog, newestSectionVersion, compareSemver, notesForChannel, isBetaSection, betaNoticeLine,
  type ChangelogSection,
} from "@/lib/changelog";
import { useUpdateChannelStore } from "@/stores/update-channel-store";
import { channelAllows } from "../../../shared/update-channel";
import { isPrerelease } from "../../../shared/semver";
import { looksLikeServerRestart } from "@/lib/upgrade-restart";
import { cn } from "@/lib/utils";
import { PHONE_TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { ReleaseNotesEntry } from "@/components/release-notes/release-notes-entry";
import { ReleaseNotesView } from "@/components/release-notes/release-notes-view";
import { openReleaseNotesWindow } from "@/components/release-notes/open-release-notes";
import { clearCachesAndReload } from "@/lib/reload-app";
import { parseDevBuild, type DevBuild } from "../../../shared/dev-build";
import { DevBuildNote, devBuildLabel, devBuildTitle } from "./dev-build-note";

const POLL_INTERVAL_MS = 60_000;
const DISMISS_KEY_PREFIX = "ppm-upgrade-dismissed-";

// QA test hook. `?ppm_upgrade_test[=<ver|off>]` forces the update state on dev.
// The flag is latched into sessionStorage at module load — BEFORE useUrlSync
// rewrites the URL and drops the param — so it survives tab/project navigation
// and reloads. Clear it with `?ppm_upgrade_test=off`.
const TEST_KEY = "ppm-upgrade-test";
(function latchTestMode() {
  if (typeof window === "undefined") return;
  const p = new URLSearchParams(window.location.search);
  if (!p.has("ppm_upgrade_test")) return;
  const v = p.get("ppm_upgrade_test");
  if (v === "off" || v === "0" || v === "false") sessionStorage.removeItem(TEST_KEY);
  else sessionStorage.setItem(TEST_KEY, v || "1");
})();

/** Latched test target: null = off, "" = auto (next minor), else a version string. */
function getTestTarget(): string | null {
  if (typeof window === "undefined") return null;
  const v = sessionStorage.getItem(TEST_KEY);
  if (v === null) return null;
  return v === "1" ? "" : v;
}

interface UpgradeStatus {
  currentVersion: string;
  availableVersion: string | null;
  installMethod: string;
  /** This machine's update channel; absent from a server older than channels (stable). */
  channel?: string;
  /** Set when this PPM is a dev build (`ppm upgrade --from-local`); absent from older servers. */
  devBuild?: unknown;
}

interface UpgradeResult {
  success: boolean;
  newVersion?: string;
  restart: boolean;
  message?: string;
}

/** Bump the minor version (for the QA test hook's synthetic target). */
function nextMinor(v: string): string {
  const [maj = 0, min = 0] = v.split(".").map((n) => parseInt(n, 10) || 0);
  return `${maj}.${min + 1}.0`;
}


/**
 * Wait until the upgraded server is listening again before reloading.
 * The upgrade signals the supervisor to kill + reboot the server, so an
 * immediate reload would navigate the SPA away onto a dead server and land on
 * the browser's error page — with no JS left to auto-recover. Poll /api/health
 * until it responds (or we give up), THEN clear caches and reload.
 */
async function reloadWhenServerReady() {
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch("/api/health", { cache: "no-store" });
      if (res.ok) break;
    } catch {
      // server still restarting
    }
    await new Promise((r) => setTimeout(r, 2_000));
  }
  await clearCachesAndReload();
}

/**
 * Status-bar version chip. Shows the current version normally; when a new
 * release is available it turns into an accent "update" button that opens a
 * popover (Update now / Release notes / Later) — replaces the old top banner.
 */
export function UpgradeButton({ align = "right" }: { align?: "left" | "right" }) {
  const version = useSettingsStore((s) => s.version);
  const [currentVersion, setCurrentVersion] = useState<string | null>(null);
  const [availableVersion, setAvailableVersion] = useState<string | null>(null);
  const [devBuild, setDevBuild] = useState<DevBuild | null>(null);
  const [open, setOpen] = useState(false);
  const [upgrading, setUpgrading] = useState(false);
  const [complete, setComplete] = useState(false);
  const [reloading, setReloading] = useState(false);
  const [dismissed, setDismissed] = useState(false);
  const [notes, setNotes] = useState<ChangelogSection[] | null>(null);
  const [notesLoading, setNotesLoading] = useState(false);
  const isMobile = useIsMobile();
  /** The phone's full release notes; a desktop opens them in a window instead. */
  const [notesSheetOpen, setNotesSheetOpen] = useState(false);
  // Unknown counts as stable until the first poll answers: a beta is never offered on a guess.
  const storeChannel = useUpdateChannelStore((s) => s.channel);
  const channel = storeChannel ?? "stable";
  const setChannelFromStatus = useUpdateChannelStore((s) => s.setFromStatus);

  // `force` asks the server to bypass its registry cache. The background poll
  // stays cached (one request per client per minute must not hit the registry),
  // but a user opening the popover is asking "is there one *now*" and must not
  // be answered from an answer taken up to five minutes ago.
  const check = useCallback(async (force = false) => {
    try {
      const data = await api.get<UpgradeStatus>(force ? "/api/upgrade?refresh=1" : "/api/upgrade");
      setCurrentVersion(data.currentVersion);
      setDevBuild(parseDevBuild(data.devBuild));
      setChannelFromStatus(data.channel);
      if (data.availableVersion) {
        setAvailableVersion(data.availableVersion);
        setDismissed(!!sessionStorage.getItem(DISMISS_KEY_PREFIX + data.availableVersion));
      } else {
        setAvailableVersion(null);
      }
    } catch {
      // ignore — chip just shows the known version
    }
  }, [setChannelFromStatus]);

  useEffect(() => {
    check();
    const timer = setInterval(() => check(), POLL_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [check]);

  // Opening the popover re-checks immediately, so the panel never disagrees
  // with itself: release notes and the Update button are resolved together.
  useEffect(() => {
    if (open) check(true);
  }, [open, check]);

  // A channel switch (Settings, or another tab's poll seeing one) re-checks at once rather than
  // at the next poll, so a beta appears — or disappears — as soon as the channel changes.
  const lastChannel = useRef(storeChannel);
  useEffect(() => {
    const previous = lastChannel.current;
    lastChannel.current = storeChannel;
    if (previous !== null && storeChannel !== null && previous !== storeChannel) check(true);
  }, [storeChannel, check]);

  const current = currentVersion ?? version;
  // QA hook (latched in sessionStorage — see getTestTarget). Forces the update
  // state on dev; `Update now` becomes a no-op. Off in normal use.
  const latchedTarget = getTestTarget();
  const isTest = latchedTarget !== null;
  const testTarget = latchedTarget || (current ? nextMinor(current) : "9.9.9");
  // Only a strictly-newer version counts as an update (guards against the
  // upgrade check reporting an equal/older version — e.g. a stale registry).
  // The server already filters by channel; checked again so a stable machine can never be shown a beta.
  const realUpdate = !!availableVersion && !!current && channelAllows(channel, availableVersion)
    && compareSemver(availableVersion, current) > 0
    ? availableVersion
    : null;

  // Load release notes each time the popover opens. Refetching (not caching for
  // the session) avoids latching a stale/empty result from a transient fetch:
  // the changelog source can briefly lag the version signal after a release.
  // Always the recent list, unfiltered — the sections themselves are what tell
  // us whether a newer release exists, so filtering here would hide the signal.
  useEffect(() => {
    if (!open || !current) return;
    setNotesLoading(true);
    fetchRecentChangelog()
      .then(setNotes)
      .catch(() => setNotes([]))
      .finally(() => setNotesLoading(false));
  }, [open, current]);

  // The published CHANGELOG is the earliest signal of a release: it updates the
  // moment the release is pushed, while the registry only flips once the
  // package is published. Whenever the notes name a version newer than the
  // installed one, offer the upgrade — seeing a release in this panel and not
  // being able to take it is never the right outcome, so the panel's own
  // content is a first-class update signal, not decoration.
  // A stable machine reads only the stable sections: a beta announced in the changelog is not
  // an update for it, and its one-line notice is not shown there either.
  const channelNotes = useMemo(() => notes && notesForChannel(notes, channel), [notes, channel]);
  const changelogUpdate = useMemo(() => {
    if (!channelNotes || !current) return null;
    const newest = newestSectionVersion(channelNotes);
    return newest && compareSemver(newest, current) > 0 ? newest : null;
  }, [channelNotes, current]);

  const effectiveAvailable = realUpdate ?? changelogUpdate ?? (isTest ? testTarget : null);
  const hasUpdate = !!effectiveAvailable && !dismissed;
  const betaUpdate = hasUpdate && !!effectiveAvailable && isPrerelease(effectiveAvailable);

  // In update mode the list answers "what am I about to get", so drop anything
  // already installed. If that leaves nothing (registry ahead of the changelog)
  // keep the full list rather than an empty panel.
  const visibleNotes = useMemo(() => {
    if (!channelNotes || !hasUpdate || isTest || !current) return channelNotes;
    const newer = channelNotes.filter((s) => compareSemver(s.version, current) > 0);
    return newer.length > 0 ? newer : channelNotes;
  }, [channelNotes, hasUpdate, isTest, current]);

  // The server is restarting into the new version — stop showing "Updating…",
  // switch to the reconnect state, and auto-reload once it's listening again
  // (no manual click, and no raw 502 surfaced while the origin is briefly down).
  const enterRestartWait = useCallback(() => {
    setUpgrading(false);
    setComplete(true);
    setReloading(true);
    reloadWhenServerReady();
  }, []);

  const handleUpgrade = useCallback(async () => {
    setUpgrading(true);
    setOpen(false);
    try {
      const data = await api.post<UpgradeResult>("/api/upgrade/apply");
      if (data.restart) {
        enterRestartWait();
      } else {
        toast.info(data.message || "Upgrade installed. Restart PPM manually.");
        setUpgrading(false);
        if (effectiveAvailable) sessionStorage.setItem(DISMISS_KEY_PREFIX + effectiveAvailable, "1");
        setDismissed(true);
      }
    } catch (e) {
      if (looksLikeServerRestart(e)) {
        // Expected: self-replace killed the server before the response flushed.
        // The upgrade is in progress — wait for it, don't report a failure.
        enterRestartWait();
      } else if (/already on latest/i.test((e as Error).message)) {
        // Offered from the changelog, but the package registry has not caught up
        // yet — the release is announced and not yet installable. Say so, and
        // leave the offer standing so the next attempt can succeed.
        toast.info(`v${effectiveAvailable} is announced but not published yet — try again shortly.`);
        setUpgrading(false);
      } else {
        toast.error(`Upgrade failed: ${(e as Error).message}`);
        setUpgrading(false);
      }
    }
  }, [effectiveAvailable, enterRestartWait]);

  // The popover is a glance at 18rem; reading happens in a window (or a sheet on a phone).
  const openFullNotes = useCallback(() => {
    setOpen(false);
    if (isMobile) setNotesSheetOpen(true);
    else openReleaseNotesWindow();
  }, [isMobile]);

  const handleDismiss = useCallback(() => {
    // Key on the offered version, not just the server-reported one: an update
    // known only from the changelog must be dismissable too.
    if (effectiveAvailable) sessionStorage.setItem(DISMISS_KEY_PREFIX + effectiveAvailable, "1");
    setDismissed(true);
    setOpen(false);
  }, [effectiveAvailable]);

  if (!current && !hasUpdate) return null;

  // Upgrade finished — prompt reload. Wait for the server to finish restarting
  // before navigating, so we don't reload onto a dead server.
  if (complete) {
    return (
      <button
        onClick={() => { setReloading(true); reloadWhenServerReady(); }}
        disabled={reloading}
        className="flex items-center gap-1 px-1 rounded-sm text-success hover:brightness-110 transition-[filter] disabled:opacity-70 max-md:min-h-11"
        title={reloading ? "Applying update — reconnecting to the server…" : "Reload to apply the update"}
      >
        {reloading
          ? <><Loader2 className="size-3 animate-spin" /> Updating, reconnecting…</>
          : <><RefreshCw className="size-3" /> Reload</>}
      </button>
    );
  }

  if (upgrading) {
    return (
      <span className="flex items-center gap-1 px-1 text-success">
        <Loader2 className="size-3 animate-spin" /> Updating…
      </span>
    );
  }

  return (
    <div className="relative shrink-0">
      <button
        onClick={() => current && setOpen((v) => !v)}
        title={hasUpdate ? `Update available: v${effectiveAvailable}` : devBuild ? devBuildTitle(devBuild) : `PPM v${current} — release notes`}
        data-testid="version-chip"
        className={cn(
          // A phone shows it in the drawer's footer, at the chip row's 26px.
          "flex items-center gap-1 px-1 rounded-sm transition-colors", PHONE_TEXT_CONTROL_HEIGHT,
          hasUpdate ? "text-success hover:brightness-110" : devBuild ? "text-warning-ink hover:text-text" : "hover:text-text",
        )}
      >
        {hasUpdate && <ArrowUpCircle className="size-3" />}
        <span>
          {/* Dropped on a status bar under 48rem (its `@container`); the icon and colour still say "update". */}
          {hasUpdate && <span className="@max-3xl:hidden">New version · </span>}
          v{hasUpdate ? effectiveAvailable : current}
          {/* A dev build says so even while an update is offered: the version alone would read as a release. */}
          {devBuild && <span className="font-mono"> · {devBuildLabel(devBuild)}</span>}
        </span>
      </button>

      {open && current && (
        <>
          <div className="fixed inset-0 z-40" onClick={() => setOpen(false)} />
          <div className={cn(
            "absolute bottom-full mb-2 w-72 z-50 rounded-[var(--rad-sm)] border border-border popover-solid shadow-[var(--shadow-panel)] overflow-hidden font-sans",
            align === "left" ? "left-0" : "right-0",
          )}>
            <div className="flex items-center gap-2.5 px-3 py-3 border-b border-border-soft">
              <span className={cn(
                "flex items-center justify-center size-[26px] shrink-0 rounded-lg",
                hasUpdate ? "bg-success/20" : "bg-accent/15",
              )}>
                {hasUpdate
                  ? <ArrowUpCircle className="size-[15px] text-success" />
                  : <History className="size-[15px] text-accent" />}
              </span>
              <div className="min-w-0 flex-1">
                <div className="text-[13px] font-semibold text-text leading-tight">
                  {betaUpdate ? "Beta available" : hasUpdate ? "Update available" : devBuild ? "Dev build" : "Release notes"}
                </div>
                <div className="text-[11px] text-text-3 font-mono mt-0.5">
                  {hasUpdate ? `v${current} → v${effectiveAvailable}` : `PPM v${current}`}
                  {devBuild && ` · ${devBuildLabel(devBuild)}`}
                </div>
              </div>
            </div>
            <div className="max-h-56 overflow-y-auto overflow-x-hidden px-3 py-2.5 text-[12px] text-text-2 leading-relaxed break-words">
              {devBuild && <DevBuildNote build={devBuild} />}
              {notesLoading ? (
                <span className="flex items-center gap-2 text-text-3">
                  <Loader2 className="size-3.5 animate-spin" /> Loading release notes…
                </span>
              ) : visibleNotes && visibleNotes.length > 0 ? (
                <div className="space-y-2.5">
                  {visibleNotes.map((s) => (
                    <ReleaseNotesEntry
                      key={s.version}
                      version={s.version}
                      body={s.body}
                      betaLine={isBetaSection(s) ? betaNoticeLine(s) : undefined}
                    />
                  ))}
                </div>
              ) : (
                <span className="text-text-3">
                  {betaUpdate
                    ? `Beta v${effectiveAvailable} is out. You get betas because this machine is on the beta channel.`
                    : hasUpdate
                    ? "A new version of PPM is available. Open the release notes for details."
                    : "No release notes available right now."}
                </span>
              )}
            </div>
            <div className="flex flex-col gap-1.5 px-3 pb-3">
              {hasUpdate && (
                <button
                  onClick={isTest && !realUpdate
                    ? () => { toast.info("Test mode — no real update to install"); setOpen(false); }
                    : handleUpgrade}
                  className="flex items-center justify-center gap-1.5 w-full py-2 rounded-lg bg-success text-[12.5px] font-bold text-[#04130c] hover:brightness-105 transition-[filter]"
                >
                  <Download className="size-3.5" /> Update now
                </button>
              )}
              <div className="flex gap-1.5">
                <button
                  onClick={openFullNotes}
                  className="flex-1 flex items-center justify-center gap-1.5 py-2 rounded-lg border border-border bg-panel text-xs font-medium text-text-2 hover:text-text transition-colors max-md:min-h-11"
                >
                  <Maximize2 className="size-3" /> Read all release notes
                </button>
                {hasUpdate && (
                  <button
                    onClick={handleDismiss}
                    className="px-3 py-2 rounded-lg border border-border text-xs text-text-3 hover:text-text-2 transition-colors"
                  >
                    Later
                  </button>
                )}
              </div>
            </div>
          </div>
        </>
      )}

      {notesSheetOpen && (
        <BottomSheet open onClose={() => setNotesSheetOpen(false)} className="flex h-[min(88dvh,var(--sheet-vh))] flex-col">
          <div className="min-h-0 flex-1"><ReleaseNotesView /></div>
        </BottomSheet>
      )}
    </div>
  );
}
