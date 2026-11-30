/**
 * Settings → Journal: the daily summary's switch and time, when it last ran, and "Write today's
 * summary now". The journal itself (pages, chats' lines, the user's edits) is always on; its AI
 * tools are switched in Settings → Tools.
 */
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { Loader2, RefreshCw } from "@/lib/icons";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { formatRelativeDate } from "@/lib/format-date";
import { journalClient } from "@/lib/journal/journal-client";
import { JOURNAL_TIME_RE, type JournalSettingsResponse } from "../../../shared/journal";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

export function JournalSettingsSection() {
  const [settings, setSettings] = useState<JournalSettingsResponse | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [time, setTime] = useState("");
  const [saving, setSaving] = useState(false);
  const [running, setRunning] = useState(false);

  const load = useCallback(async () => {
    try {
      const s = await journalClient.settings();
      setSettings(s);
      setTime(s.summaryTime);
      setLoadError(null);
    } catch (e) {
      setLoadError(errorText(e));
    }
  }, []);

  useEffect(() => { void load(); }, [load]);
  useEffect(() => {
    const onChanged = () => { void load(); };
    window.addEventListener("journal:settings_changed", onChanged);
    return () => window.removeEventListener("journal:settings_changed", onChanged);
  }, [load]);

  const save = async (patch: { dailySummary?: boolean; summaryTime?: string }) => {
    setSaving(true);
    try {
      const s = await journalClient.saveSettings(patch);
      setSettings(s);
      setTime(s.summaryTime);
    } catch (e) {
      toast.error(`Could not save: ${errorText(e)}`);
    } finally {
      setSaving(false);
    }
  };

  const runNow = async () => {
    setRunning(true);
    try {
      const r = await journalClient.summarizeNow();
      if (r.failed.length) toast.error(`Summary written for ${r.written.length} project(s); ${r.failed.length} failed: ${r.failed[0]!.error}`);
      else if (r.written.length === 0) toast("Nothing happened in any project today, so there is nothing to summarise.");
      else toast.success(`Summary written for ${r.written.length} project${r.written.length === 1 ? "" : "s"}`);
      await load();
    } catch (e) {
      toast.error(`Could not write the summary: ${errorText(e)}`);
    } finally {
      setRunning(false);
    }
  };

  if (!settings) {
    return loadError
      ? <p className="p-4 text-sm text-error">Could not load the journal settings: {loadError}</p>
      : <div className="flex items-center justify-center py-12"><Loader2 className="size-5 animate-spin text-muted-foreground" /></div>;
  }

  const timeValid = JOURNAL_TIME_RE.test(time);
  const run = settings.lastRun;
  return (
    <div className="space-y-6" data-journal-settings="">
      <p className="text-xs leading-relaxed text-muted-foreground">
        Every project has a journal: one page per day, under Journal in the sidebar. Chats add short lines as they work,
        you can write and edit any page, and every change can be undone from the page's history.
      </p>

      <section className="flex min-h-11 items-center justify-between gap-4">
        <label htmlFor="ppm-journal-daily" className="min-w-0 cursor-pointer">
          <span className="block text-sm font-medium">Daily summary</span>
          <span className="block text-xs text-muted-foreground">
            {settings.dailySummary
              ? "Once a day Claude Haiku reads what each project did (tasks, chats, commits, the page's notes) and writes a short Summary at the top of its page, plus one page across all projects."
              : "Off: no summary is written. Pages and chats' lines are kept as they are."}
          </span>
        </label>
        <Switch id="ppm-journal-daily" checked={settings.dailySummary} disabled={saving} onCheckedChange={(on) => void save({ dailySummary: on })} />
      </section>

      <section className="space-y-1.5">
        <label htmlFor="ppm-journal-time" className="block text-sm font-medium">Time</label>
        <div className="flex items-center gap-2">
          <input
            id="ppm-journal-time"
            type="time"
            value={time}
            disabled={!settings.dailySummary || saving}
            onChange={(e) => setTime(e.target.value)}
            onBlur={() => { if (timeValid && time !== settings.summaryTime) void save({ summaryTime: time }); }}
            className="h-8 rounded-md border border-border bg-panel px-2 text-sm disabled:opacity-50"
          />
          <span className="text-xs text-muted-foreground">On this machine's clock. A day missed while PPM was off is caught up at its next start (up to 3 days back).</span>
        </div>
      </section>

      <section className="space-y-2">
        <p className="text-sm font-medium">Last run</p>
        <p className="text-xs text-muted-foreground" data-journal-last-run="">
          {run
            ? `${run.day} · ${run.projects} project${run.projects === 1 ? "" : "s"} · ${formatRelativeDate(new Date(run.at).toISOString())}${run.error ? ` · ${run.error}` : ""}`
            : "Not run yet."}
        </p>
        <Button variant="outline" size="sm" disabled={running} onClick={() => void runNow()} className="max-md:w-full">
          {running ? <Loader2 className="size-3.5 animate-spin" /> : <RefreshCw className="size-3.5" />}
          Write today's summary now
        </Button>
      </section>
    </div>
  );
}
