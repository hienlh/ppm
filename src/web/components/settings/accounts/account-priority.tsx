/**
 * The priority line on a Claude account's card in Settings: the number, what it means, and the button that opens
 * the editor. Shaped like the usage caps row beside it so the two read as one group.
 */

import { ListOrdered } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { TEXT_BUTTON } from "@/lib/control-size";
import { prioritySummary } from "../../../../shared/account-priority";

export function AccountPriorityRow({ priority, onEdit }: { priority: number; onEdit: () => void }) {
  return (
    <div className="flex min-w-0 items-center gap-2" data-testid="account-priority">
      <ListOrdered className="size-3.5 shrink-0 text-text-subtle" aria-hidden />
      <span className={`min-w-0 flex-1 truncate text-xs ${priority === 0 ? "text-text-subtle" : "text-text-secondary"}`}>
        {prioritySummary(priority)}
      </span>
      <Button type="button" variant="outline" className={`${TEXT_BUTTON} shrink-0 cursor-pointer`} onClick={onEdit}>
        {priority === 0 ? "Set priority" : "Edit"}
      </Button>
    </div>
  );
}
