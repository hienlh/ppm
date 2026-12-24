/**
 * "Account and usage" (ppm/180), what the usage banner's View usage and the ··· menu's usage block open, after Claude
 * Code's own popover: the account and its plan, one row per limit (share used, when it resets and how far away that is, a
 * bar coloured as the footer's ring is), the provider's usage page, and for Claude what has been using the limits up on
 * this machine. A dialog of its own centred on the window on a desktop (Esc, ×, or a press outside closes it), a
 * bottom sheet below `md`; the body scrolls when the window is too short for it.
 */
import { useEffect, useRef, useState } from "react";
import { ExternalLink, X } from "@/lib/icons";
import { cn } from "@/lib/utils";
import { useIsMobile } from "@/hooks/use-is-mobile";
import { BottomSheet } from "@/components/ui/mobile-bottom-sheet";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { msUntilNextReset, passedResets, resetLine, type LimitRow } from "@/lib/account-usage-view";
import {
  causeRows, fetchUsageContributing, mcpRows, rangeNote,
  type ContributingRange, type UsageContributing,
} from "@/lib/usage-contributing";
import { FooterPopoverHeader } from "./footer-popover";
import { UsageTrack, usagePctClass } from "./usage-meters";

export interface AccountUsagePanelProps {
  /** The account's email, or its name when PPM has no email for it. */
  account: string | null;
  /** "Claude Team · Nxsys". */
  plan: string | null;
  rows: LimitRow[];
  manage: { href: string; label: string } | null;
  /** The account the "contributing" figures are for; absent for a provider PPM cannot explain (Codex). */
  contributing?: { accountId: string | null } | null;
  /** Reads the limits again; asked once for each reset time that passes while the panel is open (ppm/184). */
  onRefresh?: () => void;
  onClose: () => void;
}

const TITLE = "Account and usage";

/** The panel in its own dialog: centred on the window on a desktop, a bottom sheet on a phone. */
export function AccountUsageDialog({ open, ...panel }: AccountUsagePanelProps & { open: boolean }) {
  const isMobile = useIsMobile();
  if (isMobile) {
    return (
      <BottomSheet open={open} onClose={panel.onClose} className="flex max-h-[85%] flex-col">
        <div role="dialog" aria-label={TITLE} className="flex min-h-0 flex-1 flex-col text-sm" data-account-usage-dialog="">
          <AccountUsagePanel {...panel} />
        </div>
      </BottomSheet>
    );
  }
  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next) panel.onClose(); }}>
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        data-account-usage-dialog=""
        // The footer popovers' surface, at a dialog's width; capped to the window so the body scrolls instead.
        className="popover-solid flex max-h-[min(85vh,720px)] flex-col gap-0 overflow-hidden rounded-xl border-border p-0 text-xs text-text shadow-[var(--shadow-float)] sm:max-w-[480px]"
      >
        <DialogTitle className="sr-only">{TITLE}</DialogTitle>
        <AccountUsagePanel {...panel} />
      </DialogContent>
    </Dialog>
  );
}

/**
 * A reading from before a window's reset says nothing about the new window ("80%" next to "Resets now"), so the limits
 * are read again once for each reset time that has passed, now or while the panel is open. After every check the next
 * reset still ahead is waited for, whether or not this one asked, so a window that follows is never skipped; a reading
 * that still names the old time is not asked for again, and the wait ends with the panel.
 */
function useRefreshAfterReset(rows: LimitRow[], onRefresh?: () => void) {
  const asked = useRef(new Set<string>());
  const refresh = useRef(onRefresh);
  refresh.current = onRefresh;
  const signature = rows.map((r) => r.key + "@" + r.resetsAt).join("|");
  useEffect(() => {
    if (!refresh.current) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const check = () => {
      const now = Date.now();
      const fresh = passedResets(rows, now).filter((k) => !asked.current.has(k));
      for (const k of fresh) asked.current.add(k);
      if (fresh.length > 0) refresh.current?.();
      const wait = msUntilNextReset(rows, now);
      if (wait != null) timer = setTimeout(check, Math.min(wait + 1000, 2_000_000_000));
    };
    check();
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `signature` stands for `rows`
  }, [signature]);
}

export function AccountUsagePanel({ account, plan, rows, manage, contributing, onRefresh, onClose }: AccountUsagePanelProps) {
  useRefreshAfterReset(rows, onRefresh);
  return (
    <>
      <FooterPopoverHeader>
        <b aria-hidden="true" className="flex-1 text-[13px] font-semibold max-md:text-sm">{TITLE}</b>
        <button
          type="button"
          onClick={onClose}
          aria-label="Close"
          className="flex size-6 items-center justify-center rounded text-text-3 hover:bg-surface-hover hover:text-text-primary"
        >
          <X className="size-3.5" />
        </button>
      </FooterPopoverHeader>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3 max-md:py-2.5" data-account-usage="">
        <div className="pb-2">
          <div className="truncate text-[13px] font-medium text-text-primary max-md:text-sm" data-account-usage-account="">
            {account ?? "Default account"}
          </div>
          {plan && <div className="truncate text-text-2" data-account-usage-plan="">{plan}</div>}
        </div>
        <div className="border-t border-border-soft pt-1">
          {rows.length === 0 && <p className="py-2 text-text-3">No usage reading for this account yet.</p>}
          {rows.map((r) => <LimitRowView key={r.key} row={r} />)}
        </div>
        {manage && (
          <a
            href={manage.href}
            target="_blank"
            rel="noopener noreferrer"
            className="mt-1 inline-flex items-center gap-1 py-1 text-primary hover:underline"
          >
            {manage.label}
            <ExternalLink className="size-3" />
          </a>
        )}
        {contributing && <Contributing accountId={contributing.accountId} />}
      </div>
    </>
  );
}

