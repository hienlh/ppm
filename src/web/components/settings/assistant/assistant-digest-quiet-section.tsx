/**
 * Settings → PPM Assistant → Digest & quiet hours: when PPM wakes or holds the Assistant on its
 * own, the zone those times are read in, and a second clock for the Assistant, plus the
 * restart-news switch. Saving a time sets this browser's IANA zone only while no zone is saved;
 * a saved zone changes only when it is picked here (or by the Assistant), never as a side effect.
 */
import { useEffect, useState } from "react";
import { useSettingsChanged } from "@/hooks/use-settings-changed";
import { toast } from "sonner";
import { Coffee, Loader2, RotateCcw, TriangleAlert } from "@/lib/icons";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { browserTimeZone, getAssistantSettings, patchAssistantSettings, type AssistantSettingsResponse } from "@/lib/assistant-settings-api";
import { zoneOptionLabel, zoneOptions } from "@/lib/ppm-tasks/time-zones";
import { zoneForTimeSave, zoneLine } from "@/lib/assistant-zone-text";
import { AssistantWatchedMachinesField } from "./assistant-watched-machines-field";
import { isClockTime, type QuietHours } from "../../../../shared/assistant-quiet-hours";
import type { DigestSettings } from "../../../../shared/assistant-digest";
import { SettingLine, SettingsCard } from "./assistant-settings-card";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { DEFAULT_REPORT_EXPIRY_DAYS, REPORT_EXPIRY_DAYS_MAX } from "../../../../shared/assistant-settings";

export const DIGEST_HINT = "Asks each manager chat (queued while it is busy), then sends one digest.";
export const QUIET_HINT = "Messages are held until quiet hours end. Urgent items go out at once.";
export const RESTART_NEWS_LABEL = "Tell the Assistant after PPM restarts";
export const RESTART_NEWS_HINT = "After every restart, PPM wakes the Assistant with why it restarted and which chats were cut off, so it can ask their managers to continue.";
export const CARD_BUTTON_AI_LABEL = "Check card buttons with Claude Haiku";
export const CARD_LINT_LABEL = "Check that cards say what I need to do";
export const CARD_LINT_HINT = "Before a manager's decision card reaches you, PPM checks a few plain rules: the title says what you are to do and fits in 90 characters, the card explains any \"step 2\" or \"option B\" it mentions, and a numbered card (3/8) can be read on its own. A card that breaks one goes back to the manager to fix; after two tries in a row it reaches you anyway. No AI call.";
export const CARD_WEEKLY_STATS_LABEL = "Measure each week how often I ask back on cards";
export const CARD_WEEKLY_STATS_HINT = "Every Monday PPM counts last week's decision cards: how many you had to ask back about, how many you decided within 15 minutes, matters that took 3 cards or more, cards nobody answered. One Claude Haiku call reads your typed replies; the figures go in the morning digest. Uses your Claude account.";
export const CARD_QUEUE_LABEL = "Show me one card of a matter at a time";
export const CARD_QUEUE_HINT = "When a manager sends several decision cards about one task, or a numbered run (1/8, 2/8…), you see one at a time: the next appears as soon as you answer, snooze or ask about the one before, or it is withdrawn, replaced or expires, and after 6 hours at the latest. The open card says how many more wait behind it. Your answer reaches the manager at once. Urgent cards are never held.";
export const CARD_BUTTON_AI_HINT = "Before a manager's decision card reaches you, one short Haiku call checks its buttons: a label that can be read two ways, two buttons that look alike but do opposite things, a glossary word used in another sense. Such a card goes back to the manager to rewrite. The same call reads a Telegram reply in words, to offer you the button it picks. Uses your Claude account."

export const REPORT_EXPIRY_LABEL = "Reports leave Waiting on you after";
export const REPORT_EXPIRY_HINT = "Done and failed reports you never dismissed stop counting after this many days: they leave the counts, the project chips and Waiting on you, and stay in the history. 0 keeps them until you dismiss them.";

export const ZONE_LABEL = "Time zone";
export const ZONE_HINT = "Quiet hours, the morning digest and the Assistant's clock read times in this zone.";
export const SECOND_ZONE_LABEL = "Second clock";
export const SECOND_ZONE_HINT = "The Assistant also sees the time in this zone, beside the first.";

interface Saved {
  digest: DigestSettings; quiet: QuietHours; timezone: string | undefined; timezoneSecondary: string | undefined;
  restartNews: boolean; cardButtonAi: boolean; cardLint: boolean; cardWeeklyStats: boolean; cardQueue: boolean; reportExpiryDays: number; watchedMachines: string[] | undefined;
}

