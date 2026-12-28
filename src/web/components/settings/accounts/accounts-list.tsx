/**
 * The accounts under the toolbar, as the table or as cards (`accountsView`, a synced UI preference),
 * and the switch between the two. Both take the same props; everything around them is shared.
 */
import type { ComponentProps } from "react";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { useSettingsStore, type AccountsView } from "@/stores/settings-store";
import { AccountsCards } from "./accounts-cards";
import { AccountsTable } from "./accounts-table";

export function AccountsList(props: ComponentProps<typeof AccountsCards>) {
  const view = useSettingsStore((s) => s.accountsView);
  return view === "cards" ? <AccountsCards {...props} /> : <AccountsTable {...props} />;
}

const OPTIONS: { value: AccountsView; label: string; title: string }[] = [
  { value: "table", label: "Table", title: "One row per account; open a row for its details" },
  { value: "cards", label: "Cards", title: "One card per account, with everything on it" },
];

/** Table / Cards, as two halves of one chip (docs/design-guidelines.md rule 3). */
export function AccountsViewToggle() {
  const view = useSettingsStore((s) => s.accountsView);
  const setView = useSettingsStore((s) => s.setAccountsView);
  return (
    <div role="group" aria-label="Accounts view" data-testid="accounts-view-toggle"
      className="inline-flex shrink-0 overflow-hidden rounded-full border border-border bg-panel-2">
      {OPTIONS.map((o) => (
        <button
          key={o.value}
          type="button"
          aria-pressed={view === o.value}
          title={o.title}
          onClick={() => setView(o.value)}
          data-view={o.value}
          className={`${TEXT_CONTROL_HEIGHT} inline-flex cursor-pointer items-center px-2.5 text-[11.5px] font-medium transition-colors max-md:px-2 ${
            view === o.value ? "bg-primary text-primary-foreground" : "text-text-secondary hover:bg-surface-hover"
          }`}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}