/** The footer ring's colours and thresholds (`usageTone`), so a figure reads the same in both places. */
function LimitRowView({ row }: { row: LimitRow }) {
  const reset = resetLine(row.resetsAt);
  return (
    <div className="py-1.5" data-limit-row={row.key}>
      <div className="flex items-baseline justify-between gap-2">
        <span className="font-medium text-text-primary">{row.title}</span>
        <span data-limit-pct="" className={cn("font-semibold tabular-nums", usagePctClass(row.pct))}>{row.pct}%</span>
      </div>
      {reset && <div className="mt-0.5 text-[11px] text-text-3" data-limit-reset="">{reset}</div>}
      <UsageTrack pct={row.pct} className="mt-1.5 h-1.5" />
    </div>
  );
}

type Load = { state: "loading" } | { state: "error"; message: string } | { state: "ready"; data: UsageContributing };

function Contributing({ accountId }: { accountId: string | null }) {
  const [range, setRange] = useState<ContributingRange>("day");
  const [load, setLoad] = useState<Load>({ state: "loading" });

  useEffect(() => {
    const ctl = new AbortController();
    setLoad({ state: "loading" });
    fetchUsageContributing(range, accountId, ctl.signal).then(
      (data) => setLoad({ state: "ready", data }),
      (e: Error) => { if (!ctl.signal.aborted) setLoad({ state: "error", message: e.message }); },
    );
    return () => ctl.abort();
  }, [range, accountId]);

  const causes = load.state === "ready" ? causeRows(load.data) : [];
  const servers = load.state === "ready" ? mcpRows(load.data) : [];
  return (
    <section className="mt-2 border-t border-border-soft pt-2.5" data-usage-contributing="">
      <div className="font-semibold text-text-primary">What's contributing to your limits usage?</div>
      <div className="mt-0.5 text-[11px] text-text-3">Approximate · PPM chats on this machine only</div>
      <div className="mt-2 flex items-center gap-2">
        <div role="tablist" aria-label="Range" className="inline-flex rounded-md bg-surface-hover p-0.5">
          {(["day", "week"] as const).map((r) => (
            <button
              key={r}
              type="button"
              role="tab"
              aria-selected={range === r}
              onClick={() => setRange(r)}
              className={cn(
                "rounded px-3 py-0.5 capitalize max-md:py-1",
                range === r ? "bg-surface text-text-primary shadow-sm" : "text-text-2 hover:text-text-primary",
              )}
            >
              {r}
            </button>
          ))}
        </div>
        <span className="text-[11px] text-text-3">{rangeNote(range)}</span>
      </div>
      {load.state === "loading" && <p className="mt-2 text-text-3" data-contributing-loading="">Reading this machine's chats…</p>}
      {load.state === "error" && <p className="mt-2 text-error">{load.message}</p>}
      {load.state === "ready" && (
        <div className="mt-2">
          {causes.length === 0 && servers.length === 0 && (
            <p className="text-text-3" data-contributing-empty="">Nothing stands out{load.data.turns === 0 ? ": no turns in this range" : ""}.</p>
          )}
          {causes.map((c) => (
            <div key={c.key} className="flex gap-3 py-1" title={c.detail} data-contributing-cause={c.key}>
              <span className="w-9 shrink-0 text-right font-semibold tabular-nums text-text-primary">{c.pct}%</span>
              <span className="min-w-0">
                <span className="block text-text-primary">{c.title}</span>
                <span className="block text-[11px] text-text-3" data-contributing-detail="">{c.detail}</span>
                <span className="block text-[11px] text-text-3">{c.hint}</span>
              </span>
            </div>
          ))}
          {servers.length > 0 && (
            <div className="mt-1.5">
              <div className="text-[11px] text-text-3">% of usage</div>
              {servers.map((m) => (
                <div
                  key={m.server}
                  className="flex gap-3 py-0.5"
                  title="Its tool output carried in context, as a share of usage"
                  data-contributing-mcp={m.server}
                >
                  <span className="w-9 shrink-0 text-right font-semibold tabular-nums text-text-primary">{m.pct}%</span>
                  <span className="min-w-0 truncate text-text-primary">{m.server}</span>
                  <span className="text-text-3">MCP</span>
                </div>
              ))}
            </div>
          )}
          {load.data.unknownAccountTurns > 0 && (
            <p className="mt-1.5 text-[11px] text-text-3" data-contributing-unknown="">
              {load.data.unknownAccountTurns} turn{load.data.unknownAccountTurns === 1 ? "" : "s"} with unknown account not counted
            </p>
          )}
        </div>
      )}
    </section>
  );
}
