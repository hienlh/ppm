/**
 * The Learning window (ppm/154). Runs (phase A): how chats have gone over the last 7 or 30 days, per
 * project or all of them: the share of clean, rough and failed turns, corrections, the average cost
 * of a closed task, and the rough and failed turns themselves, each opening its chat; the scorecard
 * switch lives there too. Proposals, Learned and Settings (phase B): the lessons PPM proposed and
 * kept (`learning-lessons.tsx`). A phone gets the same as a tab, in one column.
 */
import { useCallback, useEffect, useState } from "react";
import { Gauge } from "@/lib/icons";
import { api } from "@/lib/api-client";
import { cn } from "@/lib/utils";
import { Switch } from "@/components/ui/switch";
import { openChatSession } from "@/lib/open-chat-session";
import { toast } from "sonner";
import { describeRunOutcome, describeTotals, type RunOutcome, type RunSummary } from "../../../shared/run-outcome";
import { LEARNING_PROJECT_EVENT, learningProject } from "./open-learning";
import { LearnedList, LearningSettings, lessonLists, ProposalsList, useLearnItems } from "./learning-lessons";
import { ChangesList, UnusedOffers } from "./learning-changes";

const TABS = ["runs", "proposals", "learned", "changes", "settings"] as const;
type Tab = (typeof TABS)[number];
const TAB_LABEL: Record<Tab, string> = { runs: "Runs", proposals: "Proposals", learned: "Learned", changes: "Changes", settings: "Settings" };

const DAYS = [7, 30] as const;
/** Re-dispatched by `use-global-events` whenever a run is graded or corrected on the server. */
const LEARN_CHANGED_EVENT = "learn:changed";

function when(ms: number): string {
  const d = new Date(ms);
  const sameDay = d.toDateString() === new Date().toDateString();
  return sameDay ? d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" }) : d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function openRun(r: RunOutcome) {
  void openChatSession({ projectName: r.project, sessionId: r.sessionId, providerId: r.providerId, ...(r.title ? { title: r.title } : {}) })
    .then((ok) => { if (!ok) toast.error(`${r.project} is not a project in this PPM any more.`); });
}

