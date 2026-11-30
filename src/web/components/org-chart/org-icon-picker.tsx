/** The grid of icons an agent may carry (`ORG_ICONS`), one pressed at a time. */
import { ICON_CONTROL_SIZE } from "@/lib/control-size";
import { cn } from "@/lib/utils";
import { ORG_ICONS, type OrgIcon } from "../../../shared/org";
import { ORG_ICON_COMPONENTS } from "./org-icons";

export function OrgIconPicker({ value, onChange }: { value: OrgIcon; onChange: (icon: OrgIcon) => void }) {
  return (
    <div role="radiogroup" aria-label="Icon" data-org-icon-picker="" className="grid grid-cols-[repeat(auto-fill,minmax(26px,1fr))] gap-1">
      {ORG_ICONS.map((name) => {
        const Icon = ORG_ICON_COMPONENTS[name];
        const on = name === value;
        return (
          <button
            key={name}
            type="button"
            role="radio"
            aria-checked={on}
            aria-label={name.replace(/-/g, " ")}
            data-org-icon={name}
            onClick={() => onChange(name)}
            className={cn(
              "grid cursor-pointer place-items-center rounded-md border text-text-2 hover:bg-surface-hover", ICON_CONTROL_SIZE,
              on ? "border-primary bg-accent-wash text-foreground" : "border-border",
            )}
          >
            <Icon aria-hidden className="size-3.5" />
          </button>
        );
      })}
    </div>
  );
}
