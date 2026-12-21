import { CircleHelp } from "@/lib/icons";
import { Switch } from "@/components/ui/switch";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { DAILY_GUARD_HELP, type DailyGuardUsage } from "../../../../shared/daily-guard.ts";

const pct = (n: number) => Math.round(n * 100);

/**
 * The Daily guard of one account card: the same block for Claude, Codex and Antigravity. `guard` is the server's own
 * reading (`usage.dailyGuard`); a card with none shows no block, because an account with no weekly window has nothing
 * to pace.
 */
export function DailyGuardRow({ guard, onToggle, toggling }: { guard: DailyGuardUsage; onToggle?: () => void; toggling?: boolean }) {
  const held = guard.enabled && guard.blocked;
  return (
    <div className={`flex min-h-12 items-center justify-between gap-3 rounded-md border px-2.5 py-1.5 ${held ? "border-error/40 bg-error/5" : "border-border/50 bg-surface/40"}`}>
      <div className="min-w-0 space-y-0.5">
        <div className={`flex items-center gap-1.5 text-xs font-medium ${held ? "text-error" : "text-text-secondary"}`}>
          <span>Daily guard</span>
          <Tooltip>
            <TooltipTrigger asChild>
              <button type="button" aria-label="About Daily guard" className="text-text-subtle hover:text-text-primary cursor-help">
                <CircleHelp className="size-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="top" className="max-w-64 text-xs leading-relaxed">{DAILY_GUARD_HELP}</TooltipContent>
          </Tooltip>
        </div>
        <p className={`text-[10px] tabular-nums ${held ? "text-error" : "text-text-subtle"}`}>
          {held
            ? `${pct(guard.used)}% used / ${pct(guard.cap)}% daily cap. New turns paused.`
            : `Weekday ${guard.day}/5, ${pct(guard.cap)}% daily cap`}
        </p>
        {guard.groups?.claudeGpt && guard.groups.gemini && (
          <p className="text-[10px] tabular-nums text-text-subtle">
            Gemini {pct(guard.groups.gemini.used)}% · Claude and GPT {pct(guard.groups.claudeGpt.used)}%
          </p>
        )}
      </div>
      {onToggle && (
        <Switch
          checked={guard.enabled}
          onCheckedChange={onToggle}
          disabled={toggling}
          aria-label={guard.enabled ? "Disable Daily guard" : "Enable Daily guard"}
          className="cursor-pointer shrink-0"
        />
      )}
    </div>
  );
}
