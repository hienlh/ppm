/**
 * The Smart-approval part of Project permissions: how strict the judge is in this project, and what
 * counts as production here (keywords and hosts, comma-separated). Controlled; the dialog saves.
 * No level relaxes a hard limit; production words only add asking.
 */
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import {
  APPROVAL_STRICTNESS_LEVELS, STRICTNESS_LABELS, type ApprovalStrictness,
} from "../../../shared/project-approval-settings";

export interface ApprovalFieldsValue {
  strictness: ApprovalStrictness;
  keywords: string;
  hosts: string;
}

/** "prod, live , ,staging" → ["prod", "live", "staging"]. */
export const splitMarkers = (text: string): string[] => text.split(",").map((s) => s.trim()).filter(Boolean);

export function ProjectApprovalFields({ value, onChange }: { value: ApprovalFieldsValue; onChange: (next: ApprovalFieldsValue) => void }) {
  const inputClass = "w-full rounded-md border border-border bg-background px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:ring-1 focus:ring-primary";
  return (
    <div className="flex flex-col gap-3" data-project-approval-fields="">
      <div className="flex flex-col gap-1.5">
        <span className="text-[13px] font-medium text-text">Smart judge</span>
        <div className="flex gap-1.5" role="radiogroup" aria-label="Smart judge strictness">
          {APPROVAL_STRICTNESS_LEVELS.map((level) => (
            <button
              key={level}
              type="button"
              role="radio"
              aria-checked={value.strictness === level}
              onClick={() => onChange({ ...value, strictness: level })}
              className={cn(
                TEXT_CONTROL_HEIGHT, "flex-1 rounded-full border px-2.5 text-[11.5px] font-medium transition-colors",
                value.strictness === level ? "border-primary bg-accent-wash text-primary" : "border-border text-text-2 can-hover:hover:bg-panel-2",
              )}
            >
              {STRICTNESS_LABELS[level].label}
            </button>
          ))}
        </div>
        <p className="text-xs text-text-2">{STRICTNESS_LABELS[value.strictness].description} Messages to people, production, hard-to-undo deletes, money, secrets and permission changes always ask in Smart and Ask.</p>
      </div>
      <label className="flex flex-col gap-1">
        <span className="text-[13px] font-medium text-text">Production words</span>
        <input
          className={inputClass} value={value.keywords} placeholder="prod, live, customer-a"
          onChange={(e) => onChange({ ...value, keywords: e.target.value })} aria-label="Production words"
        />
      </label>
      <label className="flex flex-col gap-1">
        <span className="text-[13px] font-medium text-text">Production hosts</span>
        <input
          className={inputClass} value={value.hosts} placeholder="db.example.com, api.example.com"
          onChange={(e) => onChange({ ...value, hosts: e.target.value })} aria-label="Production hosts"
        />
        <span className="text-xs text-text-subtle">A call that names one of these always asks in Smart and Ask, and in Bypass when Settings → Approvals says so.</span>
      </label>
    </div>
  );
}
