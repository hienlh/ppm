/**
 * The row above the accounts table: rotation, Add account, and ⋯ for the rare jobs (export, import,
 * token test, read every account's usage now). The left side is left free for a per-project filter
 * once accounts can be limited to projects.
 */
import { MoreHorizontal, Plus, RefreshCw, RotateCw } from "@/lib/icons";
import { formatLastUpdated } from "./account-usage-format";
import { AccountsViewToggle } from "./accounts-list";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON, ICON_CONTROL_SIZE } from "@/lib/control-size";
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import type { ComponentType } from "react";

export interface MoreItem {
  key: string;
  label: string;
  icon: ComponentType<{ className?: string }>;
  hint?: string;
  onSelect: () => void;
  /** A line goes before this item. */
  separated?: boolean;
}

const STRATEGY_LABEL: Record<string, string> = { "round-robin": "Round-robin", "fill-first": "Fill-first", "lowest-usage": "Lowest usage" };

export function AccountsToolbar({ strategy, onRotation, onAdd, addLabel = "Add account", more, readAt, onRefresh, refreshing }: {
  /** The rotation strategy now, when known. */
  strategy?: string | null;
  onRotation: () => void;
  onAdd: () => void;
  addLabel?: string;
  more: MoreItem[];
  /** ISO time usage was last read, for "Usage read 10s ago". */
  readAt?: string | null;
  /** Read usage again (the stored readings, or the provider when the provider is asked). */
  onRefresh?: () => void;
  refreshing?: boolean;
}) {
  const ago = readAt ? formatLastUpdated(Date.parse(readAt)) : null;
  const readLine = onRefresh && (
    <span className="flex min-w-0 items-center gap-1 text-[11px] text-text-subtle">
      {ago && <span className="truncate" data-testid="accounts-read-at">Usage read {ago}</span>}
      <button type="button" onClick={onRefresh} disabled={refreshing} aria-label="Read usage again" title="Read usage again"
        className={`${ICON_CONTROL_SIZE} inline-flex cursor-pointer items-center justify-center rounded-md hover:bg-muted hover:text-text-primary disabled:opacity-60`}>
        <RefreshCw className={`size-3.5 ${refreshing ? "animate-spin" : ""}`} />
      </button>
    </span>
  );
  return (
    <>
    {/* On a phone the bar below moves to the bottom with only Add · Rotation · ⋯; the read time stays above the list, beside the Table / Cards switch. */}
    <div className="flex items-center justify-between gap-2 md:hidden"><AccountsViewToggle />{readLine}</div>
    {/* On a phone the bar sits at the bottom of the pane, in the thumb's reach, with Add account widest
        (its parent is a flex column, so `order-last` moves it below the list). */}
    <div className="flex items-center gap-2 max-md:sticky max-md:bottom-0 max-md:z-10 max-md:order-last max-md:-mx-1 max-md:border-t max-md:border-border/50 max-md:bg-background max-md:px-1 max-md:py-2"
      data-testid="accounts-toolbar">
      <span className="contents max-md:hidden"><AccountsViewToggle />{readLine}</span>
      <span className="flex-1 max-md:hidden" />
      <Button size="sm" variant="outline" className={TEXT_BUTTON} onClick={onRotation} data-testid="accounts-rotation">
        <RotateCw className="size-3.5" />Rotation{strategy && STRATEGY_LABEL[strategy] ? `: ${STRATEGY_LABEL[strategy]}` : ""}
      </Button>
      <Button size="sm" className={`${TEXT_BUTTON} max-md:order-first max-md:flex-1`} onClick={onAdd} data-settings-field="accounts.sign_in" data-testid="accounts-add">
        <Plus className="size-3.5" />{addLabel}
      </Button>
      {more.length > 0 && (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button size="icon" variant="outline" className={`${ICON_CONTROL_SIZE} rounded-md`} aria-label="More account actions" data-testid="accounts-more">
              <MoreHorizontal className="size-3.5" />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-[240px]">
            {more.map((m) => {
              const Icon = m.icon;
              return (
                <div key={m.key}>
                  {m.separated && <DropdownMenuSeparator />}
                  <DropdownMenuItem onSelect={m.onSelect} className="gap-2 text-xs" data-testid={`accounts-more-${m.key}`}>
                    <Icon className="size-3.5" />
                    <span className="flex-1">{m.label}</span>
                    {m.hint && <span className="text-[11px] text-text-subtle">{m.hint}</span>}
                  </DropdownMenuItem>
                </div>
              );
            })}
          </DropdownMenuContent>
        </DropdownMenu>
      )}
    </div>
    </>
  );
}
