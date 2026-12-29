/**
 * Settings → Memory → Daily memory job: off until switched on. It reads only the projects ticked
 * here; what it proposes waits in this list, and what it saved can be undone.
 */
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { useProjectStore } from "@/stores/project-store";
import {
  actOnAllProposals, actOnProposal, getMemoryJob, saveMemoryJob,
  type MemoryJobConfig, type MemoryJobProposal, type MemoryJobStatus,
} from "@/lib/api-memory-job";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const ACTION = "h-11 md:h-8";

function Proposal({ p, busy, act }: { p: MemoryJobProposal; busy: boolean; act: (action: "save" | "dismiss" | "undo") => void }) {
  return (
    <li className="space-y-1 px-3 py-2.5">
      <p className="text-sm">{p.name}</p>
      <p className="break-words text-xs text-muted-foreground">{p.body}</p>
      {p.quote && <p className="break-words text-xs text-muted-foreground">You said: “{p.quote}”</p>}
      {p.warnings.map((w) => <p key={w} className="text-xs text-error">{w}</p>)}
      <div className="flex flex-wrap items-center gap-2">
        <span className="min-w-0 flex-1 text-xs text-muted-foreground">
          {p.project} · {p.status}{p.evidence ? ` · has a source: ${p.evidence}` : ""}
        </span>
        {p.status === "proposed" && (
          <>
            <Button className={ACTION} disabled={busy} onClick={() => act("save")}>Save</Button>
            <Button className={ACTION} variant="outline" disabled={busy} onClick={() => act("dismiss")}>Dismiss</Button>
          </>
        )}
        {p.status === "saved" && <Button className={ACTION} variant="outline" disabled={busy} onClick={() => act("undo")}>Undo</Button>}
      </div>
    </li>
  );
}

export function MemoryJobSection() {
  const projects = useProjectStore((s) => s.projects);
  const [job, setJob] = useState<MemoryJobStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [excluded, setExcluded] = useState("");

  const load = useCallback(async () => {
    try {
      const next = await getMemoryJob();
      setJob(next);
      setExcluded(next.config.excludedSessions.join(", "));
    } catch {
      // A server without the job (the Bun one) has no section to show.
      setJob(null);
    }
  }, []);
  useEffect(() => { void load(); }, [load]);

  if (!job) return null;
  const { config } = job;

  const run = async (work: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await work();
    } catch (e) {
      toast.error(errorText(e));
    } finally {
      await load();
      setBusy(false);
    }
  };
  const save = (patch: Partial<MemoryJobConfig>) => void run(() => saveMemoryJob({ ...config, ...patch }));
  const waiting = job.proposals.filter((p) => p.status === "proposed");
  const shown = job.proposals.filter((p) => p.status === "proposed" || p.status === "saved");
  const last = job.lastRun;

  return (
    <section className="space-y-3" data-testid="memory-job">
      <div className="flex min-h-11 items-center justify-between gap-4">
        <label htmlFor="ppm-memory-job-switch" className="min-w-0 cursor-pointer">
          <span className="block text-sm font-medium">Daily memory job</span>
          <span className="block text-xs text-muted-foreground">
            Once a day, reads finished chats of the projects below and keeps the facts worth remembering. At most ${job.capUsd.toFixed(2)} and {job.capEntries} new entries a day. For the first 7 days it only proposes.
          </span>
        </label>
        <Switch id="ppm-memory-job-switch" checked={config.enabled} disabled={busy} onCheckedChange={(enabled) => save({ enabled })} />
      </div>
      {job.blocked && <p className="text-xs text-error">{job.blocked}</p>}

      <fieldset className="rounded-lg border border-border px-3 py-1" disabled={busy}>
        <legend className="px-1 text-xs text-muted-foreground">Projects it may read</legend>
        {projects.map((p) => (
          <label key={p.name} className="flex min-h-11 cursor-pointer items-center gap-2 text-sm md:min-h-8">
            <input
              type="checkbox"
              checked={config.includedProjects.includes(p.name)}
              onChange={(e) => save({
                includedProjects: e.target.checked ? [...config.includedProjects, p.name] : config.includedProjects.filter((n) => n !== p.name),
              })}
            />
            <span className="min-w-0 truncate">{p.name}</span>
          </label>
        ))}
      </fieldset>

      <label className="block space-y-1">
        <span className="block text-xs text-muted-foreground">Chats it never reads (ids, comma separated)</span>
        <Input
          className="h-11 font-mono text-xs md:h-8"
          value={excluded}
          disabled={busy}
          onChange={(e) => setExcluded(e.target.value)}
          onBlur={() => {
            const ids = excluded.split(",").map((s) => s.trim()).filter(Boolean);
            if (ids.join() !== config.excludedSessions.join()) save({ excludedSessions: ids });
          }}
        />
        <span className="block text-xs text-muted-foreground">A fork of a chat listed here is not skipped by itself: add the fork's id too.</span>
      </label>

      <p className="text-xs text-muted-foreground">
        {job.lastDay ? `Last run ${job.lastDay}` : "Not run yet"}
        {last ? ` · ${last.calls} model calls, ${last.proposed} proposed, ${last.saved} saved, ${last.dropped} dropped by the secret scan, ${last.skipped} skipped after failing` : ""}
        {` · $${job.spentUsd.toFixed(2)} spent today`}
        {last?.stopped ? ` · ${last.stopped}` : ""}
      </p>

      {waiting.length > 1 && (
        <div className="flex gap-2">
          <Button className={ACTION} disabled={busy} onClick={() => void run(() => actOnAllProposals("save"))}>Save all ({waiting.length})</Button>
          <Button className={ACTION} variant="outline" disabled={busy} onClick={() => void run(() => actOnAllProposals("dismiss"))}>Dismiss all</Button>
        </div>
      )}
      {shown.length > 0 && (
        <ul className="divide-y divide-border rounded-lg border border-border">
          {shown.map((p) => <Proposal key={p.id} p={p} busy={busy} act={(action) => void run(() => actOnProposal(p.id, action))} />)}
        </ul>
      )}
    </section>
  );
}
