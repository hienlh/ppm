import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { chatWakeSettings, MAX_CHAT_WAKE_MINUTES, type ChatWakeConfig } from "../../../shared/chat-wakes";

/**
 * Settings → AI Provider: when PPM wakes a quiet chat by itself (`src/shared/chat-wakes.ts`). Saved on blur like
 * the memory guard's fields above; an out-of-range number is brought into range, and a cleared field shows the
 * saved value again rather than looking saved.
 */
export function ChatWakeSettingsFields({
  settings, revision, compact, labelSize, fieldGap, onSave,
}: {
  settings: ChatWakeConfig;
  revision: number;
  compact?: boolean;
  labelSize: string;
  fieldGap: string;
  onSave: (patch: ChatWakeConfig) => void;
}) {
  const current = chatWakeSettings(settings);
  const note = `${compact ? "text-[9px]" : "text-[11px]"} text-muted-foreground`;

  const field = (id: string, label: string, value: number, description: string, save: (n: number) => void) => (
    <div className={fieldGap}>
      <Label htmlFor={id} className={compact ? labelSize : undefined}>{label}</Label>
      <Input
        key={`${id}-${revision}`}
        id={id}
        type="number"
        min={0}
        max={MAX_CHAT_WAKE_MINUTES}
        step={1}
        defaultValue={value}
        aria-describedby={`${id}-description`}
        className={compact ? "h-7 text-[11px]" : undefined}
        onBlur={(e) => {
          const raw = Number(e.target.value);
          const parsed = e.target.value.trim() === "" || !Number.isFinite(raw) ? null : Math.round(raw);
          const n = parsed === null ? null : Math.min(MAX_CHAT_WAKE_MINUTES, Math.max(0, parsed));
          e.target.value = String(n ?? value);
          if (n !== null && n !== value) save(n);
        }}
      />
      <p id={`${id}-description`} className={note}>{description}</p>
    </div>
  );

  return (
    <>
      {field(
        "ai-stall-wake", "Wake a chat on duty that went quiet after (minutes, 0 = off)", current.stallWakeMinutes,
        "A chat whose task is In progress, or that said it would carry on once something finishes, and that has nothing left to wake it (no background task, schedule, memory wait or card) gets a note from PPM to check on its work. Twice in a row at most; then the chat that gave it the work is told.",
        (n) => onSave({ stall_wake_minutes: n }),
      )}
      {field(
        "ai-wait-chain-wake", "Wake a chat another chat waits on after (minutes, 0 = off)", current.waitChainWakeMinutes,
        "When a chat asks another for an answer and that chat goes quiet without writing back, PPM reminds it once and tells the manager.",
        (n) => onSave({ wait_chain_wake_minutes: n }),
      )}
    </>
  );
}
