/**
 * Settings → General → Updates: which releases this machine is offered. Stable follows npm's
 * `latest` and never offers a beta; Beta also follows `next` while it is ahead. The same
 * setting is `ppm config set update_channel beta`. Rules: `src/shared/update-channel.ts`.
 */
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { cn } from "@/lib/utils";
import { TEXT_CONTROL_HEIGHT } from "@/lib/control-size";
import { useSettingsStore } from "@/stores/settings-store";
import { useUpdateChannelStore } from "@/stores/update-channel-store";
import { isPrerelease } from "../../../shared/semver";
import type { UpdateChannel } from "../../../shared/update-channel";

const OPTIONS: { id: UpdateChannel; label: string }[] = [
  { id: "stable", label: "Stable" },
  { id: "beta", label: "Beta" },
];

const NOTE: Record<UpdateChannel, string> = {
  stable: "Tested releases, each with full release notes.",
  beta: "New features a few days before stable, each with a one-line note. Stable releases still come too.",
};

export function UpdateChannelSetting() {
  const channel = useUpdateChannelStore((s) => s.channel);
  const ensureLoaded = useUpdateChannelStore((s) => s.ensureLoaded);
  const change = useUpdateChannelStore((s) => s.change);
  const version = useSettingsStore((s) => s.version);
  const [saving, setSaving] = useState<UpdateChannel | null>(null);
  const [offer, setOffer] = useState<{ channel: UpdateChannel; version: string | null } | null>(null);

  useEffect(() => { void ensureLoaded(); }, [ensureLoaded]);

  const pick = async (next: UpdateChannel) => {
    if (next === channel || saving) return;
    setSaving(next);
    try {
      const res = await change(next);
      setOffer({ channel: res.channel, version: res.availableVersion });
    } catch (e) {
      toast.error(`Could not change the update channel: ${(e as Error).message}`);
    } finally {
      setSaving(null);
    }
  };

  const shown = saving ?? channel;
  // Moving back to stable never downgrades: a machine on a beta keeps it until a stable passes it.
  const staysOnBeta = channel === "stable" && !!version && isPrerelease(version);

  return (
    <section className="space-y-2" data-testid="update-channel-setting">
      {/* The toggle must not move when the channel (and so the note's length) changes: the row
          never wraps, the note takes the leftover width, and the toggle sits at the row's top so a
          note running to a second line does not shift it down. */}
      <div className="flex items-start justify-between gap-4">
        <div className="min-w-0 flex-1">
          <h3 id="update-channel-label" className="text-sm font-medium">Update channel</h3>
          <p className="text-xs text-muted-foreground">{shown ? NOTE[shown] : "Loading…"}</p>
        </div>
        <div
          role="radiogroup"
          aria-labelledby="update-channel-label"
          data-testid="update-channel-toggle"
          className="flex shrink-0 items-center gap-0.5 rounded-full bg-surface-elevated p-0.5"
        >
          {OPTIONS.map(({ id, label }) => {
            const on = shown === id;
            return (
              <button
                key={id}
                type="button"
                role="radio"
                aria-checked={on}
                disabled={channel === null || saving !== null}
                onClick={() => void pick(id)}
                className={cn(
                  TEXT_CONTROL_HEIGHT,
                  "cursor-pointer rounded-full px-3 text-[11.5px] font-medium transition-colors disabled:cursor-default",
                  on ? "bg-background text-foreground shadow-sm" : "text-text-subtle hover:text-foreground",
                )}
              >
                {label}
              </button>
            );
          })}
        </div>
      </div>
      {offer && offer.channel === channel && (
        <p className="text-xs text-muted-foreground" role="status">
          {offer.version
            ? `v${offer.version} is available — update from the version in the status bar.`
            : `You are on the newest ${offer.channel} version.`}
        </p>
      )}
      {staysOnBeta && (
        <p className="text-xs text-muted-foreground">
          This machine stays on v{version} until a stable release passes it.
        </p>
      )}
      <p className="text-xs text-muted-foreground">
        Also: <code className="font-mono">ppm config set update_channel beta</code>
      </p>
    </section>
  );
}