function savedFrom(res: AssistantSettingsResponse): Saved {
  const s = res.settings;
  // A server older than the switch sends none; the news is on unless switched off.
  return {
    digest: s.digest, quiet: s.quiet_hours, timezone: s.timezone, timezoneSecondary: s.timezone_secondary,
    restartNews: s.restart_news !== false, cardButtonAi: s.card_button_ai !== false, cardLint: s.card_lint !== false, cardWeeklyStats: s.card_weekly_stats === true, cardQueue: s.card_queue === true, reportExpiryDays: s.report_expiry_days ?? DEFAULT_REPORT_EXPIRY_DAYS,
    watchedMachines: s.watched_machines,
  };
}

const ZONE_SELECT = `${TEXT_CONTROL_HEIGHT} w-56 max-w-full min-w-0 rounded-md border border-border-soft bg-transparent px-1 text-xs text-text outline-none focus:border-ring`;

/** An IANA zone picker; `noneLabel` adds an empty choice that clears the zone. */
function ZoneSelect({ label, value, disabled, noneLabel, onPick }: { label: string; value: string | undefined; disabled: boolean; noneLabel: string; onPick: (zone: string) => void }) {
  const zones = zoneOptions(value || browserTimeZone() || "UTC");
  return (
    <select aria-label={label} value={value ?? ""} disabled={disabled} onChange={(e) => { if (e.target.value !== (value ?? "")) onPick(e.target.value); }} className={ZONE_SELECT}>
      <option value="">{noneLabel}</option>
      {zones.map((z) => <option key={z} value={z}>{zoneOptionLabel(z)}</option>)}
    </select>
  );
}

function TimeField({ label, value, disabled, onCommit }: { label: string; value: string; disabled: boolean; onCommit: (v: string) => void }) {
  const [text, setText] = useState(value);
  useEffect(() => setText(value), [value]);
  return (
    <Input
      type="time"
      step={60}
      aria-label={label}
      value={text}
      disabled={disabled}
      onChange={(e) => setText(e.target.value)}
      // Saved once the field is left, not per keystroke: typing "08:30" passes through "08:03".
      onBlur={() => { if (isClockTime(text) && text !== value) onCommit(text); else if (!isClockTime(text)) setText(value); }}
      onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }}
      // Wide enough for a 12-hour clock's "08:00 AM" as well as "08:00".
      className="h-11 w-36 tabular-nums md:h-9"
    />
  );
}

/** A whole number of days, saved once the field is left; anything else goes back to the saved value. */
function DaysField({ label, value, disabled, onCommit }: { label: string; value: number; disabled: boolean; onCommit: (v: number) => void }) {
  const [text, setText] = useState(String(value));
  useEffect(() => setText(String(value)), [value]);
  const commit = () => {
    const n = Number(text);
    if (text.trim() !== "" && Number.isInteger(n) && n >= 0 && n <= REPORT_EXPIRY_DAYS_MAX) { if (n !== value) onCommit(n); }
    else setText(String(value));
  };
  return (
    <span className="inline-flex items-center gap-1.5">
      <Input
        type="number"
        inputMode="numeric"
        min={0}
        max={REPORT_EXPIRY_DAYS_MAX}
        step={1}
        aria-label={label}
        value={text}
        disabled={disabled}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => { if (e.key === "Enter") (e.target as HTMLInputElement).blur(); }}
        className={`${TEXT_CONTROL_HEIGHT} w-16 px-2 text-xs tabular-nums`}
        data-report-expiry-days=""
      />
      <span className="text-xs text-text-secondary">days</span>
    </span>
  );
}

