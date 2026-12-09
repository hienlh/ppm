/**
 * An Antigravity account's quota, laid out as the Antigravity app lays it out: each model group
 * (Gemini; Claude and GPT) with its weekly window and then its five-hour window, each saying what
 * is USED (as Claude's and Codex's rows do) and when it refills. A window not yet started shows no refill time, as in the app.
 */
import type { UsageInfo } from "../../../../types/chat";
import { currentAntigravityUsage } from "@/lib/antigravity-usage-view";
import { AccountBucketRow, AccountUsageBar } from "./account-bucket-row";

export function AntigravityBucketRows({ usage: read, showUnread }: {
  usage: UsageInfo;
  /** With no reading at all, still draw the Gemini rows, with a dash. */
  showUnread?: boolean;
}) {
  const usage = currentAntigravityUsage(read);
  const scoped = [...(usage.weeklyScoped ?? [])];
  // Within a group the week comes first, as in the app; the groups keep the order agy gave them.
  const groupOf = (b: (typeof scoped)[number]) => b.group ?? b.label.split(" · ")[0];
  const groups = [...new Set(scoped.map(groupOf))];
  scoped.sort((a, b) =>
    groups.indexOf(groupOf(a)) - groups.indexOf(groupOf(b)) || b.windowHours - a.windowHours);
  const unread = !usage.session && !usage.weekly && scoped.length === 0;
  return (
    <>
      {unread && showUnread ? (
        <>
          <AccountUsageBar label="Gemini · Weekly" pct={null} />
          <AccountUsageBar label="Gemini · 5-Hour" pct={null} />
        </>
      ) : (
        <>
          <AccountBucketRow label="Gemini · Weekly" bucket={usage.weekly} />
          <AccountBucketRow label="Gemini · 5-Hour" bucket={usage.session} />
        </>
      )}
      {scoped.map((b) => (
        <AccountBucketRow key={b.label} label={b.label} bucket={b} />
      ))}
    </>
  );
}
