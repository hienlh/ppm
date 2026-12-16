/**
 * "You've used 76% of your weekly limit · resets Wed 12:00 PM" over the composer, from 75% of any
 * window (ppm/152, Claude Code's usage notice). View usage opens the footer's usage menu; when
 * another account still has room, one button moves the chat there. × hides it until that window
 * resets, on this device.
 *
 * The text and the buttons share one row only while the banner is wide enough for both (the text
 * keeps at least 18rem); in a narrow window such as the Assistant sidebar the buttons wrap onto a
 * line of their own under the text, whatever the viewport. A long account name in Switch is cut
 * with an ellipsis. The icon and × sit outside the wrapping part, so × stays top right.
 */
import { useMemo, useState } from "react";
import { AlertTriangle, X } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { TEXT_BUTTON, ICON_CONTROL_SIZE } from "@/lib/control-size";
import { useSwitchAccounts } from "@/hooks/use-switch-accounts";
import {
  accountWithRoom, bannerText, bannerWindow, chatLimitWindows, dismissKey, periodOf, readDismissed, writeDismissed,
} from "@/lib/usage-limit-banner";
import type { UsageInfo } from "../../../types/chat";

/** The height of a button row, so the icon, the text's first line and × line up with the buttons. */
const ROW = "flex min-h-7 items-center max-md:min-h-[26px]";

export function UsageLimitBanner({ usageInfo, providerId, model, pickedAccountId, onViewUsage, onSwitchAccount }: {
  usageInfo: UsageInfo;
  providerId: string | undefined;
  model: string | null | undefined;
  /** The account this chat was moved to, whose figures may not have arrived yet. */
  pickedAccountId: string | null | undefined;
  onViewUsage: () => void;
  /** Absent where the chat cannot change account right now (first send pending, Antigravity). */
  onSwitchAccount?: (accountId: string, label: string | null) => Promise<string | null>;
}) {
  const [dismissed, setDismissed] = useState(readDismissed);
  const [switching, setSwitching] = useState(false);
  const accountId = usageInfo.activeAccountId ?? null;
  const keyOf = (key: Parameters<typeof dismissKey>[2]) => dismissKey(providerId, accountId, key);
  const list = useMemo(
    () => chatLimitWindows({ usageInfo, providerId, model, pickedAccountId }),
    [usageInfo, providerId, model, pickedAccountId],
  );
  const shown = bannerWindow(list, dismissed, keyOf);
  const canSwitch = !!onSwitchAccount && providerId !== "antigravity";
  // Accounts are read only while the banner is up: the footer's menu reads them on its own.
  const switcher = useSwitchAccounts(providerId, canSwitch && !!shown);
  if (!shown) return null;

  const room = canSwitch ? accountWithRoom(switcher.accounts, accountId) : null;
  const { used, resets } = bannerText(shown);
  const dismiss = () => setDismissed(writeDismissed(keyOf(shown.key), periodOf(shown)));
  const full = shown.pct >= 100;

  return (
    <div
      role="status"
      data-usage-banner={shown.key}
      className={cn(
        "flex items-start gap-2 border-b px-3 py-1.5 text-xs max-md:px-2 max-md:py-1",
        full ? "border-error/30 bg-error/10" : "border-warning/30 bg-warning/10",
      )}
    >
      <span className={cn(ROW, "shrink-0")}>
        <AlertTriangle className={cn("size-3.5", full ? "text-error" : "text-warning")} aria-hidden="true" />
      </span>
      <div data-usage-banner-body className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
        <p className={cn(ROW, "min-w-0 flex-1 basis-[18rem]")}>
          <span className="min-w-0 leading-snug max-md:line-clamp-2">
            <span className="font-medium text-text-primary">{used}</span>
            {resets && <span className="text-text-secondary"> · {resets}</span>}
          </span>
        </p>
        <div data-usage-banner-actions className="flex min-w-0 max-w-full items-center gap-2">
          {room && (
            <Button
              variant="outline"
              className={cn(TEXT_BUTTON, "min-w-0 shrink")}
              disabled={switching}
              title={`Move this chat to ${room.label}`}
              onClick={async () => {
                setSwitching(true);
                try { await onSwitchAccount!(room.id, room.label); } finally { setSwitching(false); }
              }}
            >
              <span className="min-w-0 truncate max-md:hidden">Switch to {room.label}</span>
              <span className="md:hidden">Switch</span>
            </Button>
          )}
          <Button variant="outline" className={cn(TEXT_BUTTON, "shrink-0")} onClick={onViewUsage}>
            View usage
          </Button>
        </div>
      </div>
      <span className={cn(ROW, "shrink-0")}>
        <button
          type="button"
          onClick={dismiss}
          aria-label="Hide until this limit resets"
          title="Hide until this limit resets"
          className={cn(ICON_CONTROL_SIZE, "flex items-center justify-center rounded text-text-subtle hover:bg-surface-hover hover:text-text-primary")}
        >
          <X className="size-3.5" />
        </button>
      </span>
    </div>
  );
}