export function AssistantDigestQuietSection() {
  const [saved, setSaved] = useState<Saved | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // Read again when the Assistant's settings change elsewhere (its settings tools, another device).
  const [reloads, setReloads] = useState(0);
  useSettingsChanged("assistant", () => setReloads((n) => n + 1));

  useEffect(() => {
    let live = true;
    getAssistantSettings()
      .then((res) => { if (live) setSaved(savedFrom(res)); })
      .catch((e: Error) => { if (live) setError(e.message || "Could not load the Assistant's settings"); });
    return () => { live = false; };
  }, [reloads]);

  if (error) return <p className="text-xs text-error" role="alert">{error}</p>;
  if (!saved) return <div className="flex justify-center py-8 text-muted-foreground"><Loader2 className="size-4 animate-spin" /></div>;

  // A time needs a zone to be read in: the first time saved with none chosen takes this browser's.
  // After that the zone changes only through its picker, so saving from a phone in another zone
  // never moves quiet hours or the digest.
  const save = async (patch: { digest?: DigestSettings; quiet_hours?: QuietHours; timezone?: string; timezone_secondary?: string; restart_news?: boolean; card_button_ai?: boolean; card_lint?: boolean; card_weekly_stats?: boolean; card_queue?: boolean; report_expiry_days?: number }) => {
    setSaving(true);
    try {
      const holdsTime = patch.digest !== undefined || patch.quiet_hours !== undefined;
      const zone = holdsTime && patch.timezone === undefined ? zoneForTimeSave(saved.timezone, browserTimeZone()) : undefined;
      const res = await patchAssistantSettings(zone ? { ...patch, timezone: zone } : patch);
      setSaved(savedFrom(res));
    } catch (e) {
      toast.error("Could not save", { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setSaving(false);
    }
  };
  const { digest, quiet } = saved;

  return (
    <div className="space-y-2" data-testid="assistant-digest-section">
      <SettingsCard icon={Coffee} title="Digest & quiet hours">
        <SettingLine label="Morning digest" note={DIGEST_HINT}>
          <TimeField label="Digest time" value={digest.time} disabled={saving} onCommit={(time) => void save({ digest: { ...digest, time } })} />
          <Switch aria-label="Morning digest" checked={digest.enabled} disabled={saving}
            onCheckedChange={(enabled) => void save({ digest: { ...digest, enabled } })} />
        </SettingLine>
        <SettingLine label="Quiet hours" note={QUIET_HINT}>
          <TimeField label="Quiet hours start" value={quiet.start} disabled={saving} onCommit={(start) => void save({ quiet_hours: { ...quiet, start } })} />
          <span className="text-text-subtle" aria-hidden>–</span>
          <TimeField label="Quiet hours end" value={quiet.end} disabled={saving} onCommit={(end) => void save({ quiet_hours: { ...quiet, end } })} />
          <Switch aria-label="Quiet hours" checked={quiet.enabled} disabled={saving}
            onCheckedChange={(enabled) => void save({ quiet_hours: { ...quiet, enabled } })} />
        </SettingLine>
        <SettingLine label={ZONE_LABEL} note={ZONE_HINT}>
          <ZoneSelect label={ZONE_LABEL} value={saved.timezone} disabled={saving} noneLabel="Server's zone"
            onPick={(timezone) => void save({ timezone })} />
        </SettingLine>
        <SettingLine label={SECOND_ZONE_LABEL} note={SECOND_ZONE_HINT}>
          <ZoneSelect label={SECOND_ZONE_LABEL} value={saved.timezoneSecondary} disabled={saving} noneLabel="None"
            onPick={(timezone_secondary) => void save({ timezone_secondary })} />
        </SettingLine>
      </SettingsCard>
      <p className="px-1 text-xs text-text-subtle" data-testid="assistant-time-zone">{zoneLine(saved.timezone, browserTimeZone())}</p>
      <div className="pt-3" data-testid="assistant-restart-news">
        <SettingsCard icon={RotateCcw} title="Restarts">
          <SettingLine label={RESTART_NEWS_LABEL} note={RESTART_NEWS_HINT}>
            <Switch aria-label={RESTART_NEWS_LABEL} checked={saved.restartNews} disabled={saving}
              onCheckedChange={(restart_news) => void save({ restart_news })} />
          </SettingLine>
        </SettingsCard>
      </div>
      <div className="pt-3" data-testid="assistant-watched-machines">
        <AssistantWatchedMachinesField saved={saved.watchedMachines} onSaved={(watchedMachines) => setSaved({ ...saved, watchedMachines })} />
      </div>
      <div className="pt-3" data-testid="assistant-card-button-ai">
        <SettingsCard icon={TriangleAlert} title="Cards">
          <SettingLine label={CARD_BUTTON_AI_LABEL} note={CARD_BUTTON_AI_HINT}>
            <Switch aria-label={CARD_BUTTON_AI_LABEL} checked={saved.cardButtonAi} disabled={saving}
              onCheckedChange={(card_button_ai) => void save({ card_button_ai })} />
          </SettingLine>
          <SettingLine label={CARD_LINT_LABEL} note={CARD_LINT_HINT}>
            <Switch aria-label={CARD_LINT_LABEL} checked={saved.cardLint} disabled={saving}
              onCheckedChange={(card_lint) => void save({ card_lint })} />
          </SettingLine>
          <SettingLine label={CARD_QUEUE_LABEL} note={CARD_QUEUE_HINT}>
            <Switch aria-label={CARD_QUEUE_LABEL} checked={saved.cardQueue} disabled={saving}
              onCheckedChange={(card_queue) => void save({ card_queue })} />
          </SettingLine>
          <SettingLine label={CARD_WEEKLY_STATS_LABEL} note={CARD_WEEKLY_STATS_HINT}>
            <Switch aria-label={CARD_WEEKLY_STATS_LABEL} checked={saved.cardWeeklyStats} disabled={saving}
              onCheckedChange={(card_weekly_stats) => void save({ card_weekly_stats })} />
          </SettingLine>
          <SettingLine label={REPORT_EXPIRY_LABEL} note={REPORT_EXPIRY_HINT}>
            <DaysField label={REPORT_EXPIRY_LABEL} value={saved.reportExpiryDays} disabled={saving}
              onCommit={(report_expiry_days) => void save({ report_expiry_days })} />
          </SettingLine>
        </SettingsCard>
      </div>
    </div>
  );
}