export function LearningApp({ mode }: { mode: "window" | "phone" }) {
  const phone = mode === "phone";
  const [project, setProject] = useState<string | null>(learningProject);
  const [days, setDays] = useState<number>(7);
  const [data, setData] = useState<RunSummary | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState<Tab>("runs");
  const lessons = useLearnItems(project);
  const { proposals, learned, removed } = lessonLists(lessons.view);

  const load = useCallback(() => {
    const q = new URLSearchParams({ days: String(days) });
    if (project) q.set("project", project);
    api.get<RunSummary>(`/api/learn/runs?${q}`)
      .then((d) => { setData(d); setError(null); })
      .catch((e: unknown) => setError(e instanceof Error ? e.message : "Could not load the runs."));
  }, [days, project]);

  useEffect(() => { load(); }, [load]);
  useEffect(() => {
    const onProject = () => setProject(learningProject());
    window.addEventListener(LEARNING_PROJECT_EVENT, onProject);
    window.addEventListener("focus", load);
    window.addEventListener(LEARN_CHANGED_EVENT, load);
    return () => {
      window.removeEventListener(LEARNING_PROJECT_EVENT, onProject);
      window.removeEventListener("focus", load);
      window.removeEventListener(LEARN_CHANGED_EVENT, load);
    };
  }, [load]);

  const setScorecard = (on: boolean) => {
    api.put<{ scorecard: boolean }>("/api/settings/learn", { scorecard: on })
      .then(() => load())
      .catch((e: unknown) => toast.error(e instanceof Error ? e.message : "Could not save the setting."));
  };

  const projects = Array.from(new Set([...(data?.projects ?? []), ...(project ? [project] : [])])).sort();
  const t = data?.totals;
  const chip = (on: boolean) => cn(
    "rounded-full border px-2.5 py-0.5 text-xs transition-colors max-md:min-h-9 max-md:px-3.5",
    on ? "border-primary bg-primary/10 text-text-primary" : "border-border text-text-secondary hover:text-text-primary",
  );

  return (
    <div data-learning-app={mode} className="flex h-full min-h-0 flex-col bg-background text-foreground">
      <div role="tablist" aria-label="Learning" className="flex gap-1 border-b border-border px-3 pt-2">
        {TABS.map((t) => (
          <button
            key={t}
            type="button"
            role="tab"
            aria-selected={tab === t}
            data-testid={"learning-tab-" + t}
            onClick={() => setTab(t)}
            className={cn(
              "-mb-px border-b-2 px-2 pb-1.5 text-xs transition-colors max-md:min-h-10 max-md:px-3",
              tab === t ? "border-primary text-text-primary" : "border-transparent text-text-secondary hover:text-text-primary",
            )}
          >
            {TAB_LABEL[t]}
            {t === "proposals" && proposals.length > 0 && <span className="ml-1 rounded-full bg-primary/15 px-1.5 text-[10.5px] text-primary">{proposals.length}</span>}
          </button>
        ))}
      </div>
      <div className={cn("flex flex-wrap items-center gap-2 px-3 pb-2 pt-3", phone && "gap-2.5")}>
        <select
          aria-label="Project"
          data-testid="learning-project"
          value={project ?? ""}
          onChange={(e) => setProject(e.target.value || null)}
          className="h-7 max-w-[14rem] rounded border border-border bg-background px-1.5 text-xs max-md:h-10 max-md:flex-1"
        >
          <option value="">All projects</option>
          {projects.map((p) => <option key={p} value={p}>{p}</option>)}
        </select>
        {tab === "runs" && DAYS.map((d) => (
          <button key={d} type="button" className={chip(days === d)} aria-pressed={days === d} onClick={() => setDays(d)}>
            {d} days
          </button>
        ))}
        {tab === "runs" && <label className="ml-auto flex items-center gap-2 text-xs text-text-secondary max-md:w-full max-md:justify-between">
          Grade each run
          <Switch checked={data?.enabled ?? true} onCheckedChange={setScorecard} aria-label="Grade each run" data-testid="learning-scorecard-switch" />
        </label>}
      </div>

      {tab !== "runs" && (
        <div className="min-h-0 flex-1 overflow-y-auto border-t border-border" aria-label={TAB_LABEL[tab]}>
          {!lessons.view && !lessons.error && <p className="p-6 text-center text-xs text-text-3">Loading…</p>}
          {lessons.error && <p className="p-6 text-center text-xs text-error-ink">{lessons.error}</p>}
          {lessons.view && tab === "proposals" && <ProposalsList items={proposals} load={lessons.load} showProject={!project} phone={phone} />}
          {lessons.view && tab === "learned" && <>
            <UnusedOffers project={project} showProject={!project} onChanged={lessons.load} />
            <LearnedList items={learned} removed={removed} load={lessons.load} showProject={!project} phone={phone} />
          </>}
          {lessons.view && tab === "changes" && <ChangesList project={project} showProject={!project} phone={phone} onChanged={lessons.load} />}
          {lessons.view && tab === "settings" && <LearningSettings view={lessons.view} load={lessons.load} />}
        </div>
      )}
      {tab === "runs" && <>

      {t && (
        <div data-testid="learning-totals" className="flex flex-wrap gap-x-3 gap-y-0.5 px-3 pb-2 text-[11.5px] text-text-2">
          <span><b className="font-semibold text-foreground">{t.runs}</b> {t.runs === 1 ? "run" : "runs"}</span>
          {describeTotals(data).map((part) => <span key={part}>{part}</span>)}
        </div>
      )}
      {data && !data.enabled && (
        <p className="px-3 pb-2 text-xs text-text-3">Grading is off: new runs are not recorded. Older runs stay until they are 180 days old.</p>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto border-t border-border" aria-label="Rough and failed runs">
        {!data && !error && <p className="p-6 text-center text-xs text-text-3">Loading…</p>}
        {error && <p className="p-6 text-center text-xs text-error-ink">{error}</p>}
        {data && data.runs.length === 0 && (
          <div className="flex flex-col items-center gap-2 p-10 text-center text-xs text-text-3">
            <Gauge className="size-8 opacity-50" />
            {t && t.runs > 0 ? "No rough or failed runs in this period." : "No runs graded yet. Each chat turn is graded when it ends."}
          </div>
        )}
        {data && data.runs.length > 0 && (
          <h3 className="px-3 pb-1 pt-2.5 text-[10.5px] font-semibold uppercase tracking-wider text-text-3">Rough and failed · {data.runs.length}</h3>
        )}
        {data?.runs.map((r) => (
          <button
            key={r.id}
            type="button"
            data-testid="learning-run"
            data-grade={r.grade}
            onClick={() => openRun(r)}
            className={cn(
              "flex w-full items-start gap-2 border-b border-border-soft px-3 py-2 text-left transition-colors hover:bg-surface",
              phone && "min-h-14 py-2.5",
            )}
          >
            <Gauge className={cn("mt-0.5 size-3.5 shrink-0", r.grade === "failed" ? "text-error" : "text-warning")} />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-[13px] text-text-primary">{r.title || "Untitled chat"}</span>
              <span className="block truncate text-xs text-text-secondary">{describeRunOutcome(r)}</span>
            </span>
            <span className="shrink-0 text-right text-[11px] text-text-3">
              {!project && <span className="block">{r.project}</span>}
              {when(r.endedAt)}
            </span>
          </button>
        ))}
      </div>
      </>}
    </div>
  );
}
